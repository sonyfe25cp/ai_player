//! Deterministic two-hour virtual replay of read-only companion metadata.
//! No live capture, microphone, video pixels, model, OS inputs or network.
use crate::{
    adapter::{AdapterError, ReadOnlyAdapter},
    arena::Probe,
    companion_state::{CompanionState, Moment, PlayerReading},
    model::{self, Observation},
    session_state::{EvidenceAge, FrameLedger, FrameStamp},
    timeline::{Change, Timeline},
    voice_timing::LatencyWindow,
};
use serde::Serialize;
use std::time::{Duration, Instant};

const TICKS: u64 = 7_200;

#[derive(Default, Debug, Serialize)]
pub struct Occupancy {
    pub frames: usize,
    pub recognition_timings: usize,
    pub timeline_events: usize,
    pub narration_entries: usize,
    pub voice_timings: usize,
}

#[derive(Default, Debug, Serialize)]
pub struct Metrics {
    pub virtual_seconds: u64,
    pub scheduled_frames: u64,
    pub omitted_frames: u64,
    pub accepted_frames: u64,
    pub accepted_recognitions: u64,
    pub accepted_timeline_samples: u64,
    pub confirmed_map_transition_samples: u64,
    pub unknown_field_samples: u64,
    pub peak: Occupancy,
    /// Injected fixture intervals from the final retained timing window;
    /// never presented as actual device or end-to-end latency.
    pub injected_recognition_p50_ms: Option<u64>,
    pub injected_recognition_p95_ms: Option<u64>,
    pub injected_voice_p50_ms: Option<u64>,
    pub injected_voice_p95_ms: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub schema: &'static str,
    pub scenario: &'static str,
    pub synthetic: bool,
    pub clock: &'static str,
    pub passed: usize,
    pub total: usize,
    pub metrics: Metrics,
    pub probes: Vec<Probe>,
}

fn check(name: &'static str, passed: bool) -> Probe {
    Probe {
        name,
        expected: "true",
        observed: if passed { "true" } else { "false" },
        passed,
    }
}

pub fn long_session() -> Result<Report, AdapterError> {
    let start = Instant::now();
    let at = |second| start + Duration::from_secs(second);
    let max_age = Duration::from_secs(6);
    let adapter = ReadOnlyAdapter::for_game(model::GAME);
    let info = adapter.pack_info().ok_or(AdapterError::UnknownGame)?;
    let mut ledger = FrameLedger::default();
    let mut companion = CompanionState::default();
    let mut timeline = Timeline::default();
    let mut voice = LatencyWindow::default();
    let mut epoch = 0;
    let mut metrics = Metrics {
        virtual_seconds: TICKS,
        scheduled_frames: TICKS,
        ..Default::default()
    };

    let mut last: Option<FrameStamp> = None;
    let mut first = None;
    let mut pre_resize = None;
    let mut resize_b = None;
    let mut evicted = false;
    let mut gap_invalidated = false;
    let mut gap_hidden = false;
    let mut resumed_without_history = false;
    let mut missing_fields_expired = false;
    let mut missing_return_baseline = false;
    let mut duplicate_rejected = false;
    let mut resized_b = false;
    let mut resized_a = false;
    let mut role_hidden = false;
    let mut role_changed = false;
    let mut role_recovered = false;
    let mut capture_replaced = false;
    let mut capture_rebuilt = false;
    let mut wrong_revision_rejected = false;
    let mut latest_events_valid = true;

    for tick in 1..=TICKS {
        let timestamp = at(tick);
        if (1800..1806).contains(&tick) {
            metrics.omitted_frames += 1;
            if tick == 1800 {
                ledger.invalidate();
                companion.reset_capture();
                gap_invalidated = last.is_some_and(|stamp| {
                    ledger.status(stamp, timestamp, max_age) == EvidenceAge::Unknown
                });
            }
            if tick == 1805 {
                // The view expires on read even before the caller clears it.
                gap_hidden = timeline.view(timestamp, 32).game.is_none();
                timeline.reset();
            }
            continue;
        }
        if tick == 6000 {
            let old = last.expect("fixture has earlier capture");
            ledger = FrameLedger::default();
            capture_replaced = !ledger.record(old)
                && ledger.status(old, timestamp, max_age) == EvidenceAge::Unknown;
            companion.reset_capture();
            timeline.reset();
            epoch += 1;
        }
        if tick == 3600 {
            pre_resize = last;
        }
        let size = if tick == 3600 {
            (1024, 768)
        } else {
            (800, 600)
        };
        let seq = if tick >= 6000 { tick - 5999 } else { tick };
        let stamp = ledger.stamp(seq, timestamp, size);
        if !ledger.record(stamp) {
            // Keep denominator intact rather than fabricating acceptance.
            latest_events_valid = false;
            continue;
        }
        metrics.accepted_frames += 1;
        first.get_or_insert(stamp);
        if tick == 100 {
            evicted = first.is_some_and(|old| !ledger.contains(old));
        }
        let missing = (2400..=2411).contains(&tick);
        let zone = if missing {
            ""
        } else if (tick / 3) % 2 == 0 {
            "艾尔文森林"
        } else {
            "西部荒野"
        };
        let observation = Observation {
            game: model::GAME.into(),
            minimap: zone.into(),
            tracker: String::new(),
            target: String::new(),
        };
        let mut recognition =
            adapter.recognize_ocr(&observation, Some(&info.version), Some(&info.revision))?;
        let player = (!missing).then(|| PlayerReading {
            name: if tick < 5400 {
                "fixture-role-a"
            } else {
                "fixture-role-b"
            }
            .into(),
            level: if tick < 5400 { 12 } else { 20 },
        });
        let finished = timestamp + Duration::from_millis(20 + tick % 100);
        if tick == 6600 {
            // Simulate a recognition result from an unrelated pack arriving
            // under a valid capture stamp; it must not seed scene history.
            recognition.revision = "fixture-invalid-revision".into();
            companion.observe(timestamp, &observation, &recognition, player.as_ref());
            wrong_revision_rejected = !timeline.observe(
                finished,
                stamp,
                epoch,
                &companion,
                &observation,
                &recognition,
                player.as_ref(),
            ) && timeline.retained_events() == 0
                && timeline
                    .view_for(finished, stamp, model::GAME, 32)
                    .game
                    .is_none();
        } else {
            if ledger.record_recognition(stamp, finished, max_age) {
                metrics.accepted_recognitions += 1;
            }
            let moment = companion.observe(timestamp, &observation, &recognition, player.as_ref());
            // Match the host: a confirmed role change starts a fresh identity
            // scope and never adds that changing sample to the timeline.
            if moment == Some(Moment::CharacterChanged) {
                epoch += 1;
                timeline.reset();
                role_changed = true;
            } else if timeline.observe(
                finished,
                stamp,
                epoch,
                &companion,
                &observation,
                &recognition,
                player.as_ref(),
            ) {
                metrics.accepted_timeline_samples += 1;
            }
            // Fixed synthetic delivered text and numeric timing exercise the
            // existing production rings; no text/audio is retained by report.
            companion.remember(timestamp, &format!("合成提示 {tick}"));
            voice.record(Duration::from_millis(150 + tick % 200));
        }
        let view = timeline.view_for(finished, stamp, model::GAME, 32);
        if view.last_zone.is_none() || view.last_level.is_none() {
            metrics.unknown_field_samples += 1;
        }
        if view
            .events
            .iter()
            .any(|e| e.after == stamp && matches!(e.change, Change::Map { .. }))
        {
            metrics.confirmed_map_transition_samples += 1;
        }
        latest_events_valid &= view.events.iter().all(|event| {
            event.before.capture_id == stamp.capture_id
                && event.after.capture_id == stamp.capture_id
                && event.before.observed_at < event.after.observed_at
                && finished
                    .checked_duration_since(event.after.observed_at)
                    .is_some_and(|age| age <= Duration::from_secs(120))
        });
        if tick == 1000 {
            duplicate_rejected = !ledger.record(stamp)
                && !ledger.record_recognition(stamp, finished, max_age)
                && !timeline.observe(
                    finished,
                    stamp,
                    epoch,
                    &companion,
                    &observation,
                    &recognition,
                    player.as_ref(),
                );
        }
        if tick == 1806 {
            resumed_without_history = view.last_zone.is_none()
                && view.last_level.is_none()
                && timeline.retained_events() == 0;
        }
        if tick == 2411 {
            missing_fields_expired = view.last_zone.is_none() && view.last_level.is_none();
        }
        if tick == 2414 {
            missing_return_baseline = view.last_zone.is_some()
                && view.last_level.is_some()
                && !view.events.iter().any(|e| e.after.observed_at >= at(2412));
        }
        if tick == 3600 {
            resize_b = Some(stamp);
            resized_b = pre_resize
                .is_some_and(|old| ledger.status(old, finished, max_age) == EvidenceAge::Unknown)
                && timeline.retained_events() == 0;
        }
        if tick == 3601 {
            resized_a = [pre_resize, resize_b].into_iter().flatten().all(|old| {
                !ledger.contains(old)
                    && timeline
                        .view_for(finished, old, model::GAME, 32)
                        .game
                        .is_none()
            }) && timeline.retained_events() == 0;
        }
        if tick == 5400 {
            role_hidden = view.game.is_none();
        }
        if tick == 5406 {
            role_recovered = view.identified
                && view.last_level.as_ref().is_some_and(|r| r.value == 20)
                && view.events.iter().all(|e| e.before.observed_at >= at(5402));
        }
        if tick == 6002 {
            capture_rebuilt = view.identified
                && view.last_zone.is_some()
                && view.last_level.is_some()
                && view.events.iter().all(|e| e.before.observed_at >= at(6000));
        }
        metrics.peak.frames = metrics.peak.frames.max(ledger.retained_frames());
        metrics.peak.recognition_timings = metrics
            .peak
            .recognition_timings
            .max(ledger.retained_recognition_samples());
        metrics.peak.timeline_events = metrics.peak.timeline_events.max(timeline.retained_events());
        metrics.peak.narration_entries = metrics
            .peak
            .narration_entries
            .max(companion.retained_narration());
        metrics.peak.voice_timings = metrics.peak.voice_timings.max(voice.retained_samples());
        last = Some(stamp);
    }

    let stats = ledger.stats();
    let voice_stats = voice.summary();
    metrics.injected_recognition_p50_ms = stats.recognition_p50_ms;
    metrics.injected_recognition_p95_ms = stats.recognition_p95_ms;
    metrics.injected_voice_p50_ms = voice_stats.p50_ms;
    metrics.injected_voice_p95_ms = voice_stats.p95_ms;
    let final_view = timeline.view_for(
        at(TICKS),
        last.expect("fixture final stamp"),
        model::GAME,
        32,
    );
    let model_projection = final_view.model_evidence(at(TICKS)).to_string();
    let probes = vec![
        check(
            "7200 virtual ticks with explicit gap and one invalid revision",
            metrics.scheduled_frames == TICKS
                && metrics.omitted_frames == 6
                && metrics.accepted_frames == TICKS - 6
                && metrics.accepted_recognitions == TICKS - 7,
        ),
        check(
            "only confirmed role reset and bad revision omit timeline votes",
            metrics.accepted_timeline_samples == TICKS - 8,
        ),
        check(
            "actual metadata and numeric buffers saturate but stay bounded",
            metrics.peak.frames == 96
                && metrics.peak.recognition_timings == 96
                && metrics.peak.timeline_events == 32
                && metrics.peak.narration_entries == 32
                && metrics.peak.voice_timings == 96,
        ),
        check("old frame evicted at retention boundary", evicted),
        check(
            "capture and recognition duplicate rejected",
            duplicate_rejected,
        ),
        check(
            "visibility invalidation and discontinuity hide previous evidence",
            gap_invalidated && gap_hidden && resumed_without_history,
        ),
        check(
            "missing HUD expires both fields and reestablishes baseline",
            missing_fields_expired && missing_return_baseline,
        ),
        check(
            "geometry A-B-A never revives either previous frame",
            resized_b && resized_a,
        ),
        check(
            "pending role hides and new role does not inherit history",
            role_hidden && role_changed && role_recovered,
        ),
        check(
            "replacement capture rejects prior identity then rebuilds",
            capture_replaced && capture_rebuilt,
        ),
        check(
            "wrong revision invalidates timeline",
            wrong_revision_rejected,
        ),
        check(
            "all visible events have current identity and bounded event age",
            latest_events_valid,
        ),
        check(
            "confirmed transitions occur and unknown readings remain explicit",
            metrics.confirmed_map_transition_samples > 2000 && metrics.unknown_field_samples > 0,
        ),
        check(
            "final retained timing windows have 96 injected samples",
            stats.recognition_samples == 96 && voice_stats.samples == 96,
        ),
        check(
            "final view contains bounded read-only projection without role names or capture IDs",
            final_view.events.len() <= 32
                && !final_view.events.is_empty()
                && !model_projection.contains("fixture-role")
                && !model_projection.contains("capture_id"),
        ),
    ];
    let total = probes.len();
    let passed = probes.iter().filter(|p| p.passed).count();
    Ok(Report {
        schema: "xideng-arena/1",
        scenario: "long-session",
        synthetic: true,
        clock: "virtual_seconds_not_wall_time",
        passed,
        total,
        metrics,
        probes,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn virtual_two_hour_continuity_is_deterministic_and_fully_bounded() {
        let report = super::long_session().unwrap();
        let failed: Vec<_> = report
            .probes
            .iter()
            .filter(|p| !p.passed)
            .map(|p| p.name)
            .collect();
        assert!(failed.is_empty(), "{failed:?}: {:?}", report.metrics);
        assert_eq!(report.total, 15);
        assert_eq!(report.metrics.accepted_frames, 7194);
    }
}
