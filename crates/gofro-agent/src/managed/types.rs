use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

pub const FRIEND_NAME_INPUT_LIMIT: usize = 1024;

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct FriendPeer {
    pub public_key: String,
    pub name: String,
    pub revoked: bool,
    pub can_share: bool,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct ManagedServerStatus {
    pub version: String,
    pub peers: Vec<FriendPeer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warp: Option<WarpStatus>,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct FriendNameInput {
    pub name: String,
}

pub fn validate_name(input: &str) -> Result<String> {
    let name = input.trim();
    if name.is_empty() || name.chars().count() > 60 || name.chars().any(char::is_control) {
        bail!("friend name must be 1-60 non-control characters");
    }
    Ok(name.to_owned())
}

pub fn validate_peer_key(value: &str) -> Result<()> {
    let bytes = value.as_bytes();
    if bytes.len() != 44
        || bytes[43] != b'='
        || !bytes[..43]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/'))
    {
        bail!("invalid certificate fingerprint");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_names_and_fingerprints() {
        assert_eq!(validate_name("  Friend  ").unwrap(), "Friend");
        assert!(validate_name("\n").is_err());
        assert!(validate_name(&"a".repeat(61)).is_err());
        assert!(validate_peer_key("Aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa=").is_ok());
        assert!(validate_peer_key("not-a-key").is_err());
    }
}

use std::net::Ipv4Addr;

pub const SOURCE_SUBNET: &str = "10.202.1.0/24";

/// Only authorized owners may use a second source address for WARP.
pub fn source_address(address: Ipv4Addr) -> Option<Ipv4Addr> {
    let [a, b, c, host] = address.octets();
    (a == 10 && b == 202 && c == 0 && (2..=254).contains(&host))
        .then_some(Ipv4Addr::new(10, 202, 1, host))
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct WarpStatus {
    pub installed: bool,
    pub enabled: bool,
    pub connected: bool,
}

#[cfg(test)]
mod warp_tests {
    use super::*;

    #[test]
    fn source_identities_are_one_to_one_and_never_include_the_gateway() {
        for host in 2..=254 {
            assert_eq!(
                source_address(Ipv4Addr::new(10, 202, 0, host)),
                Some(Ipv4Addr::new(10, 202, 1, host))
            );
        }
        for value in [
            "10.202.0.0",
            "10.202.0.1",
            "10.202.0.255",
            "10.202.1.2",
            "192.168.1.2",
        ] {
            assert_eq!(source_address(value.parse().unwrap()), None);
        }
    }
}
