//! Read-only capture provenance. No image, OCR content, credential, or input
//! capability is retained here. Each capture session owns its own ledger.
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const LIMIT: usize = 96;

/// Identity of a frame actually published by the capture worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameStamp {
    pub seq: u64,
    pub observed_at: Instant,
    pub size: (u32, u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EvidenceAge {
    Fresh,
    Unknown,
    Expired,
}

/// Bounded metadata for one capture session. Geometry changes invalidate all
/// older samples, including an A -> B -> A resize. A visibility break clears
/// the active scene without resetting the high-water mark.
#[derive(Default)]
pub struct FrameLedger {
    latest: Option<FrameStamp>,
    recent: VecDeque<FrameStamp>,
    high_water: Option<(u64, Instant)>,
}

impl FrameLedger {
    pub fn record(&mut self, stamp: FrameStamp) -> bool {
        if stamp.seq == 0
            || stamp.size.0 == 0
            || stamp.size.1 == 0
            || self
                .high_water
                .is_some_and(|(seq, at)| stamp.seq <= seq || stamp.observed_at <= at)
        {
            return false;
        }
        if self.latest.is_some_and(|old| old.size != stamp.size) {
            self.recent.clear();
        }
        self.high_water = Some((stamp.seq, stamp.observed_at));
        self.latest = Some(stamp);
        if self.recent.len() == LIMIT {
            self.recent.pop_front();
        }
        self.recent.push_back(stamp);
        true
    }

    pub fn invalidate(&mut self) {
        self.latest = None;
        self.recent.clear();
    }

    pub fn status(&self, stamp: FrameStamp, now: Instant, max_age: Duration) -> EvidenceAge {
        if !self.recent.contains(&stamp) {
            return EvidenceAge::Unknown;
        }
        match now.checked_duration_since(stamp.observed_at) {
            Some(age) if age < max_age => EvidenceAge::Fresh,
            Some(_) => EvidenceAge::Expired,
            None => EvidenceAge::Unknown,
        }
    }

    pub fn latest(&self) -> Option<FrameStamp> {
        self.latest
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stamp(start: Instant, seq: u64, size: (u32, u32)) -> FrameStamp {
        FrameStamp {
            seq,
            observed_at: start + Duration::from_millis(seq),
            size,
        }
    }

    #[test]
    fn freshness_is_exact_and_boundaries_are_explicit() {
        let start = Instant::now();
        let a = stamp(start, 1, (800, 600));
        let b = stamp(start, 2, (800, 600));
        let mut store = FrameLedger::default();
        let age = Duration::from_millis(100);
        assert_eq!(store.status(a, start, age), EvidenceAge::Unknown);
        assert!(store.record(a));
        assert!(store.record(b));
        assert_eq!(store.latest(), Some(b));
        assert_eq!(store.status(a, start, age), EvidenceAge::Unknown);
        assert_eq!(
            store.status(a, a.observed_at + age - Duration::from_millis(1), age),
            EvidenceAge::Fresh
        );
        assert_eq!(
            store.status(a, a.observed_at + age, age),
            EvidenceAge::Expired
        );
        let forged = FrameStamp {
            size: (801, 600),
            ..a
        };
        assert_eq!(
            store.status(forged, b.observed_at, age),
            EvidenceAge::Unknown
        );
    }

    #[test]
    fn resize_and_visibility_break_revoke_older_samples() {
        let start = Instant::now();
        let a = stamp(start, 1, (800, 600));
        let b = stamp(start, 2, (1024, 768));
        let c = stamp(start, 3, (800, 600));
        let mut store = FrameLedger::default();
        let max_age = Duration::from_secs(1);
        assert!(store.record(a));
        assert!(store.record(b));
        assert!(store.record(c));
        for old in [a, b] {
            assert_eq!(
                store.status(old, c.observed_at, max_age),
                EvidenceAge::Unknown
            );
        }
        store.invalidate();
        assert_eq!(store.latest(), None);
        assert_eq!(
            store.status(c, c.observed_at, max_age),
            EvidenceAge::Unknown
        );
        assert!(!store.record(c));
        let d = stamp(start, 4, (800, 600));
        assert!(store.record(d));
        assert_eq!(store.status(d, d.observed_at, max_age), EvidenceAge::Fresh);
        let other = FrameLedger::default();
        assert_eq!(
            other.status(d, d.observed_at, max_age),
            EvidenceAge::Unknown
        );
    }

    #[test]
    fn rejects_bad_geometry_duplicate_and_non_monotonic_frames() {
        let start = Instant::now();
        let a = stamp(start, 1, (800, 600));
        let mut store = FrameLedger::default();
        assert!(!store.record(stamp(start, 0, (800, 600))));
        assert!(!store.record(stamp(start, 1, (0, 600))));
        assert!(!store.record(stamp(start, 1, (800, 0))));
        assert!(store.record(a));
        assert!(!store.record(a));
        assert!(!store.record(FrameStamp { seq: 2, ..a }));
        assert!(!store.record(FrameStamp {
            observed_at: start + Duration::from_secs(1),
            ..a
        }));
        assert_eq!(store.latest(), Some(a));
    }

    #[test]
    fn metadata_retention_is_bounded_without_recounting_old_frames() {
        let start = Instant::now();
        let mut store = FrameLedger::default();
        for seq in 1..=LIMIT as u64 + 1 {
            assert!(store.record(stamp(start, seq, (800, 600))));
        }
        assert_eq!(store.recent.len(), LIMIT);
        let now = store.latest().unwrap().observed_at;
        assert_eq!(
            store.status(stamp(start, 1, (800, 600)), now, Duration::from_secs(2)),
            EvidenceAge::Unknown
        );
        assert_eq!(
            store.status(stamp(start, 2, (800, 600)), now, Duration::from_secs(2)),
            EvidenceAge::Fresh
        );
    }
}
