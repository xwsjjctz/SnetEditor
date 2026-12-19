use ring::digest::{digest, SHA256};
use std::{collections::HashMap, time::Duration};

/// Short-window content deduplication for identical frames delivered through
/// redundant SNet A/B multicast paths. The sender is intentionally excluded.
pub struct DatagramDeduplicator {
    window_millis: u64,
    seen: HashMap<[u8; 32], u64>,
}

impl DatagramDeduplicator {
    pub fn new(window: Duration) -> Self {
        Self {
            window_millis: u64::try_from(window.as_millis()).unwrap_or(u64::MAX),
            seen: HashMap::new(),
        }
    }

    pub fn accept(&mut self, datagram: &[u8], now_millis: u64) -> bool {
        self.seen
            .retain(|_, seen_at| now_millis.saturating_sub(*seen_at) <= self.window_millis);
        let hash: [u8; 32] = digest(&SHA256, datagram)
            .as_ref()
            .try_into()
            .expect("SHA-256 is 32 bytes");
        match self.seen.get(&hash) {
            Some(seen_at) if now_millis.saturating_sub(*seen_at) <= self.window_millis => false,
            _ => {
                self.seen.insert(hash, now_millis);
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deduplicates_identical_ab_frames_only_inside_short_window() {
        let mut dedup = DatagramDeduplicator::new(Duration::from_millis(250));
        assert!(dedup.accept(b"same frame", 1_000));
        assert!(!dedup.accept(b"same frame", 1_100));
        assert!(dedup.accept(b"different frame", 1_100));
        assert!(dedup.accept(b"same frame", 1_251));
    }
}
