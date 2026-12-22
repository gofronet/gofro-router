use std::{
    collections::HashMap,
    net::Ipv4Addr,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicU32, Ordering::Relaxed},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use bytes::Bytes;
use gofro_core::{MAX_LANES, MAX_MTU, Status};
use portable_atomic::AtomicU64;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};
use tun_rs::{AsyncDevice, DeviceBuilder, GROTable, VIRTIO_NET_HDR_LEN};

use crate::packet::{self, BATCH, Class, Flow, Peer};

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(Default)]
pub struct Counters {
    pub revision: AtomicU64,
    pub connected: AtomicU32,
    stalled: AtomicU32,
    pub last_authenticated: AtomicU64,
    pub rx: AtomicU64,
    pub tx: AtomicU64,
    invalid: AtomicU64,
    offline: AtomicU64,
    overflow: AtomicU64,
    early: AtomicU64,
    marked: AtomicU64,
    pub sessions: AtomicU64,
}

impl Counters {
    pub fn status(&self) -> Status {
        let dropped_invalid = self.invalid.load(Relaxed);
        let dropped_offline = self.offline.load(Relaxed);
        let dropped_queue = self.overflow.load(Relaxed);
        let dropped_early = self.early.load(Relaxed);
        Status {
            revision: self.revision.load(Relaxed),
            connected: self.connected.load(Relaxed),
            stalled: self.stalled.load(Relaxed),
            last_authenticated: self.last_authenticated.load(Relaxed),
            rx_bytes: self.rx.load(Relaxed),
            tx_bytes: self.tx.load(Relaxed),
            dropped: dropped_invalid + dropped_offline + dropped_queue + dropped_early,
            dropped_invalid,
            dropped_offline,
            dropped_queue,
            dropped_early,
            ecn_marked: self.marked.load(Relaxed),
            sessions: self.sessions.load(Relaxed),
            updated: now(),
        }
    }
}

// Account in datagrams, so coalescing a GSO burst does not silently multiply
// the queue's memory limit by the maximum frame size.
struct Frame {
    data: Bytes,
    budget: OwnedSemaphorePermit,
}

struct Slot {
    lane: u8,
    stalled: bool,
    generation: u64,
    sender: mpsc::Sender<Frame>,
    budget: Arc<Semaphore>,
    signal_after: Mutex<Instant>,
}

impl Slot {
    // Signal congestion while there is still room for in-flight traffic.
    // One large TCP segment per lane per interval, never DNS, ACKs or UDP.
    fn signal_due(&self, now: Instant) -> bool {
        let mut next = self.signal_after.lock().unwrap();
        if now < *next {
            return false;
        }
        *next = now + Duration::from_millis(20);
        true
    }

    fn enqueue(&self, class: Class, packets: &[&[u8]], stats: &Counters) -> usize {
        let free = self.budget.available_permits();
        // A GSO burst may only partially fit. Keep the longest prefix that
        // fits without waiting for space or displacing already queued packets.
        let mut count = packets.len().min(free);
        if count < packets.len() {
            stats
                .overflow
                .fetch_add((packets.len() - count) as u64, Relaxed);
        }
        if count == 0 {
            return 0;
        }
        let last = packets[count - 1];
        let signal = count == packets.len()
            && class == Class::Tcp
            && last.len() >= 1000
            && free < self.sender.max_capacity() * 3 / 5
            && self.signal_due(Instant::now());
        let Ok(mut budget) = self.budget.clone().try_acquire_many_owned(count as u32) else {
            stats.overflow.fetch_add(count as u64, Relaxed);
            return 0;
        };
        let mut data = if count == 1 {
            last.to_vec()
        } else {
            packets[..count].concat()
        };
        if signal {
            let offset = data.len() - last.len();
            if packet::mark_congestion(&mut data[offset..]) {
                stats.marked.fetch_add(1, Relaxed);
            } else {
                // A sender without ECN needs a loss signal. Release that
                // packet's permit now, including for a one-packet frame.
                data.truncate(offset);
                stats.early.fetch_add(1, Relaxed);
                count -= 1;
                if count == 0 {
                    return 0;
                }
                drop(budget.split(1));
            }
        }
        let frame = Frame {
            data: Bytes::from(data),
            budget,
        };
        if self.sender.try_send(frame).is_ok() {
            count
        } else {
            stats.overflow.fetch_add(count as u64, Relaxed);
            0
        }
    }
}

pub struct Link {
    pub peer: Peer,
    slots: RwLock<Vec<Slot>>,
    flows: Mutex<Assignments>,
}

// Keep established conversations on the same connection. For new traffic,
// spread the active flows first, breaking ties by remaining queue capacity.
// One slow outer TCP connection should not end up carrying half the family.
struct Assignments {
    active: HashMap<Flow, Assignment>,
    counts: [usize; MAX_LANES as usize],
    // Index by lane number: the usable slot prefix changes on heartbeat loss.
    // Counts can include recently completed flows until the next sweep.
    last_bulk: [Instant; MAX_LANES as usize],
    last_sweep: Instant,
}

struct Assignment {
    queue: Queue,
    last: Instant,
}

enum Queue {
    Short { next: Instant },
    Bulk { lane: u8, since: Instant },
}

impl Assignments {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            active: HashMap::new(),
            counts: [0; MAX_LANES as usize],
            last_bulk: [now; MAX_LANES as usize],
            last_sweep: now,
        }
    }

    fn spare_lane(
        bulk: &[Slot],
        current: u8,
        packets: usize,
        last_bulk: &[Instant],
        now: Instant,
        overflow: bool,
    ) -> Option<usize> {
        if overflow {
            // A burst that would be dropped can move to a mostly empty queue.
            let (i, free) = bulk
                .iter()
                .enumerate()
                .filter(|(_, slot)| slot.lane != current)
                .map(|(i, slot)| (i, slot.budget.available_permits()))
                .max_by_key(|&(_, free)| free)?;
            return (free >= packets.max(bulk[i].sender.max_capacity() * 3 / 4)).then_some(i);
        }
        // A momentarily empty queue can still be carrying a large transfer.
        // Claim only an idle lane. The caller records the new activity before
        // releasing the lock, so two flows cannot claim it at the same time.
        bulk.iter().rposition(|slot| {
            slot.lane != current
                && now.duration_since(last_bulk[slot.lane as usize]) >= Duration::from_millis(500)
                && slot.budget.available_permits() == slot.sender.max_capacity()
        })
    }

    fn pick(&mut self, flow: Flow, slots: &[Slot], now: Instant, packets: usize) -> usize {
        const LIMIT: usize = 2048;
        if now.duration_since(self.last_sweep) >= Duration::from_secs(1) {
            self.last_sweep = now;
            self.active.retain(|_, route| {
                if now.duration_since(route.last) > Duration::from_secs(3) {
                    if let Queue::Bulk { lane, .. } = route.queue {
                        self.counts[lane as usize] -= 1;
                    }
                    false
                } else {
                    true
                }
            });
        }
        if self.active.len() == LIMIT && !self.active.contains_key(&flow) {
            // A flood of one-packet flows cannot grow this table without bound.
            return flow.lane(slots.len());
        }
        let route = self.active.entry(flow).or_insert(Assignment {
            queue: Queue::Short { next: now },
            last: now,
        });
        let last = std::mem::replace(&mut route.last, now);
        let bulk = &slots[..Flow::bulk_lanes(slots.len())];
        match &mut route.queue {
            Queue::Short { next } => {
                // Give a sparse exchange (including UDP/443) the same low delay
                // as DNS and ACKs. Allow the first two typical TCP windows
                // or 16 UDP packets, then one packet per 4 ms.
                if let Some(i) = flow.short_lane(slots.len()) {
                    // Finish short HTTPS responses before competing with bulk
                    // traffic. Switch larger flows at a window boundary to
                    // limit reordering between TLS connections.
                    let credit = if flow.class == Class::Tcp {
                        Duration::from_millis(128)
                    } else {
                        Duration::from_millis(64)
                    };
                    let new_window = flow.class == Class::Tcp
                        && next.duration_since(last) >= credit / 2
                        && (Duration::from_millis(2)..=Duration::from_millis(150))
                            .contains(&now.duration_since(last));
                    let end = (*next).max(now) + Duration::from_millis(4 * packets as u64);
                    if !new_window && end.duration_since(now) <= credit {
                        *next = end;
                        return i;
                    }
                }
            }
            Queue::Bulk { lane, since } => {
                if let Ok(i) = bulk.binary_search_by_key(lane, |slot| slot.lane) {
                    let free = bulk[i].budget.available_permits();
                    let overflow = free < packets;
                    let age = now.duration_since(*since);
                    // Several large transfers can remain on one slow socket
                    // after all the others drain. Move at a gap in a TCP burst
                    // to limit reordering, and only with a real backlog.
                    if flow.class == Class::Tcp
                        && age >= Duration::from_millis(250)
                        && (overflow
                            || (age >= Duration::from_secs(2)
                                && self.counts[*lane as usize] > 1
                                && free + 32 <= bulk[i].sender.max_capacity()
                                && now.duration_since(last) >= Duration::from_millis(20)))
                        && let Some(j) =
                            Self::spare_lane(bulk, *lane, packets, &self.last_bulk, now, overflow)
                    {
                        self.counts[*lane as usize] -= 1;
                        *lane = bulk[j].lane;
                        *since = now;
                        self.counts[*lane as usize] += 1;
                        self.last_bulk[*lane as usize] = now;
                        return j;
                    }
                    self.last_bulk[*lane as usize] = now;
                    return i;
                }
                self.counts[*lane as usize] -= 1;
            }
        }
        let i = (0..bulk.len())
            .min_by_key(|&i| {
                let slot = &bulk[i];
                (
                    self.counts[slot.lane as usize],
                    std::cmp::Reverse(slot.budget.available_permits()),
                )
            })
            .unwrap();
        let lane = bulk[i].lane;
        route.queue = Queue::Bulk { lane, since: now };
        self.counts[lane as usize] += 1;
        self.last_bulk[lane as usize] = now;
        i
    }
}

impl Link {
    fn new(peer: Peer) -> Self {
        Self {
            peer,
            slots: RwLock::new(Vec::new()),
            flows: Mutex::new(Assignments::new()),
        }
    }

    pub fn register<'a>(&'a self, lane: u8, stats: &'a Counters, capacity: usize) -> Lease<'a> {
        let (sender, receiver) = mpsc::channel(capacity);
        let mut slots = self.slots.write().unwrap();
        let generation = stats.sessions.fetch_add(1, Relaxed) + 1;
        let slot = Slot {
            lane,
            stalled: false,
            generation,
            sender,
            budget: Arc::new(Semaphore::new(capacity)),
            signal_after: Mutex::new(Instant::now()),
        };
        if let Some(old) = slots.iter_mut().find(|s| s.lane == lane) {
            if old.stalled {
                stats.stalled.fetch_sub(1, Relaxed);
            }
            *old = slot;
        } else {
            slots.push(slot);
            stats.connected.fetch_add(1, Relaxed);
        }
        slots.sort_unstable_by_key(|s| (s.stalled, s.lane));
        stats.last_authenticated.store(now(), Relaxed);
        Lease {
            link: self,
            stats,
            generation,
            receiver,
            pending: None,
            sending: 0,
        }
    }

    pub fn set_stalled(&self, generation: u64, stalled: bool, stats: &Counters) {
        let mut slots = self.slots.write().unwrap();
        let Some(slot) = slots.iter_mut().find(|s| s.generation == generation) else {
            return; // A replacement already owns this lane.
        };
        if slot.stalled == stalled {
            return;
        }
        slot.stalled = stalled;
        if stalled {
            stats.stalled.fetch_add(1, Relaxed);
        } else {
            stats.stalled.fetch_sub(1, Relaxed);
        }
        // Keep the usable prefix sorted by lane for Assignments::pick. No
        // clock reads, copying or allocation on the packet dispatch path.
        slots.sort_unstable_by_key(|s| (s.stalled, s.lane));
    }

    fn enqueue(&self, flow: Flow, packets: &[&[u8]], stats: &Counters) -> usize {
        let slots = self.slots.read().unwrap();
        if slots.is_empty() {
            stats.offline.fetch_add(packets.len() as u64, Relaxed);
            return 0;
        }
        // If the whole path is slow there's no better route. Leave the last
        // resort available until the normal connection timeout expires.
        let slots = if !slots[0].stalled && slots.last().unwrap().stalled {
            &slots[..slots.partition_point(|s| !s.stalled)]
        } else {
            &slots[..]
        };
        // A slow connection cannot block reading other packets from the TUN.
        let index = if slots.len() == 1 {
            0
        } else if let Some(i) = flow.fixed_lane(slots.len()) {
            i
        } else {
            self.flows
                .lock()
                .unwrap()
                .pick(flow, slots, Instant::now(), packets.len())
        };
        slots[index].enqueue(flow.class, packets, stats)
    }
}

pub struct Lease<'a> {
    link: &'a Link,
    stats: &'a Counters,
    pub generation: u64,
    receiver: mpsc::Receiver<Frame>,
    pending: Option<Frame>,
    // Packets removed from the queue but still waiting for pacing or a write.
    sending: usize,
}

impl Lease<'_> {
    // Only the first receive may wait. No batching timer on DNS or TCP ACKs.
    pub async fn next(&mut self) -> Option<Bytes> {
        debug_assert_eq!(self.sending, 0);
        let first = match self.pending.take() {
            Some(frame) => frame,
            None => self.receiver.recv().await?,
        };
        if self.receiver.is_closed() {
            // A replacement may have closed this lane while recv was waiting.
            self.pending = Some(first);
            return None;
        }
        let mut count = first.budget.num_permits();
        let mut combined = None;
        while count < BATCH {
            let Ok(frame) = self.receiver.try_recv() else {
                break;
            };
            let packets = frame.budget.num_permits();
            if count + packets > BATCH {
                self.pending = Some(frame);
                break;
            }
            count += packets;
            let buf = combined.get_or_insert_with(|| {
                let mut bytes = Vec::with_capacity((first.data.len() + frame.data.len()).max(1500));
                bytes.extend_from_slice(&first.data);
                bytes
            });
            buf.extend_from_slice(&frame.data);
        }
        self.sending = count;
        Some(combined.map_or(first.data, Bytes::from))
    }

    pub fn sent(&mut self, bytes: usize) {
        debug_assert_ne!(self.sending, 0);
        self.sending = 0;
        self.stats.tx.fetch_add(bytes as u64, Relaxed);
    }
}

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        let mut slots = self.link.slots.write().unwrap();
        if let Some(i) = slots.iter().position(|s| s.generation == self.generation) {
            if slots.remove(i).stalled {
                self.stats.stalled.fetch_sub(1, Relaxed);
            }
            self.stats.connected.fetch_sub(1, Relaxed);
        }
        drop(slots);
        // The sender was removed or replaced. Include the prefetched frame
        // and count IP packets, not WebSocket messages, on a disconnect.
        let mut lost = self.sending + self.pending.take().map_or(0, |f| f.budget.num_permits());
        while let Ok(frame) = self.receiver.try_recv() {
            lost += frame.budget.num_permits();
        }
        self.stats.offline.fetch_add(lost as u64, Relaxed);
    }
}

pub struct Network {
    pub stats: Counters,
    pub pacer: crate::pacing::Pacer,
    pub devices: Vec<AsyncDevice>,
    pub server: bool,
    pub mtu: u16,
    pub queue: usize,
    pub offload: bool,
    links: RwLock<Vec<Option<Arc<Link>>>>,
}

impl Network {
    pub fn open(args: &crate::Args, server: bool, peers: &[Peer]) -> Result<Arc<Self>> {
        let name = &args.interface;
        ensure!(
            name.len() <= 15
                && !name.is_empty()
                && name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')),
            "invalid TUN name"
        );
        // /proc/net/dev is relative to the calling process's network namespace.
        ensure!(
            !std::fs::read_to_string("/proc/net/dev")?
                .lines()
                .any(|l| l.split_once(':').is_some_and(|(n, _)| n.trim() == name)),
            "interface {name} already exists"
        );
        let mut links: Vec<_> = (0..256).map(|_| None).collect();
        for &peer in peers {
            links[peer.id as usize] = Some(Arc::new(Link::new(peer)));
        }
        let (id, prefix) = if server { (1, 24) } else { (peers[0].id, 32) };
        let first = DeviceBuilder::new()
            .name(name)
            .mtu(args.mtu)
            .ipv4(Ipv4Addr::new(10, 202, 0, id), prefix, None)
            .multi_queue(args.queues > 1)
            .offload(args.offload)
            .enable(true)
            .build_async()
            .context("open Linux TUN (need /dev/net/tun and CAP_NET_ADMIN)")?;
        let mut devices = vec![first];
        for _ in 1..args.queues {
            devices.push(devices[0].try_clone().context("add TUN queue")?);
        }
        Ok(Arc::new(Self {
            stats: Counters::default(),
            pacer: crate::pacing::Pacer::new(args.rate_mbps),
            devices,
            links: RwLock::new(links),
            server,
            mtu: args.mtu,
            queue: args.queue,
            offload: args.offload,
        }))
    }

    pub fn link(&self, id: u8) -> Option<Arc<Link>> {
        self.links.read().unwrap()[id as usize].clone()
    }

    pub fn replace_peers(&self, peers: impl Iterator<Item = (Peer, bool)>) {
        // A reissued address must never inherit queues belonging to the old certificate.
        let mut next = vec![None; 256];
        let mut links = self.links.write().unwrap();
        for (peer, unchanged) in peers {
            let i = peer.id as usize;
            next[i] = if unchanged {
                links[i].take()
            } else {
                Some(Arc::new(Link::new(peer)))
            };
        }
        *links = next;
    }

    fn route(&self, data: &[u8]) -> Option<(Ipv4Addr, Flow)> {
        let ip = packet::parse(data, self.mtu)?;
        if ip.total_len() as usize != data.len() {
            return None;
        }
        let addr = if self.server {
            ip.dst_addr()
        } else {
            ip.src_addr()
        };
        Some((addr, packet::flow(&ip)))
    }

    fn dispatch(&self, bufs: &[Vec<u8>], sizes: &[usize]) {
        // GSO usually returns many segments destined for one lane. Verify
        // every IP header before grouping; never assume a common tenant.
        let mut group = [&[][..]; BATCH];
        let links = self.links.read().unwrap();
        let mut n = 0;
        let mut route = None;
        for (buf, &size) in bufs.iter().zip(sizes) {
            let data = &buf[..size];
            let next = self.route(data);
            if n != 0 && (next != route || n == BATCH.min(self.queue)) {
                self.forward(&links, route, &group[..n]);
                n = 0;
            }
            route = next;
            group[n] = data;
            n += 1;
        }
        if n > 0 {
            self.forward(&links, route, &group[..n]);
        }
    }

    fn forward(
        &self,
        links: &[Option<Arc<Link>>],
        route: Option<(Ipv4Addr, Flow)>,
        group: &[&[u8]],
    ) {
        if let Some((addr, flow)) = route
            && let Some(link) = &links[addr.octets()[3] as usize]
            && link.peer.owns(addr)
        {
            link.enqueue(flow, group, &self.stats);
        } else {
            self.stats.invalid.fetch_add(group.len() as u64, Relaxed);
        }
    }

    pub async fn read(self: Arc<Self>, index: usize) -> Result<()> {
        let tun = &self.devices[index];
        let mut raw = vec![
            0;
            if self.offload {
                65535 + VIRTIO_NET_HDR_LEN
            } else {
                0
            }
        ];
        let mut sizes = vec![0; if self.offload { 128 } else { 1 }];
        let mut bufs = vec![vec![0; MAX_MTU as usize + 1]; sizes.len()];
        loop {
            let count = match tun.recv_multiple(&mut raw, &mut bufs, &mut sizes, 0).await {
                Ok(n) => n,
                // tun-rs rejects malformed or oversized GSO batches after
                // consuming them. Keep the interface and other flows alive.
                Err(e)
                    if self.offload
                        && e.raw_os_error().is_none()
                        && matches!(
                            e.kind(),
                            std::io::ErrorKind::InvalidInput | std::io::ErrorKind::Other
                        ) =>
                {
                    self.stats.invalid.fetch_add(1, Relaxed);
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            self.dispatch(&bufs[..count], &sizes[..count]);
        }
    }
}

pub struct Injector<'a> {
    net: &'a Network,
    tun: &'a AsyncDevice,
    gro: Option<(GROTable, Vec<Vec<u8>>)>,
}

impl<'a> Injector<'a> {
    pub fn new(net: &'a Network, lane: u8) -> Self {
        debug_assert!(lane < MAX_LANES);
        let tun = &net.devices[lane as usize % net.devices.len()];
        let gro = net.offload.then(|| {
            (
                GROTable::default(),
                // tun-rs only merges into existing capacity. Leave room for
                // every remaining segment plus the virtio header headroom.
                (0..BATCH)
                    .map(|i| {
                        Vec::with_capacity((BATCH - i) * MAX_MTU as usize + 2 * VIRTIO_NET_HDR_LEN)
                    })
                    .collect(),
            )
        });
        Self { net, tun, gro }
    }

    pub async fn inject(&mut self, data: &[u8], peer: Peer) -> Result<()> {
        let batch = packet::unpack(data, peer, self.net.server, self.net.mtu)?;
        if let Some((table, bufs)) = &mut self.gro {
            for (buf, packet) in bufs.iter_mut().zip(&batch.packets[..batch.count]) {
                buf.clear();
                buf.resize(VIRTIO_NET_HDR_LEN, 0);
                buf.extend_from_slice(packet);
            }
            self.tun
                .send_multiple(table, &mut bufs[..batch.count], VIRTIO_NET_HDR_LEN)
                .await?;
        } else {
            for &packet in &batch.packets[..batch.count] {
                ensure!(
                    self.tun.send(packet).await? == packet.len(),
                    "short TUN write"
                );
            }
        }
        self.net.stats.rx.fetch_add(data.len() as u64, Relaxed);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stalled_lane_is_bypassed_then_reused_without_reconnecting() {
        let link = Link::new(Peer { id: 2, warp: false });
        let stats = Counters::default();
        let mut leases: Vec<_> = (0..8).map(|i| link.register(i, &stats, 32)).collect();
        let send = |class| {
            let flow = Flow { hash: 0, class };
            assert_eq!(link.enqueue(flow, &[b"data"], &stats), 1);
        };
        send(Class::Control);
        assert!(leases[7].receiver.try_recv().is_ok());
        let generation = leases[7].generation;
        link.set_stalled(generation, true, &stats);
        link.set_stalled(generation, true, &stats);
        assert_eq!(stats.status().stalled, 1);
        send(Class::Control);
        assert!(leases[6].receiver.try_recv().is_ok());
        // The only responsive lane must carry even previously pinned flows.
        for i in [6, 5, 3, 2, 1, 0] {
            link.set_stalled(leases[i].generation, true, &stats);
        }
        assert_eq!(stats.status().stalled, 7);
        for class in [Class::Control, Class::Ack, Class::Tcp, Class::Udp] {
            send(class);
            assert!(leases[4].receiver.try_recv().is_ok());
        }
        link.set_stalled(leases[4].generation, true, &stats);
        send(Class::Control);
        assert!(leases[7].receiver.try_recv().is_ok());
        for lease in &leases {
            link.set_stalled(lease.generation, false, &stats);
        }
        send(Class::Control);
        assert!(leases[7].receiver.try_recv().is_ok());
        let status = stats.status();
        assert_eq!(status.connected, 8);
        assert_eq!(status.stalled, 0);
        assert_eq!(status.sessions, 8);
        assert_eq!(status.dropped, 0);
    }

    #[test]
    fn ack_and_short_tcp_follow_the_responsive_lanes_in_both_directions() {
        let link = Link::new(Peer { id: 2, warp: false });
        let stats = Counters::default();
        let mut leases: Vec<_> = (0..8).map(|i| link.register(i, &stats, 32)).collect();
        // Lose non-adjacent lanes, including the one originally carrying ACKs.
        for (toggle, expected, control) in [
            (None, 6, 7),
            (Some((6, true)), 5, 7),
            (Some((2, true)), 5, 7),
            (Some((6, false)), 6, 7),
            (Some((2, false)), 6, 7),
        ] {
            if let Some((i, stalled)) = toggle {
                link.set_stalled(leases[i].generation, stalled, &stats);
            }
            for (class, lane) in [
                (Class::Ack, expected),
                (Class::Tcp, expected),
                (Class::Control, control),
            ] {
                assert_eq!(link.enqueue(Flow { hash: 1, class }, &[b"x"], &stats), 1);
                assert!(leases[lane].receiver.try_recv().is_ok());
            }
        }
        // Only the TCP data flow needs an assignment.
        assert_eq!(link.flows.lock().unwrap().active.len(), 1);
        assert_eq!(stats.status().sessions, 8);
        assert_eq!(stats.status().stalled, 0);
    }

    #[test]
    fn late_heartbeat_and_disconnect_cannot_change_a_replacement() {
        let link = Link::new(Peer { id: 2, warp: false });
        let stats = Counters::default();
        let old = link.register(1, &stats, 8);
        link.set_stalled(old.generation, true, &stats);
        let current = link.register(1, &stats, 8);
        assert_eq!(stats.status().stalled, 0);
        link.set_stalled(old.generation, true, &stats);
        assert_eq!(stats.status().stalled, 0);
        link.set_stalled(current.generation, true, &stats);
        link.set_stalled(old.generation, false, &stats);
        drop(old);
        assert_eq!(stats.status().connected, 1);
        assert_eq!(stats.status().stalled, 1);
        drop(current);
        assert_eq!(stats.status().connected, 0);
        assert_eq!(stats.status().stalled, 0);
    }

    #[test]
    fn active_flows_are_balanced_pinned_bounded_and_expire() {
        let link = Link::new(Peer { id: 2, warp: false });
        let stats = Counters::default();
        let _leases: Vec<_> = (0..8).map(|i| link.register(i, &stats, 10)).collect();
        let slots = link.slots.read().unwrap();
        let mut assignments = Assignments::new();
        let now = Instant::now();
        let flow = |hash| Flow {
            hash,
            class: Class::Tcp,
        };
        for i in 0..20 {
            for _ in 0..3 {
                assert!(assignments.pick(flow(i), &slots, now, 10) >= 5);
            }
            let lane = assignments.pick(flow(i), &slots, now, 10);
            assert!(lane < 5);
            assert_eq!(assignments.pick(flow(i), &slots, now, 1), lane);
        }
        assert_eq!(&assignments.counts[..5], &[4; 5]);
        for i in 20..2048 {
            assert!((5..7).contains(&assignments.pick(flow(i), &slots, now, 1)));
        }
        for i in 2048..3000 {
            assert!(assignments.pick(flow(i), &slots, now, 1) < 5);
        }
        assert_eq!(assignments.active.len(), 2048);
        let later = now + Duration::from_secs(5);
        assert!(assignments.pick(flow(1), &slots, later, 1) >= 5);
        assert_eq!(assignments.counts.iter().sum::<usize>(), 0);
        assert_eq!(assignments.active.len(), 1);
    }

    #[test]
    fn tcp_changes_lane_between_busy_windows_and_keeps_sparse_exchanges_fast() {
        let link = Link::new(Peer { id: 2, warp: false });
        let stats = Counters::default();
        let _leases: Vec<_> = (0..8).map(|i| link.register(i, &stats, 32)).collect();
        let slots = link.slots.read().unwrap();
        let mut routes = Assignments::new();
        let tcp = |hash| Flow {
            hash,
            class: Class::Tcp,
        };
        let start = Instant::now();
        assert_eq!(routes.pick(tcp(0), &slots, start, 10), 5);
        assert_eq!(
            routes.pick(tcp(0), &slots, start + Duration::from_millis(1), 1),
            5
        );
        let second = start + Duration::from_millis(20);
        assert_eq!(routes.pick(tcp(0), &slots, second, 10), 5);
        assert_eq!(routes.pick(tcp(0), &slots, second, 10), 5);
        let third = second + Duration::from_millis(20);
        let bulk = routes.pick(tcp(0), &slots, third, 1);
        assert!(bulk < 5);
        assert_eq!(routes.pick(tcp(0), &slots, third, 10), bulk);
        assert_eq!(routes.pick(tcp(0), &slots, third, 9), bulk);
        for i in 0..50 {
            let now = start + Duration::from_millis(40 * i);
            assert_eq!(routes.pick(tcp(1), &slots, now, 6), 6);
        }
        let later = start + Duration::from_secs(2);
        assert_eq!(routes.pick(tcp(2), &slots, later, 10), 5);
        assert_eq!(
            routes.pick(tcp(2), &slots, later + Duration::from_millis(200), 2),
            5
        );
    }

    #[test]
    fn short_tcp_response_keeps_priority_until_the_burst_limit() {
        let link = Link::new(Peer { id: 2, warp: false });
        let stats = Counters::default();
        let _leases: Vec<_> = (0..8).map(|i| link.register(i, &stats, 64)).collect();
        let slots = link.slots.read().unwrap();
        let mut routes = Assignments::new();
        let flow = Flow {
            hash: 0,
            class: Class::Tcp,
        };
        let now = Instant::now();
        for n in [10, 10, 10, 2] {
            assert_eq!(routes.pick(flow, &slots, now, n), 5);
        }
        assert!(routes.pick(flow, &slots, now, 1) < 5);
    }

    #[test]
    fn sparse_datagrams_get_priority_but_a_burst_moves_once_until_idle() {
        let link = Link::new(Peer { id: 2, warp: false });
        let stats = Counters::default();
        let _leases: Vec<_> = (0..8).map(|i| link.register(i, &stats, 32)).collect();
        let slots = link.slots.read().unwrap();
        let mut routes = Assignments::new();
        let udp = Flow {
            hash: 0,
            class: Class::Udp,
        };
        let start = Instant::now();
        for i in 0..100 {
            let now = start + Duration::from_millis(i * 5);
            assert_eq!(routes.pick(udp, &slots, now, 1), 7);
        }
        let now = start + Duration::from_millis(500);
        assert_eq!(routes.pick(udp, &slots, now, 10), 7);
        assert_eq!(routes.pick(udp, &slots, now, 6), 7);
        let bulk = routes.pick(udp, &slots, now, 1);
        assert!(bulk < 5);
        assert_eq!(
            routes.pick(udp, &slots, now + Duration::from_secs(2), 1),
            bulk
        );
        assert_eq!(routes.pick(udp, &slots, now + Duration::from_secs(6), 1), 7);
        // A disappearing connection must never turn a stale index into a panic.
        assert!(routes.pick(udp, &slots[..3], now + Duration::from_secs(6), 1) < 3);
        assert_eq!(routes.counts.iter().sum::<usize>(), 1);
    }

    #[tokio::test]
    async fn bounded_queues_recovery_and_stale_disconnect() {
        let link = Link::new(Peer { id: 2, warp: false });
        let stats = Counters::default();
        let flow = |hash| Flow {
            hash,
            class: Class::Udp,
        };
        assert_eq!(link.enqueue(flow(1), &[b"offline"], &stats), 0);
        let a = link.register(0, &stats, 1);
        let mut b = link.register(1, &stats, 1);
        assert_eq!(link.enqueue(flow(0), &[b"busy"], &stats), 1);
        assert_eq!(link.enqueue(flow(0), &[b"full"], &stats), 0);
        assert_eq!(link.enqueue(flow(1), &[b"other"], &stats), 1);
        assert_eq!(b.next().await.unwrap(), "other");
        b.sent(5);
        let mut new = link.register(0, &stats, 1);
        drop(a);
        assert_eq!(stats.status().connected, 2);
        drop(b);
        assert_eq!(link.enqueue(flow(1), &[b"recovered"], &stats), 1);
        assert_eq!(new.next().await.unwrap(), "recovered");
        new.sent(9);
        drop(new);
        let status = stats.status();
        assert_eq!(status.connected, 0);
        assert_eq!(status.dropped_offline, 2);
        assert_eq!(status.dropped_queue, 1);
        assert_eq!(status.dropped, 3);
        assert_eq!(status.tx_bytes, 14);
    }

    #[tokio::test]
    async fn replacement_counts_unsent_packets_exactly_once() {
        let link = Link::new(Peer { id: 2, warp: false });
        let stats = Counters::default();
        let flow = Flow {
            hash: 0,
            class: Class::Tcp,
        };
        let mut writing = link.register(0, &stats, 32);
        for n in [3, 5, 6, 4] {
            assert_eq!(link.enqueue(flow, &vec![&b"x"[..]; n], &stats), n);
        }
        assert_eq!(writing.next().await.unwrap().len(), 8);
        let mut waiting = link.register(0, &stats, 32);
        drop(writing); // Interrupted write, prefetched group and queued group.
        assert_eq!(stats.status().dropped_offline, 18);
        assert_eq!(link.enqueue(flow, &[b"a", b"b"], &stats), 2);
        let _current = link.register(0, &stats, 32);
        assert!(waiting.next().await.is_none());
        drop(waiting);
        let status = stats.status();
        assert_eq!(status.dropped_offline, 20);
        assert_eq!(status.dropped, 20);
        assert_eq!(status.tx_bytes, 0);
        assert_eq!(status.connected, 1);
    }

    #[test]
    fn tcp_overflow_moves_the_flow_and_observes_cooldown() {
        let link = Link::new(Peer { id: 2, warp: false });
        let stats = Counters::default();
        let _leases: Vec<_> = (0..8).map(|i| link.register(i, &stats, 10)).collect();
        let slots = link.slots.read().unwrap();
        let mut routes = Assignments::new();
        let now = Instant::now();
        let later = now + Duration::from_millis(300);
        let tcp = Flow {
            hash: 0,
            class: Class::Tcp,
        };
        let udp = Flow {
            hash: 0,
            class: Class::Udp,
        };
        for _ in 0..3 {
            assert_eq!(routes.pick(tcp, &slots, now, 10), 5);
        }
        assert_eq!(routes.pick(udp, &slots, now, 10), 7);
        assert_eq!(routes.pick(tcp, &slots, now, 10), 0);
        assert_eq!(routes.pick(udp, &slots, now, 10), 1);
        let _a = slots[0].budget.try_acquire_many(9).unwrap();
        let _b = slots[1].budget.try_acquire_many(10).unwrap();
        assert_eq!(routes.pick(tcp, &slots, now, 2), 0);
        assert_eq!(routes.pick(tcp, &slots, later, 1), 0);
        assert_eq!(routes.pick(udp, &slots, later, 1), 1);
        let next = routes.pick(tcp, &slots, later, 2);
        assert!((2..5).contains(&next));
        let _c = slots[next].budget.try_acquire_many(10).unwrap();
        assert_eq!(routes.pick(tcp, &slots, later, 2), next);
        assert_eq!(routes.counts.iter().sum::<usize>(), 2);
    }

    #[test]
    fn slow_tcp_uses_only_an_idle_empty_bulk_lane_between_bursts() {
        let link = Link::new(Peer { id: 2, warp: false });
        let stats = Counters::default();
        // Non-contiguous lane numbers, four bulk slots, one ACK and one DNS.
        let _leases: Vec<_> = [0, 3, 5, 6, 9, 11]
            .map(|lane| link.register(lane, &stats, 64))
            .into();
        let slots = link.slots.read().unwrap();
        let mut routes = Assignments::new();
        let start = Instant::now();
        let tcp = |hash| Flow {
            hash,
            class: Class::Tcp,
        };
        for hash in 0..9 {
            for _ in 0..3 {
                assert_eq!(routes.pick(tcp(hash), &slots, start, 10), 4);
            }
            assert_eq!(routes.pick(tcp(hash), &slots, start, 10), hash as usize % 4);
        }
        let pick = |routes: &mut Assignments, hash, ms| {
            routes.pick(tcp(hash), &slots, start + Duration::from_millis(ms), 1)
        };
        let _backlog = slots[0].budget.try_acquire_many(32).unwrap();
        let _queued = slots[3].budget.try_acquire().unwrap();
        assert_eq!(pick(&mut routes, 0, 1990), 0); // too young
        assert_eq!(pick(&mut routes, 0, 2000), 0); // packet gap too short
        assert_eq!(pick(&mut routes, 1, 2000), 1);
        assert_eq!(pick(&mut routes, 2, 2000), 2);
        assert_eq!(pick(&mut routes, 0, 2400), 0); // no spare lane
        assert_eq!(pick(&mut routes, 1, 2460), 1);
        assert_eq!(pick(&mut routes, 0, 2500), 2); // lane 5 idle exactly 500 ms
        assert_eq!(pick(&mut routes, 4, 2500), 0); // cannot follow the first move
        assert_eq!((routes.counts[0], routes.counts[5]), (2, 3));
        assert_eq!(pick(&mut routes, 0, 2520), 2);
        assert_eq!(routes.counts.iter().sum::<usize>(), 9);
    }

    #[test]
    fn an_idle_lane_does_not_move_udp_or_an_uncontended_tcp_flow() {
        let link = Link::new(Peer { id: 2, warp: false });
        let stats = Counters::default();
        let _leases: Vec<_> = (0..3).map(|i| link.register(i, &stats, 64)).collect();
        let slots = link.slots.read().unwrap();
        for (class, flows, backlog) in [
            (Class::Udp, 4, 32),
            (Class::Tcp, 3, 32),
            (Class::Tcp, 4, 31),
        ] {
            let mut routes = Assignments::new();
            let now = Instant::now();
            let flow = |hash| Flow { hash, class };
            for hash in 0..flows {
                assert_eq!(routes.pick(flow(hash), &slots, now, 1), hash as usize % 3);
            }
            let _held = slots[0].budget.try_acquire_many(backlog).unwrap();
            let later = now + Duration::from_secs(2);
            assert_eq!(routes.pick(flow(0), &slots, later, 1), 0);
        }
    }

    #[tokio::test]
    async fn congestion_feedback_is_bounded_and_preserves_ecn_capable_packets() {
        use smoltcp::wire::Ipv4Packet;

        let link = Link::new(Peer { id: 2, warp: false });
        let stats = Counters::default();
        let mut lease = link.register(0, &stats, 10);
        let mut payload = [0; 1200];
        let mut ip = Ipv4Packet::new_unchecked(&mut payload[..]);
        ip.set_version(4);
        ip.set_header_len(20);
        ip.set_total_len(1200);
        ip.set_dscp(42);
        ip.set_next_header(smoltcp::wire::IpProtocol::Tcp);
        ip.fill_checksum();
        let plain = payload;
        for ecn in 0..=3 {
            let mut ip = Ipv4Packet::new_unchecked(&mut payload[..]);
            ip.set_ecn(ecn);
            ip.fill_checksum();
            {
                let slots = link.slots.read().unwrap();
                let slot = &slots[0];
                let t = Instant::now();
                *slot.signal_after.lock().unwrap() = t;
                assert_eq!(slot.enqueue(Class::Tcp, &[&plain[..]; 4], &stats), 4);
                // Exactly 40% occupied and then a UDP packet above threshold.
                assert_eq!(slot.enqueue(Class::Tcp, &[&plain], &stats), 1);
                assert_eq!(slot.enqueue(Class::Udp, &[&plain], &stats), 1);
                assert_eq!(*slot.signal_after.lock().unwrap(), t);
                let expected = if ecn == 0 { 1 } else { 2 };
                assert_eq!(
                    slot.enqueue(Class::Tcp, &[&plain, &payload], &stats),
                    expected
                );
                assert_eq!(slot.budget.available_permits(), 4 - expected);
                let next = *slot.signal_after.lock().unwrap();
                assert!(next >= t + Duration::from_millis(20));
                assert!(!slot.signal_due(next - Duration::from_millis(1)));
                assert!(slot.signal_due(next));
            }
            let batch = lease.next().await.unwrap();
            lease.sent(batch.len());
            assert_eq!(batch[..7 * 1200], plain.repeat(7));
            if ecn == 0 {
                assert_eq!(batch.len(), 7 * 1200);
            } else {
                let marked = packet::parse(&batch[7 * 1200..], 1500).unwrap();
                assert_eq!(marked.ecn(), 3);
                assert_eq!(marked.dscp(), 42);
                assert_eq!(marked.payload(), &payload[20..]);
            }
        }
        let status = stats.status();
        assert_eq!(status.dropped, 1);
        assert_eq!(status.dropped_early, 1);
        assert_eq!(status.ecn_marked, 3);
    }

    #[tokio::test]
    async fn batches_are_budgeted_per_datagram_and_preserve_order() {
        let link = Link::new(Peer { id: 3, warp: false });
        let stats = Counters::default();
        let mut lease = link.register(1, &stats, 12);
        let f = Flow {
            hash: 0,
            class: Class::Udp,
        };
        assert_eq!(link.enqueue(f, &[&b"a"[..]; 6], &stats), 6);
        assert_eq!(link.enqueue(f, &[&b"b"[..]; 8], &stats), 6);
        assert_eq!(link.enqueue(f, &[b"c"], &stats), 0);
        assert_eq!(lease.next().await.unwrap(), "aaaaaa");
        lease.sent(6);
        assert_eq!(link.enqueue(f, &[&b"c"[..]; 4], &stats), 4);
        assert_eq!(lease.next().await.unwrap(), "bbbbbbcccc");
        lease.sent(10);
        assert_eq!(stats.status().dropped_queue, 3);
        assert_eq!(link.enqueue(f, &[&b"d"[..]; 8], &stats), 8);
        assert_eq!(link.enqueue(f, &[&b"e"[..]; 4], &stats), 4);
        assert_eq!(lease.next().await.unwrap(), "dddddddd");
        lease.sent(8);
        assert_eq!(link.enqueue(f, &[&b"f"[..]; 3], &stats), 3);
        drop(lease);
        assert_eq!(stats.status().dropped_offline, 7);
        assert_eq!(stats.status().dropped, 10);
    }
}
