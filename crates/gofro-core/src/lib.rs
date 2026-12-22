//! Profile types shared with the OpenWrt controller. Private keys never go into status.
#![forbid(unsafe_code)]

use std::{collections::HashSet, net::SocketAddrV4, time::Duration};

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

pub const MAX_LANES: u8 = 16;
pub const MAX_MTU: u16 = 1500;
pub const MAX_PROFILE: usize = 64 * 1024;
/// Per-lane connection budget. During a manual switch allow a second round
/// for a path where some authenticated sockets stall on their first transfer.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
pub const SWITCH_TIMEOUT: Duration = CONNECT_TIMEOUT.saturating_mul(2);

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub ca: String,
    pub certificate: String,
    pub private_key: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Client {
    pub endpoint: SocketAddrV4,
    pub server_name: String,
    pub id: u8,
    #[serde(default)]
    pub warp: bool,
    pub identity: Identity,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Authorization {
    pub id: u8,
    #[serde(default)]
    pub warp: bool,
    pub certificate: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Server {
    pub listen: SocketAddrV4,
    pub identity: Identity,
    pub peers: Vec<Authorization>,
    #[serde(default)]
    pub revision: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "mode", rename_all = "lowercase")]
pub enum Profile {
    Client(Client),
    Server(Server),
}

impl Client {
    pub fn validate(&self) -> Result<()> {
        ensure!((2..=254).contains(&self.id), "invalid client id");
        ensure!(
            self.endpoint.port() != 0
                && !self.endpoint.ip().is_unspecified()
                && !self.endpoint.ip().is_multicast()
                && !self.endpoint.ip().is_broadcast(),
            "invalid endpoint"
        );
        validate_dns_name(&self.server_name)?;
        ensure!(
            serde_json::to_vec(self)?.len() + 32 <= MAX_PROFILE,
            "client profile too large"
        );
        Ok(())
    }

    pub fn address(&self) -> String {
        format!("10.202.0.{}/32", self.id)
    }
}

pub fn validate_dns_name(name: &str) -> Result<()> {
    ensure!(
        name.contains('.')
            && !name.bytes().all(|c| c == b'.' || c.is_ascii_digit())
            && name.len() <= 253
            && name.split('.').all(|label| !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')),
        "invalid TLS server name"
    );
    Ok(())
}

impl Server {
    pub fn validate(&self) -> Result<()> {
        // Revoking the final client must still yield a deployable deny-all profile.
        ensure!(self.listen.port() != 0, "invalid listener");
        let mut ids = HashSet::new();
        for peer in &self.peers {
            ensure!(
                (2..=254).contains(&peer.id) && ids.insert(peer.id),
                "invalid or repeated client id"
            );
        }
        Ok(())
    }
}

#[derive(Debug, Default, Deserialize, Serialize)]
pub struct Status {
    #[serde(default)]
    pub revision: u64,
    pub connected: u32,
    /// Registered lanes temporarily bypassed while awaiting a heartbeat reply.
    #[serde(default)]
    pub stalled: u32,
    pub last_authenticated: u64,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub dropped: u64,
    #[serde(default)]
    pub dropped_invalid: u64,
    #[serde(default)]
    pub dropped_offline: u64,
    #[serde(default)]
    pub dropped_queue: u64,
    #[serde(default)]
    pub dropped_early: u64,
    #[serde(default)]
    pub ecn_marked: u64,
    pub sessions: u64,
    pub updated: u64,
}

impl Status {
    /// A registered socket may still be waiting for its heartbeat to return.
    pub fn has_responsive_lane(&self) -> bool {
        self.connected > self.stalled && self.last_authenticated != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registration_alone_cannot_confirm_a_stalled_tunnel() {
        let mut status = Status {
            connected: 8,
            ..Status::default()
        };
        assert!(!status.has_responsive_lane());
        status.last_authenticated = 1;
        assert!(status.has_responsive_lane());
        status.stalled = 7;
        assert!(status.has_responsive_lane());
        status.stalled = 8;
        assert!(!status.has_responsive_lane());
        status.connected = 0;
        status.stalled = 0;
        assert!(!status.has_responsive_lane());
    }
}
