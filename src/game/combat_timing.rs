//! Read-only combat measurements, shared by the offline CLI and synthetic arena.
pub mod arena;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Block {
    Range,
    Cooldown,
    Resource,
    Equipment,
    Other,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
pub enum Event {
    Select { target: Option<u32> },
    Moving { active: bool },
    Turning { active: bool },
    Range { target: u32, inside: Option<bool> },
    Cast { target: u32 },
    Defeated { target: u32 },
    DeadHint,
    Blocked { reason: Block },
    Gap,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct Sample {
    pub ms: u64,
    #[serde(flatten)]
    pub event: Event,
}

#[derive(Default, Serialize)]
pub struct Timing {
    pub count: usize,
    pub p50_ms: Option<u64>,
    pub p95_ms: Option<u64>,
}

impl Timing {
    pub(super) fn measure(mut samples: Vec<u64>) -> Self {
        samples.sort_unstable();
        let count = samples.len();
        let percentile =
            |percent: usize| (count > 0).then(|| samples[(count * percent).div_ceil(100) - 1]);
        Self {
            count,
            p50_ms: percentile(50),
            p95_ms: percentile(95),
        }
    }
}

#[derive(Default, Serialize)]
pub struct Report {
    pub source: &'static str,
    pub duration_ms: u64,
    pub successful_casts: usize,
    pub casts_while_moving: usize,
    pub casts_while_turning: usize,
    pub selections_while_moving: usize,
    pub confirmed_defeats: usize,
    pub dead_target_hints: usize,
    pub blocked: BTreeMap<&'static str, usize>,
    pub range_to_first_cast: Timing,
    pub same_target_cast_interval: Timing,
    pub defeat_to_next_cast: Timing,
    pub first_cast_to_defeat: Timing,
}

pub fn measure(samples: &[Sample], source: &'static str) -> Result<Report> {
    ensure!(
        !samples.is_empty() && samples.len() <= 20_000,
        "需要 1 到 20000 条节奏事件"
    );
    let start = samples[0].ms;
    let end = samples[samples.len() - 1].ms;
    ensure!(
        end >= start && end - start <= 3_600_000,
        "节奏样本最多覆盖一小时"
    );
    let mut report = Report {
        source,
        duration_ms: end - start,
        ..Report::default()
    };
    let (mut selected, mut in_range, mut first_cast, mut last_cast, mut last_defeat) =
        (None, None, None, None, None);
    let (mut moving, mut turning, mut saw_outside) = (false, false, false);
    let mut defeated = std::collections::BTreeSet::new();
    let (mut approach, mut casts, mut handoff, mut fights) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut previous = start;
    for &Sample { ms, event } in samples {
        ensure!(ms >= previous, "节奏事件时间必须单调");
        previous = ms;
        match event {
            Event::Select { target } if target != selected => {
                if target.is_some() && moving {
                    report.selections_while_moving += 1;
                }
                selected = target;
                (in_range, first_cast, last_cast) = (None, None, None);
                saw_outside = false;
            }
            Event::Moving { active } => moving = active,
            Event::Turning { active } => turning = active,
            Event::Range { target, inside } if selected == Some(target) => match inside {
                Some(true) if saw_outside => {
                    in_range.get_or_insert(ms);
                }
                Some(false) => {
                    saw_outside = true;
                    in_range = None;
                }
                None => {
                    saw_outside = false;
                    in_range = None;
                }
                _ => {}
            },
            Event::Cast { target } if selected == Some(target) && !defeated.contains(&target) => {
                report.successful_casts += 1;
                report.casts_while_moving += usize::from(moving);
                report.casts_while_turning += usize::from(turning);
                if let Some(before) = last_cast {
                    casts.push(ms - before);
                } else {
                    first_cast = Some(ms);
                    if let Some(entered) = in_range {
                        approach.push(ms - entered);
                    }
                    if let Some((old_target, death)) = last_defeat.take()
                        && old_target != target
                    {
                        handoff.push(ms - death);
                    }
                }
                last_cast = Some(ms);
            }
            Event::Defeated { target } if defeated.insert(target) => {
                report.confirmed_defeats += 1;
                if selected == Some(target) {
                    if let Some(first) = first_cast.take() {
                        fights.push(ms - first);
                    }
                    (selected, in_range, last_cast) = (None, None, None);
                    last_defeat = Some((target, ms));
                }
            }
            Event::DeadHint => report.dead_target_hints += 1,
            Event::Blocked { reason } => {
                let label = match reason {
                    Block::Range => "range",
                    Block::Cooldown => "cooldown",
                    Block::Resource => "resource",
                    Block::Equipment => "equipment",
                    Block::Other => "other",
                };
                *report.blocked.entry(label).or_default() += 1;
            }
            Event::Gap => {
                (selected, in_range, first_cast, last_cast, last_defeat) =
                    (None, None, None, None, None);
                (moving, turning) = (false, false);
                saw_outside = false;
            }
            _ => {}
        }
    }
    report.range_to_first_cast = Timing::measure(approach);
    report.same_target_cast_interval = Timing::measure(casts);
    report.defeat_to_next_cast = Timing::measure(handoff);
    report.first_cast_to_defeat = Timing::measure(fights);
    Ok(report)
}

pub fn from_json(input: &str) -> Result<Report> {
    measure(&serde_json::from_str::<Vec<Sample>>(input)?, "structured")
}

#[derive(Deserialize)]
struct WorkshopTrace {
    dropped: usize,
    events: Vec<WorkshopEvent>,
}

#[derive(Deserialize)]
struct WorkshopEvent {
    t: f64,
    event: String,
    args: Vec<serde_json::Value>,
}

/// Workshop reports selection changes without unit identity. Each interval is
/// a provisional selection, and death errors remain hints. No args are emitted.
pub fn from_workshop(input: &str) -> Result<Report> {
    let trace: WorkshopTrace = serde_json::from_str(input)?;
    ensure!(trace.dropped == 0, "工坊事件有丢失，无法可靠配对");
    ensure!(
        !trace.events.is_empty() && trace.events.len() <= 10_000,
        "工坊追踪需要 1 到 10000 条事件"
    );
    let mut selection = 0u32;
    let mut last = 0.0;
    let mut samples = Vec::new();
    let mut seen_casts = std::collections::BTreeSet::new();
    for row in trace.events {
        ensure!((last..=3600.0).contains(&row.t), "工坊事件时间无效或回退");
        last = row.t;
        let ms = (row.t * 1000.0).round() as u64;
        let event = match row.event.as_str() {
            "PLAYER_TARGET_CHANGED" => {
                selection += 1;
                Event::Select {
                    target: Some(selection),
                }
            }
            "PLAYER_STARTED_MOVING" => Event::Moving { active: true },
            "PLAYER_STOPPED_MOVING" => Event::Moving { active: false },
            "UNIT_SPELLCAST_SUCCEEDED"
                if selection > 0 && row.args.first().and_then(|v| v.as_str()) == Some("player") =>
            {
                let [_, ticket, spell, ..] = row.args.as_slice() else {
                    continue;
                };
                let (Some(ticket), Some(_)) = (ticket.as_str(), spell.as_u64()) else {
                    continue;
                };
                if ticket.is_empty() || !seen_casts.insert(ticket.to_owned()) {
                    continue;
                }
                Event::Cast { target: selection }
            }
            "UI_ERROR_MESSAGE" => match row.args.first().and_then(|v| v.as_u64()) {
                Some(57) => Event::DeadHint,
                Some(402) => Event::Blocked {
                    reason: Block::Range,
                },
                Some(62) => Event::Blocked {
                    reason: Block::Cooldown,
                },
                Some(361) => Event::Blocked {
                    reason: Block::Resource,
                },
                _ if row.args.get(1).and_then(|v| v.as_str()) == Some("主手上必须装备近战武器") => {
                    Event::Blocked {
                        reason: Block::Equipment,
                    }
                }
                _ => Event::Blocked {
                    reason: Block::Other,
                },
            },
            _ => continue,
        };
        samples.push(Sample { ms, event });
    }
    measure(&samples, "workshop_selection_intervals")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_measures_observed_range_entry_and_confirmed_death_once() -> Result<()> {
        let report = from_json(
            r#"[
            {"ms":0,"event":"select","target":1},
            {"ms":25,"event":"range","target":1,"inside":false},
            {"ms":40,"event":"range","target":1,"inside":true},
            {"ms":60,"event":"cast","target":1},
            {"ms":140,"event":"dead_hint"},
            {"ms":150,"event":"defeated","target":1},
            {"ms":160,"event":"defeated","target":1},
            {"ms":170,"event":"select","target":2},
            {"ms":200,"event":"range","target":2,"inside":true},
            {"ms":220,"event":"cast","target":2}
        ]"#,
        )?;
        assert_eq!(report.confirmed_defeats, 1);
        assert_eq!(report.dead_target_hints, 1);
        assert_eq!(report.range_to_first_cast.count, 1);
        assert_eq!(report.range_to_first_cast.p95_ms, Some(20));
        assert_eq!(report.defeat_to_next_cast.p50_ms, Some(70));
        assert_eq!(report.first_cast_to_defeat.p50_ms, Some(90));
        Ok(())
    }

    #[test]
    fn workshop_filters_duplicate_and_non_player_casts_without_promoting_hints() -> Result<()> {
        let report = from_workshop(
            r#"{"dropped":0,"events":[
            {"t":0.1,"event":"PLAYER_TARGET_CHANGED","args":[]},
            {"t":0.2,"event":"PLAYER_STARTED_MOVING","args":[]},
            {"t":0.3,"event":"UNIT_SPELLCAST_SUCCEEDED","args":["player","first",123]},
            {"t":0.3,"event":"UNIT_SPELLCAST_SUCCEEDED","args":["targettarget","first",123]},
            {"t":0.4,"event":"UNIT_SPELLCAST_SUCCEEDED","args":["player","first",123]},
            {"t":1.3,"event":"UNIT_SPELLCAST_SUCCEEDED","args":["player","second",123]},
            {"t":1.4,"event":"UI_ERROR_MESSAGE","args":[57,"目标已经死亡"]}
        ]}"#,
        )?;
        assert_eq!(report.successful_casts, 2);
        assert_eq!(report.casts_while_moving, 2);
        assert_eq!(report.same_target_cast_interval.p50_ms, Some(1_000));
        assert_eq!(report.dead_target_hints, 1);
        assert_eq!(report.confirmed_defeats, 0);
        assert_eq!(report.defeat_to_next_cast.count, 0);
        assert!(from_workshop(r#"{"dropped":1,"events":[]}"#).is_err());
        Ok(())
    }

    #[test]
    fn a_gap_cannot_join_an_engagement_or_leave_motion_active() -> Result<()> {
        let report = from_json(
            r#"[
            {"ms":0,"event":"select","target":1},
            {"ms":25,"event":"moving","active":true},
            {"ms":40,"event":"range","target":1,"inside":false},
            {"ms":60,"event":"gap"},
            {"ms":140,"event":"select","target":1},
            {"ms":150,"event":"range","target":1,"inside":true},
            {"ms":160,"event":"cast","target":1}
        ]"#,
        )?;
        assert_eq!(report.successful_casts, 1);
        assert_eq!(report.casts_while_moving, 0);
        assert_eq!(report.range_to_first_cast.count, 0);
        Ok(())
    }
}
