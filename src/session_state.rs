//! Read-only capture provenance. No image, OCR content, credential, or input
//! capability is retained here. Each capture session owns its own ledger.
use std::{
    collections::VecDeque,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

const LIMIT: usize = 96;
static NEXT_CAPTURE: AtomicU64 = AtomicU64::new(1);

/// Process-local capture identity; never persisted or sent to a model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureId(u64);

impl CaptureId {
    fn new() -> Self {
        let mut id = NEXT_CAPTURE.load(Ordering::Relaxed);
        loop {
            let next = id.checked_add(1).expect("capture identity exhausted");
            match NEXT_CAPTURE.compare_exchange_weak(id, next, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => return Self(id),
                Err(current) => id = current,
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CaptureStats {
    pub published: u64,
    pub rejected: u64,
    pub geometry_changes: u64,
    pub invalidations: u64,
    pub recognition_samples: usize,
    pub recognition_p50_ms: Option<u64>,
    pub recognition_p95_ms: Option<u64>,
}

/// Identity of a frame actually published by the capture worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameStamp {
    pub capture_id: CaptureId,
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
pub struct FrameLedger {
    capture_id: CaptureId,
    stats: CaptureStats,
    latest: Option<FrameStamp>,
    recent: VecDeque<FrameStamp>,
    high_water: Option<(u64, Instant)>,
    last_recognition: Option<u64>,
    recognition_delays: VecDeque<u64>,
}

impl Default for FrameLedger {
    fn default() -> Self {
        Self {
            capture_id: CaptureId::new(),
            stats: CaptureStats::default(),
            latest: None,
            recent: VecDeque::new(),
            high_water: None,
            last_recognition: None,
            recognition_delays: VecDeque::new(),
        }
    }
}

impl FrameLedger {
    pub fn capture_id(&self) -> CaptureId {
        self.capture_id
    }

    /// Read-only actual buffer occupancy for offline continuity diagnostics.
    pub fn retained_frames(&self) -> usize {
        self.recent.len()
    }

    pub fn retained_recognition_samples(&self) -> usize {
        self.recognition_delays.len()
    }

    pub fn stats(&self) -> CaptureStats {
        let mut delays = self.recognition_delays.iter().copied().collect::<Vec<_>>();
        delays.sort_unstable();
        let percentile = |percent: usize| {
            if delays.is_empty() {
                None
            } else {
                Some(delays[(delays.len() * percent).div_ceil(100) - 1])
            }
        };
        CaptureStats {
            recognition_samples: delays.len(),
            recognition_p50_ms: percentile(50),
            recognition_p95_ms: percentile(95),
            ..self.stats
        }
    }

    /// Record one actually returned, still-current analysis per published
    /// frame; the measured interval includes capture, preparation and OCR
    /// (and optional local recognition), not model or UI response latency.
    pub fn record_recognition(
        &mut self,
        stamp: FrameStamp,
        finished_at: Instant,
        max_age: Duration,
    ) -> bool {
        if self.status(stamp, finished_at, max_age) != EvidenceAge::Fresh
            || self.last_recognition.is_some_and(|seq| stamp.seq <= seq)
        {
            return false;
        }
        self.last_recognition = Some(stamp.seq);
        if self.recognition_delays.len() == LIMIT {
            self.recognition_delays.pop_front();
        }
        self.recognition_delays.push_back(
            finished_at
                .duration_since(stamp.observed_at)
                .as_millis()
                .min(u64::MAX as u128) as u64,
        );
        true
    }

    pub fn stamp(&self, seq: u64, observed_at: Instant, size: (u32, u32)) -> FrameStamp {
        FrameStamp {
            capture_id: self.capture_id,
            seq,
            observed_at,
            size,
        }
    }

    pub fn record(&mut self, stamp: FrameStamp) -> bool {
        if stamp.capture_id != self.capture_id
            || stamp.seq == 0
            || stamp.size.0 == 0
            || stamp.size.1 == 0
            || self
                .high_water
                .is_some_and(|(seq, at)| stamp.seq <= seq || stamp.observed_at <= at)
        {
            self.stats.rejected = self.stats.rejected.saturating_add(1);
            return false;
        }
        if self.latest.is_some_and(|old| old.size != stamp.size) {
            self.recent.clear();
            self.stats.geometry_changes = self.stats.geometry_changes.saturating_add(1);
        }
        self.stats.published = self.stats.published.saturating_add(1);
        self.high_water = Some((stamp.seq, stamp.observed_at));
        self.latest = Some(stamp);
        if self.recent.len() == LIMIT {
            self.recent.pop_front();
        }
        self.recent.push_back(stamp);
        true
    }

    pub fn invalidate(&mut self) {
        if self.latest.take().is_some() {
            self.stats.invalidations = self.stats.invalidations.saturating_add(1);
        }
        self.recent.clear();
    }

    pub fn status(&self, stamp: FrameStamp, now: Instant, max_age: Duration) -> EvidenceAge {
        if !self.contains(stamp) {
            return EvidenceAge::Unknown;
        }
        match now.checked_duration_since(stamp.observed_at) {
            Some(age) if age < max_age => EvidenceAge::Fresh,
            Some(_) => EvidenceAge::Expired,
            None => EvidenceAge::Unknown,
        }
    }

    /// Retained frozen previews must belong to the current capture and
    /// geometry epoch. Automatic pictures also have a separate time limit.
    pub fn contains(&self, stamp: FrameStamp) -> bool {
        self.recent.contains(&stamp)
    }

    pub fn latest(&self) -> Option<FrameStamp> {
        self.latest
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stamp(store: &FrameLedger, start: Instant, seq: u64, size: (u32, u32)) -> FrameStamp {
        store.stamp(seq, start + Duration::from_millis(seq), size)
    }

    #[test]
    fn freshness_is_exact_and_boundaries_are_explicit() {
        let start = Instant::now();
        let mut store = FrameLedger::default();
        let a = stamp(&store, start, 1, (800, 600));
        let b = stamp(&store, start, 2, (800, 600));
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
        let mut store = FrameLedger::default();
        let a = stamp(&store, start, 1, (800, 600));
        let b = stamp(&store, start, 2, (1024, 768));
        let c = stamp(&store, start, 3, (800, 600));
        let max_age = Duration::from_secs(1);
        assert!(store.record(a));
        assert!(store.record(b));
        assert!(store.record(c));
        for old in [a, b] {
            assert!(!store.contains(old));
            assert_eq!(
                store.status(old, c.observed_at, max_age),
                EvidenceAge::Unknown
            );
        }
        assert!(store.contains(c));
        store.invalidate();
        assert!(!store.contains(c));
        assert_eq!(store.latest(), None);
        assert_eq!(
            store.status(c, c.observed_at, max_age),
            EvidenceAge::Unknown
        );
        assert!(!store.record(c));
        store.invalidate();
        assert_eq!(
            store.stats(),
            CaptureStats {
                published: 3,
                rejected: 1,
                geometry_changes: 2,
                invalidations: 1,
                ..CaptureStats::default()
            }
        );
        let d = stamp(&store, start, 4, (800, 600));
        assert!(store.record(d));
        assert_eq!(store.status(d, d.observed_at, max_age), EvidenceAge::Fresh);
        let mut other = FrameLedger::default();
        assert!(other.record(other.stamp(d.seq, d.observed_at, d.size)));
        assert!(!other.record(d));
        assert!(!other.contains(d)); // Identical sequence, time and size are not identity.
        assert_eq!(
            other.status(d, d.observed_at, max_age),
            EvidenceAge::Unknown
        );
    }

    #[test]
    fn rejects_bad_geometry_duplicate_and_non_monotonic_frames() {
        let start = Instant::now();
        let mut store = FrameLedger::default();
        let a = stamp(&store, start, 1, (800, 600));
        assert!(!store.record(stamp(&store, start, 0, (800, 600))));
        assert!(!store.record(stamp(&store, start, 1, (0, 600))));
        assert!(!store.record(stamp(&store, start, 1, (800, 0))));
        assert!(store.record(a));
        assert!(!store.record(a));
        assert!(!store.record(FrameStamp { seq: 2, ..a }));
        assert!(!store.record(FrameStamp {
            observed_at: start + Duration::from_secs(1),
            ..a
        }));
        assert_eq!(store.latest(), Some(a));
        assert_eq!(store.stats().rejected, 6);
    }

    #[test]
    fn latency_samples_only_count_current_distinct_results() {
        let base = Instant::now();
        let max_age = Duration::from_secs(1);
        let mut store = FrameLedger::default();
        assert_eq!(store.stats().recognition_p95_ms, None);
        for (index, ms) in [5, 10, 20].into_iter().enumerate() {
            let stamp = store.stamp(
                index as u64 + 1,
                base + Duration::from_millis(index as u64 * 100),
                (800, 600),
            );
            assert!(store.record(stamp));
            assert!(store.record_recognition(
                stamp,
                stamp.observed_at + Duration::from_millis(ms),
                max_age
            ));
            assert!(!store.record_recognition(
                stamp,
                stamp.observed_at + Duration::from_millis(ms),
                max_age
            ));
        }
        let stale = store.latest().unwrap();
        let resized = store.stamp(4, base + Duration::from_millis(300), (1024, 768));
        assert!(store.record(resized));
        assert!(!store.record_recognition(stale, base + Duration::from_millis(500), max_age));
        assert!(!store.record_recognition(resized, resized.observed_at + max_age, max_age));
        assert_eq!(store.stats().recognition_samples, 3);
        assert_eq!(store.stats().recognition_p50_ms, Some(10));
        assert_eq!(store.stats().recognition_p95_ms, Some(20));
    }

    #[test]
    fn metadata_retention_is_bounded_without_recounting_old_frames() {
        let start = Instant::now();
        let mut store = FrameLedger::default();
        for seq in 1..=LIMIT as u64 + 1 {
            assert!(store.record(stamp(&store, start, seq, (800, 600))));
        }
        assert_eq!(store.recent.len(), LIMIT);
        assert!(!store.contains(stamp(&store, start, 1, (800, 600))));
        assert!(store.contains(stamp(&store, start, 2, (800, 600))));
        let now = store.latest().unwrap().observed_at;
        assert_eq!(
            store.status(
                stamp(&store, start, 1, (800, 600)),
                now,
                Duration::from_secs(2)
            ),
            EvidenceAge::Unknown
        );
        assert_eq!(
            store.status(
                stamp(&store, start, 2, (800, 600)),
                now,
                Duration::from_secs(2)
            ),
            EvidenceAge::Fresh
        );
    }
}
