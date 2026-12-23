//! Short-lived nftables permissions. Only a working tunnel earns a renewal.
use std::{
    net::{Ipv4Addr, UdpSocket},
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

use anyhow::{Result, anyhow};
use hickory_proto::{
    op::{Message, MessageType, Query, ResponseCode},
    rr::{Name, RecordType},
};
use socket2::SockRef;
use tracing::{info, warn};

use crate::{AppState, controller, dataplane, network};

const INTERVAL: Duration = Duration::from_secs(2);
const MAX_WAIT: Duration = Duration::from_millis(700);

// Require a real reply through gt0. A live TLS connection alone says nothing
// about forwarding, NAT, the server's firewall, or Cloudflare connectivity.
fn probe(mark: u32, address: Ipv4Addr) -> Result<bool> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    #[cfg(target_os = "linux")]
    {
        // Use the very same policy route as other marked traffic. The OUTPUT
        // rule rejects probe packets that would otherwise escape via WAN.
        SockRef::from(&socket).set_mark(mark)?;
    }
    socket.set_read_timeout(Some(MAX_WAIT))?;
    socket.set_write_timeout(Some(MAX_WAIT))?;
    socket.connect((address, 53))?;
    let mut request = Message::new();
    let mut id = [0; 2];
    openssl::rand::rand_bytes(&mut id)?;
    request
        .set_id(u16::from_be_bytes(id))
        .set_recursion_desired(true)
        .add_query(Query::query(Name::root(), RecordType::NS));
    socket.send(&request.to_vec()?)?;
    let mut buf = [0u8; 1536];
    let n = socket.recv(&mut buf)?;
    let reply = Message::from_vec(&buf[..n])?;
    Ok(reply.message_type() == MessageType::Response
        && reply.id() == request.id()
        && reply.queries() == request.queries()
        && reply.response_code() == ResponseCode::NoError
        && reply
            .answers()
            .iter()
            .any(|r| r.record_type() == RecordType::NS))
}

fn reachable(mark: u32, address: Ipv4Addr) -> bool {
    // Lose one datagram without retiring working NAT sessions. Fresh source
    // ports and IDs on retry; even four timeouts fit inside a six-second lease.
    (0..2).any(|_| probe(mark, address).unwrap_or(false))
}

fn responsive() -> bool {
    network::core_status().is_some_and(|s| s.has_responsive_lane())
        && std::path::Path::new("/sys/class/net/gt0/tun_flags").exists()
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct Paths {
    policy: bool,
    vpn: bool,
    warp: bool,
}

impl Paths {
    fn select(enabled: bool, tunnel: bool, warp: bool) -> Self {
        Self {
            policy: !enabled || tunnel,
            vpn: enabled && tunnel,
            warp: enabled && tunnel && warp,
        }
    }
}

fn update(
    state: &AppState,
    previous: &mut Paths,
    missing_since: &mut Option<Instant>,
) -> Result<()> {
    if state.routing_degraded.load(Ordering::Relaxed) {
        if let Ok(lock) = network::lock_apply(state) {
            controller::reconcile_locked(state, &lock)?;
        }
        return Ok(());
    }
    let (enabled, key, warp_source) = {
        let Ok(cfg) = state.config.try_lock() else {
            return Ok(());
        };
        let egress = dataplane::VpnEgress::from_config(&cfg);
        (
            egress.enabled,
            cfg.active_server_key.clone(),
            egress.warp_source,
        )
    };
    // Give procd time to restart a crashed process. A functioning Core
    // publishes status even when the WAN is down: never restart it for that.
    if enabled && (network::core_status().is_none() || !network::service_active("gt0")?) {
        if missing_since.get_or_insert_with(Instant::now).elapsed() >= Duration::from_secs(8)
            && let Ok(lock) = network::lock_apply(state)
        {
            *missing_since = None;
            controller::reconcile_locked(state, &lock)?;
            return Ok(());
        }
    } else {
        *missing_since = None;
    }
    let check_warp = warp_source.is_some()
        && state
            .routing
            .try_read()
            .is_ok_and(|policy| policy.uses_warp());
    let mut tunnel = false;
    let mut warp = false;
    if enabled && responsive() {
        tunnel = reachable(dataplane::VPN_MARK, Ipv4Addr::new(1, 1, 1, 1));
        if tunnel && check_warp {
            warp = reachable(dataplane::WARP_MARK, Ipv4Addr::new(1, 0, 0, 1));
        }
        tunnel &= responsive();
    }
    // Probes never hold the apply/configuration lock. Discard a result from
    // the previous peer if a switch finished while the requests were in flight.
    let Ok(_apply) = network::lock_apply(state) else {
        return Ok(());
    };
    let Ok(cfg) = state.config.try_lock() else {
        return Ok(());
    };
    if cfg.active_server_key != key
        || cfg.vpn_enabled != enabled
        || dataplane::VpnEgress::from_config(&cfg).warp_source != warp_source
        || (warp_source.is_some()
            && state
                .routing
                .try_read()
                .is_ok_and(|policy| policy.uses_warp()))
            != check_warp
        || state.routing_degraded.load(Ordering::Relaxed)
        || !state.fake_dns.is_active()
    {
        return Ok(());
    }
    let paths = Paths::select(enabled, tunnel, warp);
    // The kernel clock still advances while this process is suspended.
    // Native DNS sockets opened after expiry must be reclassified even
    // when both in-memory path flags are unchanged on resume.
    let reactivated = paths.policy
        && (!dataplane::policy_live(&state.lan) || (paths.vpn && !state.fake_dns.paths().0));
    if let Err(error) = dataplane::refresh(&state.lan, paths.policy, paths.warp) {
        state.routing_degraded.store(true, Ordering::Relaxed);
        return Err(error);
    }
    state.fake_dns.set_paths(paths.vpn, paths.warp);
    drop(cfg);
    if reactivated || paths != *previous {
        info!(
            vpn = paths.vpn,
            warp = paths.warp,
            "updated reachable exits"
        );
        if previous.vpn && !paths.vpn {
            network::retire_tunnel_flows(false)?;
        } else if previous.warp && !paths.warp {
            network::retire_tunnel_flows(true)?;
        }
        network::cleanup_dns_flows(state)?;
        *previous = paths;
    }
    // A procd restart recreates the TUN without recreating its policy route.
    if enabled && !tunnel && responsive() {
        network::apply_mode(state, "tunnel-up")?;
    }
    Ok(())
}

pub(crate) async fn monitor(state: AppState) {
    let mut previous = Paths::default();
    let mut missing_since = None;
    loop {
        let start = Instant::now();
        let worker = state.clone();
        let result = tokio::task::spawn_blocking(move || {
            update(&worker, &mut previous, &mut missing_since)?;
            Ok::<_, anyhow::Error>((previous, missing_since))
        })
        .await
        .map_err(|e| anyhow!(e))
        .and_then(|r| r);
        match result {
            Ok(next) => (previous, missing_since) = next,
            Err(error) => {
                state.fake_dns.set_paths(false, false);
                warn!(%error, "cannot renew routing; falling back to Direct");
            }
        }
        tokio::time::sleep(
            INTERVAL
                .saturating_sub(start.elapsed())
                .max(Duration::from_millis(200)),
        )
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_disables_every_tunnel_path_until_verified_recovery() {
        for warp in [false, true] {
            let down = Paths::select(true, false, warp);
            assert!(!down.policy && !down.vpn && !down.warp);
            let off = Paths::select(false, true, warp);
            assert!(off.policy && !off.vpn && !off.warp);
            let up = Paths::select(true, true, warp);
            assert!(up.policy && up.vpn && up.warp == warp);
        }
    }
}
