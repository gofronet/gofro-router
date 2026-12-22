use std::{
    collections::HashMap,
    net::SocketAddrV4,
    path::{Path, PathBuf},
    sync::{Arc, Once, atomic::Ordering::Relaxed},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt, stream::FuturesUnordered};
use gofro_core::{CONNECT_TIMEOUT as CONNECT, Client, Identity, MAX_LANES, SWITCH_TIMEOUT, Server};
use socket2::SockRef;
use tokio::{
    net::{TcpListener, TcpSocket, TcpStream},
    signal::unix::Signal,
    sync::{Notify, Semaphore, watch},
    time::{Instant, MissedTickBehavior, error::Elapsed, interval, sleep, timeout},
};
use tokio_rustls::{
    TlsAcceptor, TlsConnector, TlsStream,
    rustls::{
        self, RootCertStore,
        pki_types::{CertificateDer, PrivateKeyDer, ServerName, pem::PemObject},
        server::WebPkiClientVerifier,
    },
};
use tokio_tungstenite::{
    WebSocketStream, accept_hdr_async_with_config, client_async_with_config,
    tungstenite::{
        Message,
        handshake::server::{Request, Response},
        protocol::WebSocketConfig,
    },
};

use crate::{
    device::{Injector, Link, Network},
    packet::{MAX_FRAME, Peer},
};

mod link_test;

const NORMAL_MSS_TIMEOUT: Duration = Duration::from_secs(2);
const FALLBACK_MSS: u32 = 1280 - 40;
// A short hello may succeed on a broken PMTU path. Require a full-size
// segment in each direction before a socket can take over a live lane.
const PATH_CHECK: &[u8] = &[0; 2048];
const HEARTBEAT: Duration = Duration::from_secs(2);
const STALLED: Duration = Duration::from_secs(3);
const DEAD: Duration = Duration::from_secs(8);
const PATH: &str = "/v1/tunnel";
// A probe proves authorization without taking over a live data connection.
const PROBE: u8 = 255;
const LINK_TEST: u8 = 254;
// Some paths stall after a successful handshake and the first few segments.
// Qualify the actual socket in both directions before it can replace a lane.
const PROBE_FRAMES: u8 = 4;
const BLOCK_IDLE: Duration = Duration::from_millis(1500);
// Share the spare connection attempts across all missing lanes. Even a
// 16-lane client stays below the listener's 32 pending handshakes.
const EXTRA_ATTEMPTS: usize = 8;
type Wire = WebSocketStream<TlsStream<TcpStream>>;

async fn send_check(wire: &mut Wire) -> Result<()> {
    for seq in 0..PROBE_FRAMES {
        wire.send(Message::binary(vec![seq; MAX_FRAME])).await?;
    }
    Ok(())
}

async fn receive_check(wire: &mut Wire) -> Result<()> {
    for seq in 0..PROBE_FRAMES {
        let msg = timeout(BLOCK_IDLE, wire.next())
            .await
            .context("connection stalled during transfer check")?
            .context("incomplete transfer check")??;
        let Message::Binary(block) = msg else {
            bail!("expected a binary transfer check");
        };
        ensure!(block.as_ref() == [seq; MAX_FRAME], "invalid transfer check");
    }
    Ok(())
}

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum Congestion {
    System,
    Cubic,
    Bbr,
}

fn tune(tcp: &TcpStream, congestion: Congestion) -> std::io::Result<()> {
    tcp.set_nodelay(true)?;
    let socket = SockRef::from(tcp);
    // Leave room for the bandwidth-delay product in flight, but avoid
    // megabytes of unsent data on every socket on a low-memory OpenWrt box.
    socket.set_tcp_notsent_lowat(256 * 1024)?;
    socket.set_tcp_user_timeout(Some(DEAD))?;
    let name = match congestion {
        Congestion::System => return Ok(()),
        Congestion::Cubic => "cubic",
        Congestion::Bbr => "bbr",
    };
    if let Err(e) = socket.set_tcp_congestion(name.as_bytes()) {
        // A missing module after a firmware upgrade must not break the VPN.
        static WARNING: Once = Once::new();
        WARNING.call_once(|| eprintln!("TCP {name} unavailable: {e}; keeping kernel default"));
    }
    Ok(())
}

fn accelerated_gcm() -> bool {
    #[cfg(target_arch = "aarch64")]
    {
        std::arch::is_aarch64_feature_detected!("aes")
    }
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        std::is_x86_feature_detected!("aes") && std::is_x86_feature_detected!("pclmulqdq")
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86", target_arch = "x86_64")))]
    {
        false
    }
}

// Keep the provider's full TLS 1.3 suite list for the static musl builds. rustls
// respects client ordering, so the router can use its CPU's fast path even
// when the VPS has different hardware.
#[allow(deprecated)]
fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    #[cfg(target_arch = "x86")]
    let mut provider = rustls_openssl::default_provider();
    #[cfg(not(target_arch = "x86"))]
    let mut provider = rustls::crypto::ring::default_provider();
    let preferred = if accelerated_gcm() {
        rustls::CipherSuite::TLS13_AES_128_GCM_SHA256
    } else {
        rustls::CipherSuite::TLS13_CHACHA20_POLY1305_SHA256
    };
    provider
        .cipher_suites
        .sort_by_key(|s| s.suite() != preferred);
    Arc::new(provider)
}

fn ws_limits() -> WebSocketConfig {
    WebSocketConfig::default()
        .read_buffer_size(16 * 1024)
        .write_buffer_size(16 * 1024)
        .max_write_buffer_size(64 * 1024)
        .max_frame_size(Some(MAX_FRAME))
        .max_message_size(Some(MAX_FRAME))
}

struct Keys {
    ca: RootCertStore,
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
}

fn keys(identity: &Identity) -> Result<Keys> {
    let mut ca = RootCertStore::empty();
    for certificate in CertificateDer::pem_slice_iter(identity.ca.as_bytes()) {
        ca.add(certificate?)?;
    }
    ensure!(ca.len() == 1, "exactly one trust anchor required");
    let chain = CertificateDer::pem_slice_iter(identity.certificate.as_bytes())
        .collect::<Result<Vec<_>, _>>()?;
    let key = PrivateKeyDer::from_pem_slice(identity.private_key.as_bytes())
        .context("invalid private key PEM")?;
    Ok(Keys { ca, chain, key })
}

pub struct Dial {
    endpoint: SocketAddrV4,
    name: ServerName<'static>,
    url: String,
    connector: TlsConnector,
    congestion: Congestion,
    peer: Peer,
    spare: Semaphore,
}

// A TCP failure on one candidate says nothing about sockets already in flight.
// Authentication and protocol failures must still abort the whole operation.
fn socket_failure(error: &anyhow::Error) -> bool {
    use std::io::ErrorKind;
    error.is::<Elapsed>()
        || error.chain().any(|cause| {
            cause.downcast_ref::<std::io::Error>().is_some_and(|io| {
                matches!(
                    io.kind(),
                    ErrorKind::ConnectionRefused
                        | ErrorKind::ConnectionReset
                        | ErrorKind::ConnectionAborted
                        | ErrorKind::BrokenPipe
                        | ErrorKind::TimedOut
                        | ErrorKind::UnexpectedEof
                )
            })
        })
}

impl Dial {
    pub fn new(client: Client, congestion: Congestion) -> Result<Self> {
        client.validate()?;
        let Keys { ca, chain, key } = keys(&client.identity)?;
        let mut config = rustls::ClientConfig::builder_with_provider(provider())
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_root_certificates(ca)
            .with_client_auth_cert(chain, key)?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        let url = format!(
            "wss://{}:{}{PATH}",
            client.server_name,
            client.endpoint.port()
        );
        Ok(Self {
            endpoint: client.endpoint,
            name: client.server_name.try_into()?,
            url,
            connector: TlsConnector::from(Arc::new(config)),
            congestion,
            spare: Semaphore::new(EXTRA_ATTEMPTS),
            peer: Peer {
                id: client.id,
                warp: client.warp,
            },
        })
    }

    async fn open(&self, reduced_mss: bool) -> Result<Wire> {
        let socket = TcpSocket::new_v4()?;
        if reduced_mss {
            // Set before SYN so the peer also uses the smaller segments.
            SockRef::from(&socket).set_tcp_mss(FALLBACK_MSS)?;
        }
        let tcp = socket.connect(self.endpoint.into()).await?;
        tune(&tcp, self.congestion)?;
        let tls = self.connector.connect(self.name.clone(), tcp).await?;
        let (mut wire, _) =
            client_async_with_config(&self.url, TlsStream::Client(tls), Some(ws_limits())).await?;
        wire.send(Message::Binary(Bytes::from_static(PATH_CHECK)))
            .await?;
        read_path_check(&mut wire).await?;
        Ok(wire)
    }

    async fn prepare(&self, lane: u8, mtu: u16) -> Result<Wire> {
        // Only a silent stall warrants trying a smaller MSS. Other failures
        // go back to the caller without changing the segment size.
        let mut wire = match timeout(NORMAL_MSS_TIMEOUT, self.open(false)).await {
            Ok(result) => result?,
            Err(_) => {
                let wire = self.open(true).await?;
                eprintln!("lane {lane} connected with reduced TCP MSS {FALLBACK_MSS}");
                wire
            }
        };
        let hello = self.peer.hello(lane, mtu);
        wire.send(Message::binary(hello.to_vec())).await?;
        receive_check(&mut wire).await?;
        Ok(wire)
    }

    // On partial outages one remaining lane can otherwise spend minutes
    // retrying serially. Only race the read half of the transfer check:
    // dropping all other futures here closes their sockets before the winner
    // can acknowledge the check and claim a lane on the server.
    async fn first_ready(&self, lane: u8, mtu: u16) -> Result<Wire> {
        let extra = if lane == PROBE { 7 } else { 3 };
        let mut candidates = FuturesUnordered::new();
        let mut permits = Vec::with_capacity(extra);
        candidates.push(self.prepare(lane, mtu));
        for _ in 0..extra {
            let Ok(permit) = self.spare.try_acquire() else {
                break;
            };
            permits.push(permit);
            candidates.push(self.prepare(lane, mtu));
        }
        while let Some(result) = candidates.next().await {
            match result {
                Err(e) if !candidates.is_empty() && socket_failure(&e) => continue,
                result => return result,
            }
        }
        bail!("no connection attempts")
    }

    async fn attempt(&self, lane: u8, mtu: u16, retry: bool) -> Result<Wire> {
        let mut wire = if retry {
            self.first_ready(lane, mtu).await?
        } else {
            self.prepare(lane, mtu).await?
        };
        let hello = self.peer.hello(lane, mtu);
        send_check(&mut wire).await?;
        ensure!(
            timeout(BLOCK_IDLE, read_hello(&mut wire))
                .await
                .context("transfer confirmation timed out")??
                == hello,
            "server rejected tunnel parameters"
        );
        Ok(wire)
    }

    // The caller supplies one overall deadline. Only a silent transfer stall
    // starts parallel candidates. One truncated handshake gets a serial retry;
    // rustls reports alerts and certificate failures as InvalidData instead.
    async fn connect(&self, lane: u8, mtu: u16) -> Result<Wire> {
        let mut parallel = false;
        let mut retried_eof = false;
        loop {
            match self.attempt(lane, mtu, parallel).await {
                Err(e) if e.is::<Elapsed>() => {
                    parallel = true;
                }
                Err(e)
                    if !parallel
                        && !retried_eof
                        && e.downcast_ref::<std::io::Error>()
                            .is_some_and(|io| io.kind() == std::io::ErrorKind::UnexpectedEof) =>
                {
                    retried_eof = true;
                }
                result => return result,
            }
            sleep(Duration::from_millis(100 + u64::from(lane % 16) * 7)).await;
        }
    }

    pub async fn probe(&self, mtu: u16) -> Result<()> {
        // The previous tunnel keeps serving traffic throughout preflight.
        timeout(SWITCH_TIMEOUT, self.connect(PROBE, mtu))
            .await
            .context("connection timeout")??;
        Ok(())
    }

    pub async fn run(self: Arc<Self>, net: Arc<Network>, lane: u8) -> Result<()> {
        let mut backoff = 250;
        loop {
            let result = match timeout(CONNECT, self.connect(lane, net.mtu)).await {
                Ok(Ok(wire)) => {
                    let start = Instant::now();
                    let link = net.link(self.peer.id).context("unconfigured client")?;
                    let result = session(wire, &net, link, lane).await;
                    if start.elapsed() >= DEAD {
                        backoff = 250;
                    }
                    result
                }
                Ok(Err(e)) => Err(e),
                Err(_) => Err(anyhow::anyhow!("connection timeout")),
            };
            if let Err(e) = result {
                eprintln!("lane {lane} offline: {e}; retry in {backoff} ms");
            }
            sleep(Duration::from_millis(backoff + u64::from(lane) * 37)).await;
            backoff = (backoff * 2).min(8000);
        }
    }
}

pub struct Listener {
    address: SocketAddrV4,
    ca: String,
    revision: u64,
    acceptor: TlsAcceptor,
    congestion: Congestion,
    // The issuing CA authenticates a certificate; this allowlist binds it to
    // exactly one address and permits independent revocation on reload.
    peers: HashMap<CertificateDer<'static>, Peer>,
}

impl Listener {
    pub fn new(server: Server, congestion: Congestion) -> Result<Self> {
        server.validate()?;
        let Keys { ca, chain, key } = keys(&server.identity)?;
        let provider = provider();
        let verifier =
            WebPkiClientVerifier::builder_with_provider(Arc::new(ca), provider.clone()).build()?;
        let mut config = rustls::ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_client_cert_verifier(verifier)
            .with_single_cert(chain, key)?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        let mut peers = HashMap::new();
        for item in server.peers {
            let cert = CertificateDer::from_pem_slice(item.certificate.as_bytes())?;
            ensure!(
                peers
                    .insert(
                        cert,
                        Peer {
                            id: item.id,
                            warp: item.warp
                        }
                    )
                    .is_none(),
                "repeated client certificate"
            );
        }
        Ok(Self {
            address: server.listen,
            ca: server.identity.ca,
            revision: server.revision,
            acceptor: TlsAcceptor::from(Arc::new(config)),
            congestion,
            peers,
        })
    }

    async fn accept(
        &self,
        tcp: TcpStream,
        mtu: u16,
    ) -> Result<(Wire, CertificateDer<'static>, Peer, u8)> {
        tune(&tcp, self.congestion)?;
        let tls = self.acceptor.accept(tcp).await?;
        let leaf = tls
            .get_ref()
            .1
            .peer_certificates()
            .and_then(|chain| chain.first())
            .context("no client certificate")?
            .clone();
        let peer = *self.peers.get(&leaf).context("unregistered client")?;
        #[allow(clippy::result_large_err)] // tungstenite's callback signature
        let check = |request: &Request, response: Response| {
            if request.uri().path() != PATH {
                return Err(tokio_tungstenite::tungstenite::http::Response::builder()
                    .status(404)
                    .body(None)
                    .unwrap());
            }
            Ok(response)
        };
        let mut wire =
            accept_hdr_async_with_config(TlsStream::Server(tls), check, Some(ws_limits())).await?;
        read_path_check(&mut wire).await?;
        wire.send(Message::Binary(Bytes::from_static(PATH_CHECK)))
            .await?;
        let hello = read_hello(&mut wire).await?;
        let lane = hello[5];
        ensure!(
            (lane < MAX_LANES || lane == PROBE || lane == LINK_TEST)
                && peer.hello(lane, mtu) == hello,
            "invalid tunnel parameters"
        );
        Ok((wire, leaf, peer, lane))
    }

    pub async fn bind(&self) -> Result<TcpListener> {
        Ok(TcpListener::bind(self.address).await?)
    }

    fn reload(&self, path: &Path, net: &Network) -> Result<Arc<Self>> {
        let gofro_core::Profile::Server(server) = crate::read_profile(path)? else {
            bail!("expected a server profile");
        };
        ensure!(
            server.listen == self.address && server.identity.ca == self.ca,
            "changing listener or CA requires restart"
        );
        let new = Arc::new(Self::new(server, self.congestion)?);
        net.replace_peers(
            new.peers
                .iter()
                .map(|(cert, peer)| (*peer, self.peers.get(cert) == Some(peer))),
        );
        Ok(new)
    }

    pub async fn run(
        self: Arc<Self>,
        listener: TcpListener,
        net: Arc<Network>,
        path: PathBuf,
        mut hup: Signal,
    ) -> Result<()> {
        let (current, _) = watch::channel(self);
        let pending = Arc::new(Semaphore::new(32));
        loop {
            let accepted = tokio::select! {
                _ = hup.recv() => {
                    // Hold the writer across both swaps. Handshakes in progress
                    // must check their certificate against the current map.
                    current.send_if_modified(|active| {
                        match active.reload(&path, &net) {
                            Ok(new) => {
                                *active = new;
                                net.stats.revision.store(active.revision, Relaxed);
                                true
                            }
                            Err(e) => {
                                eprintln!("retained previous authorizations: {e}");
                                false
                            }
                        }
                    });
                    continue;
                }
                result = listener.accept() => result,
            };
            let (tcp, _) = match accepted {
                Ok(pair) => pair,
                Err(e) => {
                    // A reset in the listen backlog or transient file descriptor
                    // pressure must not tear down other clients' tunnels.
                    eprintln!("accept failed: {e}");
                    sleep(Duration::from_millis(100)).await;
                    continue;
                }
            };
            let Ok(permit) = pending.clone().try_acquire_owned() else {
                continue;
            };
            let mut auth = current.subscribe();
            let server = auth.borrow().clone();
            let net = net.clone();
            tokio::spawn(async move {
                let accepted = timeout(CONNECT, async {
                    let (mut wire, cert, peer, lane) = server.accept(tcp, net.mtu).await?;
                    ensure!(lane != LINK_TEST, "production listener");
                    send_check(&mut wire).await?;
                    receive_check(&mut wire).await?;
                    let link = {
                        let active = auth.borrow_and_update();
                        ensure!(
                            active.peers.get(&cert) == Some(&peer),
                            "authorization changed"
                        );
                        net.link(peer.id).context("missing client")?
                    };
                    wire.send(Message::binary(peer.hello(lane, net.mtu).to_vec()))
                        .await?;
                    if lane == PROBE {
                        return Ok(None);
                    }
                    Ok::<_, anyhow::Error>(Some((wire, cert, peer, lane, link)))
                })
                .await;
                drop(permit);
                drop(server);
                let Ok(Ok(Some((wire, cert, peer, lane, link)))) = accepted else {
                    return;
                };
                tokio::select! {
                    biased;
                    _ = auth.wait_for(|a| a.peers.get(&cert) != Some(&peer)
                        || net.link(peer.id).is_none_or(|current| !Arc::ptr_eq(&current, &link))) => {}
                    result = session(wire, &net, link.clone(), lane) => {
                        if let Err(e) = result {
                            eprintln!("client {} lane {lane} disconnected: {e}", peer.id);
                        }
                    }
                }
            });
        }
    }
}

async fn read_path_check(wire: &mut Wire) -> Result<()> {
    let Message::Binary(data) = wire.next().await.context("closed before path check")?? else {
        bail!("missing path check");
    };
    ensure!(data == PATH_CHECK, "invalid path check");
    Ok(())
}

async fn read_hello(wire: &mut Wire) -> Result<[u8; 8]> {
    let Message::Binary(bytes) = wire.next().await.context("closed before hello")?? else {
        bail!("missing binary hello");
    };
    Ok(bytes.as_ref().try_into()?)
}

async fn session(wire: Wire, net: &Network, link: Arc<Link>, lane: u8) -> Result<()> {
    let peer = link.peer;
    let mut lease = link.register(lane, &net.stats, net.queue);
    let generation = lease.generation;
    eprintln!("client {} lane {lane} connected", peer.id);
    let (mut output, mut input) = wire.split();
    let write = async {
        let mut heartbeat = interval(HEARTBEAT);
        heartbeat.set_missed_tick_behavior(MissedTickBehavior::Skip);
        heartbeat.tick().await;
        loop {
            let (msg, n) = tokio::select! {
                _ = heartbeat.tick() => (Message::Ping(Bytes::new()), 0),
                data = lease.next() => {
                    let data = data.context("session replaced")?;
                    let len = data.len();
                    (Message::Binary(data), len)
                }
            };
            net.pacer.pace(n).await;
            timeout(DEAD, output.send(msg))
                .await
                .context("stalled write")??;
            if n != 0 {
                lease.sent(n);
            }
        }
    };
    // A peer's ping can still arrive when our upstream is blackholed. Only
    // a pong proves a round trip. Keep reading and draining queued writes
    // during the grace period so a brief delay doesn't force a new handshake.
    let pong = Notify::new();
    let heartbeat = async {
        loop {
            if timeout(STALLED, pong.notified()).await.is_err() {
                link.set_stalled(generation, true, &net.stats);
                timeout(DEAD - STALLED, pong.notified())
                    .await
                    .context("heartbeat timeout")?;
                link.set_stalled(generation, false, &net.stats);
            }
        }
    };
    let read = async {
        let mut injector = Injector::new(net, lane);
        let mut frames = 0u8;
        loop {
            let msg = input.next().await.context("connection ended")??;
            match msg {
                Message::Binary(bytes) => {
                    injector.inject(&bytes, peer).await?;
                    // A burst released by TCP recovery can keep both the TLS
                    // reader and TUN writes ready. Give the TUN readers a turn
                    // before the kernel's TX queue fills on a single vCPU.
                    frames += 1;
                    if frames == 8 {
                        frames = 0;
                        tokio::task::yield_now().await;
                    }
                }
                Message::Ping(_) => {} // tungstenite sends the pong automatically.
                Message::Pong(_) => {
                    pong.notify_one();
                    net.stats
                        .last_authenticated
                        .store(crate::device::now(), Relaxed);
                }
                Message::Close(_) => bail!("peer closed connection"),
                _ => bail!("unexpected message"),
            }
        }
    };
    tokio::select! {
        result = write => result,
        result = read => result,
        result = heartbeat => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Error, ErrorKind};
    use tokio_tungstenite::tungstenite::Error as WsError;

    #[test]
    fn only_transport_errors_allow_another_pending_candidate() {
        let reset = WsError::Io(Error::from(ErrorKind::ConnectionReset));
        assert!(socket_failure(&anyhow::Error::new(reset).context("read")));
        let refused = Error::from(ErrorKind::ConnectionRefused);
        assert!(socket_failure(&refused.into()));
        let eof = Error::from(ErrorKind::UnexpectedEof);
        assert!(socket_failure(&eof.into()));
        let invalid = Error::new(ErrorKind::InvalidData, "TLS alert");
        assert!(!socket_failure(&invalid.into()));
        assert!(!socket_failure(&anyhow::anyhow!("invalid transfer check")));
    }
}
