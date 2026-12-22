//! Version 2: a binary message carries 1..=10 complete IPv4 datagrams.
//! Their own Total Length fields delimit them. No per-flow state or reassembly.
use std::net::Ipv4Addr;

use anyhow::{Result, ensure};
use gofro_core::MAX_MTU;
use smoltcp::wire::{IpProtocol, Ipv4Packet};

pub const BATCH: usize = 10;
pub const MAX_FRAME: usize = BATCH * MAX_MTU as usize;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Peer {
    pub id: u8,
    pub warp: bool,
}

impl Peer {
    pub fn owns(self, address: Ipv4Addr) -> bool {
        let [a, b, net, id] = address.octets();
        a == 10 && b == 202 && id == self.id && (net == 0 || (net == 1 && self.warp))
    }

    pub fn hello(self, lane: u8, mtu: u16) -> [u8; 8] {
        let [hi, lo] = mtu.to_be_bytes();
        [b'G', b'F', 2, self.id, u8::from(self.warp), lane, hi, lo]
    }
}

pub fn parse(data: &[u8], mtu: u16) -> Option<Ipv4Packet<&[u8]>> {
    let ip = Ipv4Packet::new_checked(data).ok()?;
    (ip.version() == 4 && ip.total_len() <= mtu && ip.verify_checksum()).then_some(ip)
}

// Only called on a previously validated datagram. The IPv4 header changes;
// neither the TCP pseudo-header nor the transport payload is modified.
pub fn mark_congestion(data: &mut [u8]) -> bool {
    let Ok(mut ip) = Ipv4Packet::new_checked(data) else {
        return false;
    };
    if ip.ecn() == 0 {
        return false;
    }
    ip.set_ecn(0b11);
    ip.fill_checksum();
    true
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub struct Flow {
    pub hash: u64,
    pub class: Class,
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum Class {
    Control,
    Ack,
    Tcp,
    Udp,
    Other,
}

impl Flow {
    // Keep at least four bulk connections alongside DNS and TCP control
    // traffic. Losing one or two of the usual eight lanes still leaves one
    // dedicated to ACKs and short exchanges.
    fn ack_lanes(count: usize) -> usize {
        if count >= 6 { count / 4 } else { 0 }
    }

    pub fn bulk_lanes(count: usize) -> usize {
        count - usize::from(count >= 4) - Self::ack_lanes(count)
    }

    fn ack_lane(self, count: usize) -> Option<usize> {
        let lanes = Self::ack_lanes(count);
        (lanes != 0).then(|| Self::bulk_lanes(count) + self.hash as usize % lanes)
    }

    // These packets need no flow tracking or burst credit.
    pub fn fixed_lane(self, count: usize) -> Option<usize> {
        match self.class {
            Class::Control if count >= 4 => Some(count - 1),
            Class::Control => Some(self.hash as usize % count),
            Class::Ack => self.ack_lane(count),
            _ => None,
        }
    }

    pub fn lane(self, count: usize) -> usize {
        self.fixed_lane(count)
            .unwrap_or_else(|| self.hash as usize % Self::bulk_lanes(count))
    }

    pub fn short_lane(self, count: usize) -> Option<usize> {
        match self.class {
            Class::Udp if count >= 4 => Some(count - 1),
            Class::Tcp => self.ack_lane(count),
            _ => None,
        }
    }
}

// Keep a TCP/UDP conversation on one connection. All fragments of a datagram
// must choose the same lane, even though later fragments have no port fields.
pub fn flow(ip: &Ipv4Packet<&[u8]>) -> Flow {
    let mut value = u64::from(u32::from(ip.src_addr())) << 32 | u64::from(u32::from(ip.dst_addr()));
    value ^= u64::from(u8::from(ip.next_header())).rotate_left(27);
    let mut class = if ip.next_header() == IpProtocol::Icmp {
        Class::Control
    } else {
        Class::Other
    };
    if matches!(ip.next_header(), IpProtocol::Tcp | IpProtocol::Udp)
        && !ip.more_frags()
        && ip.frag_offset() == 0
        && let Some(ports) = ip.payload().first_chunk::<4>()
    {
        let [a, b, c, d] = *ports;
        let ports = [u16::from_be_bytes([a, b]), u16::from_be_bytes([c, d])];
        class = if ports.contains(&53) {
            Class::Control
        } else if ip.next_header() == IpProtocol::Udp {
            Class::Udp
        } else {
            let tcp = ip.payload();
            // ECE/CWR may accompany an ACK on an ECN-capable connection.
            if tcp.len() >= 20
                && tcp[13] & 0x3f == 0x10
                && usize::from(tcp[12] >> 4) * 4 == tcp.len()
            {
                Class::Ack
            } else {
                Class::Tcp
            }
        };
        value ^= u64::from(u32::from_be_bytes([a, b, c, d])).rotate_left(41);
    }
    // Mix both halves into the low bits used by the fixed-size fallback.
    let mixed = (value ^ (value >> 32)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    Flow {
        hash: mixed ^ (mixed >> 32),
        class,
    }
}

pub struct Batch<'a> {
    pub packets: [&'a [u8]; BATCH],
    pub count: usize,
}

pub fn unpack(mut data: &[u8], peer: Peer, server: bool, mtu: u16) -> Result<Batch<'_>> {
    ensure!(
        !data.is_empty() && data.len() <= MAX_FRAME,
        "invalid message length"
    );
    let mut batch = Batch {
        packets: [&[]; BATCH],
        count: 0,
    };
    // Validate the entire message before allowing even its first packet into TUN.
    while !data.is_empty() {
        ensure!(batch.count < BATCH, "too many datagrams");
        let ip = parse(data, mtu).ok_or_else(|| anyhow::anyhow!("invalid IPv4 packet"))?;
        let address = if server { ip.src_addr() } else { ip.dst_addr() };
        ensure!(
            peer.owns(address),
            "address not authorized for this certificate"
        );
        let (packet, rest) = data.split_at(ip.total_len() as usize);
        batch.packets[batch.count] = packet;
        batch.count += 1;
        data = rest;
    }
    Ok(batch)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROUTER: Peer = Peer { id: 2, warp: true };
    const FRIEND: Peer = Peer { id: 3, warp: false };

    fn udp(net: u8, id: u8, port: u16) -> [u8; 28] {
        let mut buf = [0; 28];
        let mut p = Ipv4Packet::new_unchecked(&mut buf[..]);
        p.set_version(4);
        p.set_header_len(20);
        p.set_total_len(28);
        p.set_hop_limit(64);
        p.set_src_addr(Ipv4Addr::new(10, 202, net, id));
        p.set_dst_addr(Ipv4Addr::new(1, 1, 1, 1));
        p.set_next_header(IpProtocol::Udp);
        p.fill_checksum();
        buf[20..22].copy_from_slice(&port.to_be_bytes());
        buf[22..26].copy_from_slice(&[0, 53, 0, 8]);
        buf
    }

    #[test]
    fn rejects_spoofing_truncation_and_invalid_tail_before_injection() {
        let p = udp(0, 2, 1000);
        let mut data = p.repeat(2);
        assert_eq!(unpack(&data, ROUTER, true, 1500).unwrap().count, 2);
        assert!(unpack(&data, FRIEND, true, 1500).is_err());
        assert!(unpack(&data, ROUTER, false, 1500).is_err());
        assert!(unpack(&p.repeat(11), ROUTER, true, 1500).is_err());
        assert!(unpack(&[], ROUTER, true, 1500).is_err());
        for n in 1..28 {
            assert!(unpack(&data[..28 + n], ROUTER, true, 1500).is_err());
        }
        data[28 + 8] ^= 1;
        assert!(unpack(&data, ROUTER, true, 1500).is_err());
        assert!(unpack(&udp(1, 2, 1), ROUTER, true, 1500).is_ok());
        assert!(unpack(&udp(1, 3, 1), FRIEND, true, 1500).is_err());
        assert!(unpack(&udp(2, 2, 1), ROUTER, true, 1500).is_err());
    }

    #[test]
    fn classifies_ack_with_options_but_keeps_tcp_data_and_fragments_on_bulk_lanes() {
        let mut buf = [0; 53];
        buf[..28].copy_from_slice(&udp(0, 2, 1000));
        let mut ip = Ipv4Packet::new_unchecked(&mut buf[..]);
        ip.set_next_header(IpProtocol::Tcp);
        ip.set_total_len(52);
        ip.fill_checksum();
        buf[22..24].copy_from_slice(&443u16.to_be_bytes());
        buf[32] = 8 << 4;
        buf[33] = 0x10;
        let ack = flow(&parse(&buf, 1500).unwrap());
        assert_eq!(ack.class, Class::Ack);
        buf[33] = 0x50;
        assert_eq!(flow(&parse(&buf, 1500).unwrap()), ack);
        buf[33] = 0x11;
        assert_eq!(flow(&parse(&buf, 1500).unwrap()).class, Class::Tcp);
        buf[33] = 0x10;
        for n in 1..=gofro_core::MAX_LANES as usize {
            assert!(ack.lane(n) < n);
            assert_eq!(ack.lane(n) >= Flow::bulk_lanes(n), n >= 6);
        }
        let mut ip = Ipv4Packet::new_unchecked(&mut buf[..]);
        ip.set_total_len(53);
        ip.fill_checksum();
        let data = flow(&parse(&buf, 1500).unwrap());
        assert_eq!(data.class, Class::Tcp);
        assert!(data.lane(8) < 5);
        assert_eq!(data.short_lane(8), Some(ack.lane(8)));
        let mut ip = Ipv4Packet::new_unchecked(&mut buf[..]);
        ip.set_total_len(52);
        ip.set_more_frags(true);
        ip.fill_checksum();
        let fragment = flow(&parse(&buf, 1500).unwrap());
        assert_eq!(fragment.class, Class::Other);
        assert!(fragment.lane(8) < 5);
        assert!(fragment.short_lane(8).is_none());
    }

    #[test]
    fn bulk_ack_and_dns_lanes_remain_disjoint_as_capacity_changes() {
        for (n, bulk) in [
            (1, 1),
            (3, 3),
            (4, 3),
            (5, 4),
            (6, 4),
            (7, 5),
            (8, 5),
            (12, 8),
            (16, 11),
        ] {
            assert_eq!(Flow::bulk_lanes(n), bulk);
            for hash in 0..32 {
                let f = |class| Flow { hash, class };
                let ack = f(Class::Ack);
                let tcp = f(Class::Tcp);
                assert!(tcp.lane(n) < bulk);
                assert!(f(Class::Udp).lane(n) < bulk);
                assert_eq!(tcp.short_lane(n), ack.fixed_lane(n));
                if n >= 6 {
                    assert!((bulk..n - 1).contains(&ack.lane(n)));
                } else {
                    assert_eq!(ack.fixed_lane(n), None);
                    assert!(ack.lane(n) < bulk);
                }
                if n >= 4 {
                    assert_eq!(f(Class::Control).lane(n), n - 1);
                    assert_eq!(f(Class::Udp).short_lane(n), Some(n - 1));
                } else {
                    assert_eq!(f(Class::Udp).short_lane(n), None);
                }
            }
        }
    }

    #[test]
    fn distributes_twenty_flows_and_keeps_fragments_together() {
        let mut hits = [0; 4];
        for port in 1000..1020 {
            let mut datagram = udp(0, 2, port);
            assert_eq!(flow(&parse(&datagram, 1500).unwrap()).lane(5), 4);
            datagram[22..24].copy_from_slice(&443u16.to_be_bytes());
            let f = flow(&parse(&datagram, 1500).unwrap());
            assert_eq!(f.class, Class::Udp);
            assert_eq!(f.short_lane(5), Some(4));
            hits[f.lane(5)] += 1;
        }
        assert!(hits.iter().all(|n| *n > 0));
        let mut a = udp(0, 2, 1000);
        let mut b = udp(0, 2, 2000);
        let mut first = Ipv4Packet::new_unchecked(&mut a[..]);
        first.set_more_frags(true);
        first.fill_checksum();
        let mut second = Ipv4Packet::new_unchecked(&mut b[..]);
        second.set_frag_offset(8);
        second.fill_checksum();
        assert_eq!(
            flow(&parse(&a, 1500).unwrap()),
            flow(&parse(&b, 1500).unwrap())
        );
    }
}
