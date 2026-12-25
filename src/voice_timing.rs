//! Bounded, session-local voice timing. Only numeric durations are retained;
//! no audio, transcript, voiceprint, identifiers, or window pixels.
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const LIMIT: usize = 96;

#[derive(Default)]
pub struct LatencyWindow {
    values_ms: VecDeque<u64>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct LatencySummary {
    pub samples: usize,
    pub p50_ms: Option<u64>,
    pub p95_ms: Option<u64>,
}

impl LatencyWindow {
    pub fn retained_samples(&self) -> usize {
        self.values_ms.len()
    }

    pub fn record_between(&mut self, start: Instant, end: Instant) -> bool {
        let Some(elapsed) = end.checked_duration_since(start) else {
            return false;
        };
        self.record(elapsed);
        true
    }

    pub fn record(&mut self, elapsed: Duration) {
        if self.values_ms.len() == LIMIT {
            self.values_ms.pop_front();
        }
        self.values_ms
            .push_back(elapsed.as_millis().min(u64::MAX as u128) as u64);
    }

    pub fn summary(&self) -> LatencySummary {
        let mut sorted = self.values_ms.iter().copied().collect::<Vec<_>>();
        sorted.sort_unstable();
        let percentile =
            |p: usize| (!sorted.is_empty()).then(|| sorted[(sorted.len() * p).div_ceil(100) - 1]);
        LatencySummary {
            samples: sorted.len(),
            p50_ms: percentile(50),
            p95_ms: percentile(95),
        }
    }
}

#[derive(Default)]
pub struct VoiceTiming {
    /// Final ASR completion observed by the app, including end-of-speech wait.
    pub transcript: LatencyWindow,
    /// Actual playback-device onset, measured by the existing audio callback.
    pub first_audio: LatencyWindow,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monotonic_samples_and_nearest_rank_are_explicit() {
        let mut data = LatencyWindow::default();
        let t = Instant::now();
        assert_eq!(data.summary(), LatencySummary::default());
        assert!(!data.record_between(t + Duration::from_millis(1), t));
        for ms in [95, 10, 50, 50] {
            assert!(data.record_between(t, t + Duration::from_millis(ms)));
        }
        assert_eq!(
            data.summary(),
            LatencySummary {
                samples: 4,
                p50_ms: Some(50),
                p95_ms: Some(95)
            }
        );
    }

    #[test]
    fn stages_are_independent_and_window_evicts_oldest() {
        let mut data = VoiceTiming::default();
        data.transcript.record(Duration::from_secs(100));
        for ms in 1..=LIMIT {
            data.transcript.record(Duration::from_millis(ms as u64));
        }
        data.first_audio.record(Duration::from_millis(700));
        assert_eq!(
            data.transcript.summary(),
            LatencySummary {
                samples: LIMIT,
                p50_ms: Some(48),
                p95_ms: Some(92)
            }
        );
        assert_eq!(
            data.first_audio.summary(),
            LatencySummary {
                samples: 1,
                p50_ms: Some(700),
                p95_ms: Some(700)
            }
        );
    }
}
