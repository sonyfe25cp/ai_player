//! Read-only review of manually annotated video or synthetic scenario evidence.
//! This module has no input commands, game connection, live OCR or model.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

pub const MAX_DURATION_MS: u64 = 5 * 60 * 60 * 1000;
const MAX_SAMPLES: usize = 36_001;
const MAX_GAP_MS: u64 = 5_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Scenario {
    Quest,
    Farming,
    Battleground,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Unknown,
    Preparation,
    Travel,
    Engagement,
    Recovery,
    Outcome,
    Exit,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Sample {
    pub seq: u64,
    pub ms: u64,
    pub phase: Phase,
    /// Anonymous, monotonically increasing episode within one annotation file.
    #[serde(default = "first_episode")]
    pub episode: u32,
}

fn first_episode() -> u32 {
    1
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Trace {
    scenario: Scenario,
    samples: Vec<Sample>,
}

#[derive(Clone, Copy, Serialize)]
pub struct Profile {
    pub class: &'static str,
    pub focus: &'static str,
    pub source: &'static str,
}

// Reference links identify public teaching material; descriptions/chapters
// are not frame-level evidence. No numerical rotation or spec is inferred.
pub const PROFILES: &[Profile] = &[
    Profile {
        class: "潜行者",
        focus: "能量、连击点、单体目标与脱离风险",
        source: "https://www.youtube.com/watch?v=EV3cZzE2Y6o",
    },
    Profile {
        class: "术士",
        focus: "宠物状态、持续伤害、生命与法力的平衡",
        source: "https://www.youtube.com/watch?v=8-S3MKZwh0Y",
    },
    Profile {
        class: "法师",
        focus: "法力、控制、读条中断与安全距离",
        source: "https://www.youtube.com/watch?v=C6tyj99BsdY",
    },
    Profile {
        class: "战士",
        focus: "姿态、怒气、护盾和武器状态",
        source: "https://www.youtube.com/watch?v=Buy3XuREb6M",
    },
    Profile {
        class: "猎人",
        focus: "宠物、远近距离及资源状态",
        source: "https://www.youtube.com/watch?v=UCPSHXRav74",
    },
    Profile {
        class: "德鲁伊",
        focus: "当前形态、不同资源条和治疗可用性",
        source: "https://www.youtube.com/watch?v=ng0Foxd2hu4",
    },
    Profile {
        class: "牧师",
        focus: "盾、法力、施法与治疗角色差异",
        source: "https://www.youtube.com/watch?v=VOEQZCAQYI0",
    },
    Profile {
        class: "圣骑士",
        focus: "圣印状态、审判、法力与防护",
        source: "https://www.youtube.com/watch?v=gglu4t0dhaw",
    },
    Profile {
        class: "萨满祭司",
        focus: "图腾、资源、近战或法术角色差异",
        source: "https://www.youtube.com/watch?v=_HKWjknWtsM",
    },
];

#[derive(Clone, Copy, Serialize)]
pub struct ScenarioProfile {
    pub scenario: Scenario,
    pub review_focus: &'static str,
    pub source: &'static str,
}

pub const SCENARIOS: &[ScenarioProfile] = &[
    ScenarioProfile {
        scenario: Scenario::Quest,
        review_focus: "任务接受、路线偏移、目标确认、结果与交付证据分开",
        source: "https://www.youtube.com/watch?v=6CCOIK1t4fY",
    },
    ScenarioProfile {
        scenario: Scenario::Farming,
        review_focus: "每轮观察、交战、恢复和空跑区分；死亡或未知不算收益",
        source: "https://www.youtube.com/watch?v=tpdWCh2w6T8",
    },
    ScenarioProfile {
        scenario: Scenario::Battleground,
        review_focus: "赛后复盘：目标地图变化、队伍职责、死亡与恢复、结算；不提供实时战斗策略或输入",
        source: "https://www.youtube.com/watch?v=9Sd-QEBG96c",
    },
];

#[derive(Debug, Serialize)]
pub struct Report {
    pub scenario: Scenario,
    pub input_dispatch: bool,
    pub elapsed_ms: u64,
    pub accepted_samples: usize,
    pub rejected_samples: usize,
    pub interruptions: usize,
    pub confirmed_changes: usize,
    pub observed_outcomes: usize,
    pub observed_recoveries: usize,
    pub observed_exits: usize,
    pub episodes_started: usize,
    pub episodes_without_outcome: usize,
    pub stale_episode_samples: usize,
    pub post_deadline_samples: usize,
    pub final_episode: Option<u32>,
    /// Last confirmed phase. A different single observation is pending.
    pub final_phase: Option<Phase>,
    pub pending_phase: Option<Phase>,
    pub duration_limit_reached: bool,
}

// Unknown and discontinuities invalidate evidence; two fresh matching
// annotations are needed even to re-establish a baseline. A phase change
// is not proof that an in-game action was performed.
pub fn review(scenario: Scenario, samples: &[Sample]) -> Result<Report> {
    ensure!(
        !samples.is_empty() && samples.len() <= MAX_SAMPLES,
        "样本数量无效"
    );
    let mut result = Report {
        scenario,
        input_dispatch: false,
        elapsed_ms: 0,
        accepted_samples: 0,
        rejected_samples: 0,
        interruptions: 0,
        confirmed_changes: 0,
        observed_outcomes: 0,
        observed_recoveries: 0,
        observed_exits: 0,
        episodes_started: 0,
        episodes_without_outcome: 0,
        stale_episode_samples: 0,
        post_deadline_samples: 0,
        final_episode: None,
        final_phase: None,
        pending_phase: None,
        duration_limit_reached: false,
    };
    let mut previous: Option<Sample> = None;
    let mut candidate: Option<Phase> = None;
    let mut active = false;
    let mut recovery = false;
    let mut outcome_counted = false;
    let mut outcome_continuous = false;
    let mut exit_counted = false;
    for &sample in samples {
        if sample.ms > MAX_DURATION_MS || result.duration_limit_reached {
            result.rejected_samples += 1;
            result.post_deadline_samples += 1;
            result.duration_limit_reached = true;
            continue;
        }
        if result
            .final_episode
            .is_some_and(|episode| sample.episode < episode)
        {
            result.rejected_samples += 1;
            result.stale_episode_samples += 1;
            continue;
        }
        if sample.seq == 0
            || sample.episode == 0
            || previous.is_some_and(|last| sample.seq <= last.seq || sample.ms <= last.ms)
        {
            result.rejected_samples += 1;
            continue;
        }
        let gap = previous
            .is_some_and(|last| sample.ms - last.ms > MAX_GAP_MS || sample.seq - last.seq > 1);
        previous = Some(sample);
        result.elapsed_ms = sample.ms;
        result.duration_limit_reached = sample.ms == MAX_DURATION_MS;
        result.accepted_samples += 1;
        if result.final_episode != Some(sample.episode) {
            result.final_episode = Some(sample.episode);
            result.episodes_started += 1;
            candidate = None;
            result.final_phase = None;
            active = false;
            recovery = false;
            outcome_counted = false;
            outcome_continuous = false;
            exit_counted = false;
        }
        if gap || sample.phase == Phase::Unknown {
            result.interruptions += 1;
            candidate = None;
            result.final_phase = None;
            active = false;
            recovery = false;
            outcome_continuous = false;
            if sample.phase == Phase::Unknown {
                continue;
            }
        }
        if candidate != Some(sample.phase) {
            candidate = Some(sample.phase);
            continue;
        }
        let old = result.final_phase;
        if old == candidate {
            continue;
        }
        result.final_phase = candidate;
        if old.is_some() {
            result.confirmed_changes += 1;
        }
        match sample.phase {
            Phase::Preparation | Phase::Travel => {
                active = false;
                recovery = false;
            }
            Phase::Engagement => {
                if active && recovery {
                    result.observed_recoveries += 1;
                }
                active = true;
                recovery = false;
            }
            Phase::Recovery => {
                recovery = active;
            }
            Phase::Outcome => {
                if active && !outcome_counted {
                    result.observed_outcomes += 1;
                    outcome_counted = true;
                    outcome_continuous = true;
                }
                active = false;
                recovery = false;
            }
            Phase::Exit => {
                if outcome_continuous && !exit_counted {
                    result.observed_exits += 1;
                    exit_counted = true;
                }
                active = false;
                recovery = false;
            }
            Phase::Unknown => unreachable!(),
        }
    }
    result.episodes_without_outcome = result.episodes_started - result.observed_outcomes;
    result.pending_phase = candidate.filter(|phase| Some(*phase) != result.final_phase);
    Ok(result)
}

pub fn from_json(text: &str) -> Result<Report> {
    let trace: Trace = serde_json::from_str(text)?;
    review(trace.scenario, &trace.samples)
}

/// Five hours of virtual annotations, not five hours of actual play. The
/// synthetic phase cycle deliberately includes a recovery and outcome.
pub fn five_hour_fixture() -> Result<Report> {
    let samples: Vec<_> = (0..=18_000)
        .map(|second| {
            let episode = (second.min(17_999) / 600 + 1) as u32;
            let phase = match second.min(17_999) % 600 {
                0..=59 => Phase::Preparation,
                60..=119 => Phase::Travel,
                120..=299 | 330..=539 => Phase::Engagement,
                300..=329 => Phase::Recovery,
                540..=569 => Phase::Outcome,
                _ => Phase::Exit,
            };
            Sample {
                seq: second + 1,
                ms: second * 1000,
                phase,
                episode,
            }
        })
        .collect();
    review(Scenario::Battleground, &samples)
}

/// Separately generated fault trace: one episode loses the result, the
/// next has an independent outcome, old episode evidence is rejected, and
/// the final synthetic episode remains unfinished at the deadline.
pub fn five_hour_fault_fixture() -> Result<Report> {
    let mut samples = Vec::with_capacity(18_003);
    for second in 0..=18_000 {
        let episode = (second.min(17_999) / 600 + 1) as u32;
        let interval = second.min(17_999) % 600;
        let phase = match (episode, interval) {
            (2, 530..=599) => Phase::Unknown,
            (30, 540..=599) => Phase::Engagement,
            (_, 0..=59) => Phase::Preparation,
            (_, 60..=119) => Phase::Travel,
            (_, 120..=299 | 330..=539) => Phase::Engagement,
            (_, 300..=329) => Phase::Recovery,
            (_, 540..=569) => Phase::Outcome,
            _ => Phase::Exit,
        };
        if second == 1_250 {
            samples.push(Sample {
                seq: second + 1,
                ms: second * 1000 - 1,
                phase: Phase::Outcome,
                episode: 2,
            });
        }
        samples.push(Sample {
            seq: second + 1,
            ms: second * 1000,
            phase,
            episode,
        });
    }
    samples.push(Sample {
        seq: 18_002,
        ms: MAX_DURATION_MS + 1,
        phase: Phase::Outcome,
        episode: 30,
    });
    review(Scenario::Battleground, &samples)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn s(seq: u64, ms: u64, phase: Phase) -> Sample {
        Sample {
            seq,
            ms,
            phase,
            episode: 1,
        }
    }

    #[test]
    fn distinct_class_profiles_and_no_live_commands() {
        assert_eq!(PROFILES.len(), 9);
        assert_eq!(SCENARIOS.len(), 3);
        let names: std::collections::HashSet<_> = PROFILES.iter().map(|p| p.class).collect();
        assert_eq!(names.len(), 9);
        assert!(PROFILES.iter().all(
            |p| !p.focus.is_empty() && p.source.starts_with("https://www.youtube.com/watch?v=")
        ));
    }

    #[test]
    fn five_hour_offline_review_is_bounded_and_verifies_30_observed_cycles() {
        let report = five_hour_fixture().unwrap();
        assert_eq!(report.accepted_samples, 18_001);
        assert_eq!(report.elapsed_ms, MAX_DURATION_MS);
        assert!(report.duration_limit_reached);
        assert_eq!(report.observed_outcomes, 30);
        assert_eq!(report.observed_recoveries, 30);
        assert_eq!(report.pending_phase, None);
        assert_eq!(report.observed_exits, 30);
        assert_eq!(report.episodes_without_outcome, 0);
        assert_eq!(report.rejected_samples, 0);
        assert_eq!(report.interruptions, 0);
        assert!(!report.input_dispatch);
    }

    #[test]
    fn long_fault_fixture_has_no_late_or_post_stop_outcomes() {
        let report = five_hour_fault_fixture().unwrap();
        assert_eq!(report.accepted_samples, 18_001);
        assert_eq!(report.episodes_started, 30);
        assert_eq!(report.observed_outcomes, 28);
        assert_eq!(report.observed_exits, 28);
        assert_eq!(report.episodes_without_outcome, 2);
        assert_eq!(report.stale_episode_samples, 1);
        assert_eq!(report.post_deadline_samples, 1);
        assert_eq!(report.rejected_samples, 2);
        assert_eq!(report.final_phase, Some(Phase::Engagement));
        assert!(report.duration_limit_reached);
        assert!(!report.input_dispatch);
    }

    #[test]
    fn repeated_outcome_and_unconfirmed_glitches_do_not_create_results() {
        use Phase::*;
        let report = review(
            Scenario::Quest,
            &[
                s(1, 0, Outcome),
                s(2, 100, Outcome),
                s(3, 200, Engagement),
                s(4, 300, Outcome),
                s(5, 400, Outcome),
                s(6, 500, Engagement),
                s(7, 600, Engagement),
                s(8, 700, Outcome),
                s(9, 800, Outcome),
                s(10, 900, Outcome),
                s(10, 1000, Outcome),
            ],
        )
        .unwrap();
        assert_eq!(report.observed_outcomes, 1);
        assert_eq!(report.rejected_samples, 1);
    }

    #[test]
    fn gap_and_unknown_never_connect_outcomes_or_recovery() {
        use Phase::*;
        let report = review(
            Scenario::Farming,
            &[
                s(1, 0, Engagement),
                s(2, 100, Engagement),
                s(3, 200, Recovery),
                s(4, 300, Recovery),
                s(5, 400, Unknown),
                s(6, 500, Engagement),
                s(7, 600, Engagement),
                s(8, 7000, Outcome),
                s(9, 7100, Outcome),
                s(10, 7200, Engagement),
                s(11, 7300, Engagement),
                s(12, 7400, Outcome),
                s(13, 7500, Outcome),
            ],
        )
        .unwrap();
        assert_eq!(report.interruptions, 2);
        assert_eq!(report.observed_outcomes, 1);
        assert_eq!(report.observed_recoveries, 0);
    }

    #[test]
    fn missed_sequences_invalidate_attribution() {
        use Phase::*;
        let report = review(
            Scenario::Battleground,
            &[
                s(1, 0, Engagement),
                s(2, 100, Engagement),
                s(4, 200, Outcome),
                s(5, 300, Outcome),
            ],
        )
        .unwrap();
        assert_eq!(report.interruptions, 1);
        assert_eq!(report.observed_outcomes, 0);
    }

    #[test]
    fn invalid_input_and_deadline_are_not_silent_successes() {
        assert!(review(Scenario::Quest, &[]).is_err());
        assert!(from_json(r#"{"scenario":"quest","samples":[{"seq":1,"ms":0,"phase":"travel","action":"move"}]}"#).is_err());
        let report = review(
            Scenario::Quest,
            &[
                s(0, 0, Phase::Unknown),
                s(1, 0, Phase::Preparation),
                s(2, MAX_DURATION_MS, Phase::Preparation),
                s(3, MAX_DURATION_MS + 1, Phase::Engagement),
            ],
        )
        .unwrap();
        assert_eq!(report.rejected_samples, 2);
        assert_eq!(report.final_phase, None);
        assert!(report.duration_limit_reached);
        let parsed = from_json(r#"{"scenario":"farming","samples":[{"seq":1,"ms":0,"phase":"travel"},{"seq":2,"ms":1000,"phase":"travel"}]}"#).unwrap();
        assert_eq!(parsed.final_phase, Some(Phase::Travel));
        assert!(!parsed.duration_limit_reached);
    }
}
