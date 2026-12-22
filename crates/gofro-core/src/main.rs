#![forbid(unsafe_code)]

mod device;
mod pacing;
mod packet;
mod transport;

use std::{
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use clap::Parser;
use device::Network;
use gofro_core::{Profile, Status};
use packet::Peer;
use tokio::{
    signal::unix::{SignalKind, signal},
    task::JoinSet,
};
use transport::{Congestion, Dial, Listener};

#[derive(Parser)]
#[command(
    version,
    about = "Direct authenticated IPv4 tunnel for Linux and OpenWrt"
)]
struct Args {
    #[arg(long)]
    config: PathBuf,
    #[arg(long, default_value = "gt0")]
    interface: String,
    #[arg(long,default_value_t=1500,value_parser=clap::value_parser!(u16).range(1280..=1500))]
    mtu: u16,
    #[arg(long, default_value_t = 4, value_parser = clap::value_parser!(u8).range(1..=i64::from(gofro_core::MAX_LANES)))]
    lanes: u8,
    #[arg(long,default_value_t=1,value_parser=clap::value_parser!(u8).range(1..=8))]
    queues: u8,
    #[arg(long, default_value_t = 256)]
    queue: usize,
    /// Aggregate outbound inner IP rate in Mbit/s. Zero disables pacing.
    #[arg(long, default_value_t = 0)]
    rate_mbps: u32,
    /// Outer TCP sockets only. Keep the kernel default if unavailable.
    #[arg(long, value_enum, default_value_t = Congestion::System)]
    tcp_cc: Congestion,
    #[arg(long)]
    offload: bool,
    /// Atomically publish counters in a private runtime directory.
    #[arg(long)]
    status: Option<PathBuf>,
    /// Restore the controller's policy route after a procd respawn.
    #[arg(long)]
    openwrt: bool,
    /// Check credentials and options without creating interfaces or sockets.
    #[arg(long)]
    check: bool,
    /// Authenticate a client against the VPS without touching a live tunnel.
    #[arg(long, conflicts_with = "check")]
    probe: bool,
    /// Run a temporary authenticated speed-test listener for 180s, without TUN.
    #[arg(long, requires = "server", conflicts_with_all = ["check", "status", "rate_mbps"])]
    test_listen: bool,
    /// Measure TLS payload in both directions against --test-listen, without TUN.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=512),
          conflicts_with_all = ["check", "probe", "openwrt", "server", "status", "rate_mbps"])]
    test_mib: Option<u32>,
    /// Require a server profile (for systemd).
    #[arg(long, conflicts_with_all = ["openwrt", "probe"])]
    server: bool,
}

fn main() -> Result<()> {
    let args = Args::parse();
    ensure!(
        (8..=2048).contains(&args.queue),
        "queue capacity must be 8..2048 packets"
    );
    let profile = read_profile(&args.config)?;
    let threads = std::thread::available_parallelism().map_or(1, |v| v.get().min(8));
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(threads)
        .enable_all()
        .build()?
        .block_on(run(args, profile))
}

fn read_profile(path: &Path) -> Result<Profile> {
    let file = fs::File::open(path).context("open profile")?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.mode() & 0o077 == 0 && meta.len() <= 4 * 1024 * 1024,
        "profile must be a private regular file (0600, max 4 MiB)"
    );
    serde_json::from_reader(std::io::BufReader::new(file))
        .map_err(|_| anyhow::anyhow!("invalid profile"))
}

fn publish(path: &Path, status: Status) -> Result<()> {
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut f = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)?;
    let result = (|| -> Result<()> {
        f.write_all(&serde_json::to_vec(&status)?)?;
        fs::rename(&tmp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

async fn run(args: Args, profile: Profile) -> Result<()> {
    let mut tasks = JoinSet::new();
    let mut term = signal(SignalKind::terminate())?;
    let net = match profile {
        Profile::Client(client) => {
            ensure!(!args.server, "a server profile is required");
            ensure!(
                !args.openwrt || args.interface == "gt0",
                "unexpected OpenWrt interface"
            );
            let peer = Peer {
                id: client.id,
                warp: client.warp,
            };
            let dial = Arc::new(Dial::new(client, args.tcp_cc)?);
            if let Some(mib) = args.test_mib {
                return tokio::select! {
                    _ = term.recv() => bail!("link test interrupted"),
                    result = tokio::time::timeout(
                        Duration::from_secs(180), dial.test_link(args.mtu, args.lanes, mib)
                    ) => result.context("link test timed out")?,
                };
            }
            if args.probe {
                return dial.probe(args.mtu).await;
            }
            if args.check {
                return Ok(());
            }
            let net = Network::open(&args, false, &[peer])?;
            if args.openwrt {
                let status = std::process::Command::new("ip")
                    .args([
                        // This TUN is new. Never replace an unrelated route
                        // that appeared while procd was restarting us.
                        "-4", "route", "add", "default", "dev", "gt0", "table", "100", "metric",
                        "10", "proto", "186",
                    ])
                    .status()?;
                ensure!(status.success(), "cannot restore VPN policy route");
            }
            for lane in 0..args.lanes {
                tasks.spawn(dial.clone().run(net.clone(), lane));
            }
            net
        }
        Profile::Server(server) => {
            ensure!(
                !args.openwrt && !args.probe && args.test_mib.is_none(),
                "a client profile is required"
            );
            let peers: Vec<_> = server
                .peers
                .iter()
                .map(|p| Peer {
                    id: p.id,
                    warp: p.warp,
                })
                .collect();
            let revision = server.revision;
            let listener = Arc::new(Listener::new(server, args.tcp_cc)?);
            if args.check {
                return Ok(());
            }
            let socket = listener.bind().await?;
            if args.test_listen {
                return tokio::select! {
                    _ = term.recv() => Ok(()),
                    result = listener.test_listen(socket, args.mtu) => result,
                };
            }
            let net = Network::open(&args, true, &peers)?;
            // The very first ready status must identify the loaded allowlist.
            net.stats
                .revision
                .store(revision, std::sync::atomic::Ordering::Relaxed);
            let hup = signal(SignalKind::hangup())?;
            tasks.spawn(listener.run(socket, net.clone(), args.config.clone(), hup));
            net
        }
    };
    for queue in 0..net.devices.len() {
        tasks.spawn(net.clone().read(queue));
    }
    if let Some(path) = args.status.clone() {
        publish(&path, net.stats.status())?;
        let net = net.clone();
        tasks.spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            tick.tick().await;
            let mut failed = false;
            loop {
                tick.tick().await;
                // A temporary /tmp or /run failure must not tear down the TUN.
                match publish(&path, net.stats.status()) {
                    Ok(()) => failed = false,
                    Err(e) if !failed => {
                        eprintln!("status update failed, will retry: {e}");
                        failed = true;
                    }
                    Err(_) => {}
                }
            }
        });
    }
    eprintln!(
        "{} up, MTU {}, {} TUN queue(s)",
        args.interface, args.mtu, args.queues
    );
    tokio::select! {
        _=term.recv()=>{},
        _=tokio::signal::ctrl_c()=>{},
        result=tasks.join_next()=>{
            result.context("no workers")???;
            bail!("worker stopped unexpectedly");
        }
    }
    tasks.shutdown().await;
    if let Some(path) = args.status {
        let _ = fs::remove_file(path);
    }
    Ok(())
}
