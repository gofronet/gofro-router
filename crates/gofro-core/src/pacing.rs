//! Share a link budget across the parallel TLS connections. A small burst
//! allowance amortizes timer wakeups without accumulating credit while idle.
use std::{sync::Mutex, time::Duration};
use tokio::time::{Instant, sleep_until};

const BURST: Duration = Duration::from_millis(3);

pub struct Pacer {
    mbps: u32,
    next: Mutex<Instant>,
}

impl Pacer {
    pub fn new(mbps: u32) -> Self {
        Self {
            mbps,
            next: Mutex::new(Instant::now()),
        }
    }

    fn reserve(&self, bytes: usize, now: Instant) -> Instant {
        let cost = Duration::from_nanos((bytes as u64 * 8_000).div_ceil(self.mbps as u64));
        let mut next = self.next.lock().unwrap();
        let start = (*next).max(now.checked_sub(BURST).unwrap_or(now));
        *next = start + cost;
        start
    }

    pub async fn pace(&self, bytes: usize) {
        if self.mbps == 0 || bytes == 0 {
            return;
        }
        let now = Instant::now();
        let deadline = self.reserve(bytes, now);
        if deadline > now {
            sleep_until(deadline).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_budget_and_bounded_idle_credit() {
        let pacer = Pacer::new(120);
        let now = *pacer.next.lock().unwrap();
        assert_eq!(pacer.reserve(15_000, now), now);
        assert_eq!(pacer.reserve(15_000, now) - now, Duration::from_millis(1));
        let later = now + Duration::from_secs(60);
        assert_eq!(pacer.reserve(15_000, later), later - BURST);
    }
}
