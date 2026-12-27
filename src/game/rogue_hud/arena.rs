//! A synthetic client with independent cooldown, resource and hit accounting.
//! Uses the same pixel reader and proposal engine as the read-only replay.
use super::{
    CalibratedSlot, Engine, Evidence, Kind, Receipt, SIZE, Slot,
    replay::{Judge, Report, Score},
};
use crate::{
    assistant::pilot::Action,
    game::{
        Observation, Plan,
        combat_timing::{self, Event, Sample},
        hud,
    },
};
use anyhow::{Result, ensure};
use image::{Rgba, RgbaImage};
use serde::Serialize;
use std::time::Instant;

const TARGET: u32 = 1;
const TARGET_NAME: &str = "训练野猪";
const TICK: u64 = 75;
const BUILDER: Slot = Slot {
    slot: 2,
    energy: 45,
    rect: [460, 1070, 24, 24],
};
const FINISHER: Slot = Slot {
    slot: 5,
    energy: 25,
    rect: [592, 1070, 24, 24],
};
const READY: Rgba<u8> = Rgba([190, 149, 80, 255]);
const BLOCKED: Rgba<u8> = Rgba([52, 48, 40, 255]);

fn paint(frame: &mut RgbaImage, xywh: [u32; 4], color: Rgba<u8>) {
    let [x, y, w, h] = xywh;
    for row in y..y + h {
        for col in x..x + w {
            frame.put_pixel(col, row, color);
        }
    }
}

fn bar(frame: &mut RgbaImage, x: u32, y: u32, height: u32, percent: u8, fill: Rgba<u8>) {
    paint(frame, [x, y, 118, height], Rgba([32, 22, 14, 255]));
    paint(frame, [x, y, 118 * u32::from(percent) / 100, height], fill);
}

fn render(frame: &mut RgbaImage, health: u8, energy: u8, ready: bool) {
    let green = Rgba([25, 160, 15, 255]);
    bar(frame, 519, 809, 9, 100, green);
    bar(frame, 1286, 807, 10, health, green);
    bar(frame, 519, 825, 6, energy, Rgba([225, 189, 18, 255]));
    let color = if ready { READY } else { BLOCKED };
    paint(frame, BUILDER.rect, color);
    paint(frame, FINISHER.rect, color);
}

fn engine() -> Result<Engine> {
    let mut ready = RgbaImage::new(SIZE.0, SIZE.1);
    let mut blocked = RgbaImage::new(SIZE.0, SIZE.1);
    render(&mut ready, 100, 100, true);
    render(&mut blocked, 100, 100, false);
    Engine::new(
        TARGET,
        CalibratedSlot::new(BUILDER, &ready, &blocked)?,
        Some(CalibratedSlot::new(FINISHER, &ready, &blocked)?),
    )
}

fn evidence(in_range: bool, combo: u8) -> Evidence {
    Evidence {
        target: Some(TARGET),
        approved: true,
        single_hostile: true,
        in_range,
        facing: true,
        idle: true,
        combo_points: Some(combo),
    }
}

#[derive(Serialize)]
pub struct ArenaReport {
    source: &'static str,
    judgement: Report,
    confirmed_casts: combat_timing::Report,
    rejected_submissions: usize,
    fault_cases: Vec<&'static str>,
}

pub fn run() -> Result<ArenaReport> {
    let mut engine = engine()?;
    let mut plan = Plan::new("击杀1只训练野猪");
    let mut score = Score::default();
    let mut pixels = RgbaImage::new(SIZE.0, SIZE.1);
    let mut events = vec![
        Sample {
            ms: 0,
            event: Event::Select {
                target: Some(TARGET),
            },
        },
        Sample {
            ms: 0,
            event: Event::Range {
                target: TARGET,
                inside: Some(false),
            },
        },
    ];
    let (mut health, mut energy, mut combo) = (100u8, 100u8, 0u8);
    let mut ready_at = 0;
    let mut queued: Option<(super::Proposal, u64)> = None;
    let mut rejected = 0;
    for seq in 1..=240 {
        let captured = (seq - 1) * TICK;
        let delivered = captured + 12;
        let in_range = captured >= 150;
        if captured == 150 {
            events.push(Sample {
                ms: captured,
                event: Event::Range {
                    target: TARGET,
                    inside: Some(true),
                },
            });
        }
        let mut receipt = None;
        if let Some((proposal, execute_at)) = queued.take() {
            ensure!(captured >= execute_at, "沙盒时钟早于提交");
            let (cost, damage) = match proposal.kind {
                Kind::Builder => (45, 18),
                Kind::Finisher => (25, 40),
            };
            // Acceptance is decided by fixture state at delivery, not by the
            // engine or the calibration samples used to produce its proposal.
            let success = execute_at >= ready_at
                && execute_at >= 150
                && energy >= cost
                && health > 0
                && proposal.target == TARGET
                && (proposal.kind != Kind::Finisher || combo >= 4);
            if success {
                plan.record(&Action::Cast {
                    slot: proposal.slot,
                });
                energy -= cost;
                health = health.saturating_sub(damage);
                combo = if proposal.kind == Kind::Finisher {
                    0
                } else {
                    (combo + 1).min(5)
                };
                ready_at = execute_at + 1_000;
                events.push(Sample {
                    ms: execute_at,
                    event: Event::Cast { target: TARGET },
                });
            } else {
                rejected += 1;
            }
            receipt = Some(Receipt {
                frame: proposal.frame,
                target: proposal.target,
                success,
            });
        }
        if captured != 0 && captured % 150 == 0 {
            energy = energy.saturating_add(5).min(100);
        }
        let ready = captured >= ready_at;
        render(&mut pixels, health, energy, ready);
        let target_health = hud::target_health(&pixels);
        let death_seen = health == 0 && target_health == Some(0);
        plan.observe(Observation {
            seq,
            target: Some(TARGET_NAME.into()),
            target_health_percent: target_health,
            kill: death_seen.then(|| TARGET_NAME.into()),
            ..Observation::default()
        });
        let judge = if !in_range || !ready || health == 0 || receipt.is_some() {
            Judge::Hold
        } else if combo >= 4 && energy >= FINISHER.energy {
            Judge::Finisher
        } else if energy >= BUILDER.energy {
            Judge::Builder
        } else {
            Judge::Hold
        };
        let start = Instant::now();
        let proposal = engine.step(
            seq,
            captured,
            delivered,
            evidence(in_range, combo),
            &pixels,
            receipt,
        );
        score.observe(
            judge,
            captured,
            delivered,
            start.elapsed().as_micros() as u64,
            proposal,
        );
        if let Some(proposal) = proposal {
            ensure!(
                plan.matches_hunt_target(TARGET_NAME)
                    && plan
                        .validate(&Action::Cast {
                            slot: proposal.slot
                        })
                        .is_ok(),
                "沙盒提案未通过击杀计划校验"
            );
            queued = Some((proposal, delivered + 45));
        }
        if death_seen && plan.confirmed().is_some() {
            events.push(Sample {
                ms: captured,
                event: Event::Defeated { target: TARGET },
            });
            break;
        }
    }
    let judgement = score.finish();
    let confirmed_casts = combat_timing::measure(&events, "synthetic_rogue_receipts")?;
    let fault_cases = probe_faults()?;
    ensure!(
        confirmed_casts.confirmed_defeats == 1
            && confirmed_casts.successful_casts == 5
            && rejected == 0
            && judgement.wrong_proposals == 0
            && judgement.judged_proposals == 5,
        "潜行者 HUD 沙盒回归"
    );
    Ok(ArenaReport {
        source: "synthetic_hud_and_receipts",
        judgement,
        confirmed_casts,
        rejected_submissions: rejected,
        fault_cases,
    })
}

fn probe_faults() -> Result<Vec<&'static str>> {
    let mut frame = RgbaImage::new(SIZE.0, SIZE.1);
    let mut checked = Vec::new();
    for (name, meta, hp, energy, ready, age) in [
        ("out_of_range", evidence(false, 4), 100, 100, true, 12),
        (
            "wrong_facing",
            Evidence {
                facing: false,
                ..evidence(true, 4)
            },
            100,
            100,
            true,
            12,
        ),
        (
            "cast_in_progress",
            Evidence {
                idle: false,
                ..evidence(true, 4)
            },
            100,
            100,
            true,
            12,
        ),
        (
            "revoked",
            Evidence {
                approved: false,
                ..evidence(true, 4)
            },
            100,
            100,
            true,
            12,
        ),
        (
            "changed_target",
            Evidence {
                target: Some(2),
                ..evidence(true, 4)
            },
            100,
            100,
            true,
            12,
        ),
        (
            "multiple_enemies",
            Evidence {
                single_hostile: false,
                ..evidence(true, 4)
            },
            100,
            100,
            true,
            12,
        ),
        ("dead_target", evidence(true, 4), 0, 100, true, 12),
        ("low_energy", evidence(true, 4), 100, 10, true, 12),
        ("cooldown", evidence(true, 4), 100, 100, false, 12),
        ("stale_frame", evidence(true, 4), 100, 100, true, 200),
    ] {
        render(&mut frame, hp, energy, ready);
        let mut engine = engine()?;
        for seq in 1..=3 {
            let captured = seq * TICK;
            ensure!(
                engine
                    .step(seq, captured, captured + age, meta, &frame, None)
                    .is_none(),
                "不安全的出手提案：{name}"
            );
        }
        checked.push(name);
    }
    let mut engine = engine()?;
    render(&mut frame, 100, 100, true);
    let e = evidence(true, 0);
    ensure!(
        engine.step(1, 0, 12, e, &frame, None).is_none(),
        "单帧不能出手"
    );
    let first = engine
        .step(2, 75, 87, e, &frame, None)
        .ok_or_else(|| anyhow::anyhow!("缺少首个提案"))?;
    let unrelated = Receipt {
        frame: first.frame,
        target: 2,
        success: true,
    };
    ensure!(
        engine
            .step(3, 150, 162, e, &frame, Some(unrelated))
            .is_none(),
        "跨目标回执被采用"
    );
    ensure!(
        engine.step(4, 700, 712, e, &frame, None).is_none(),
        "无回执时重复出手"
    );
    ensure!(
        engine.step(5, 775, 787, e, &frame, None).is_none(),
        "回执超时后恢复出手"
    );
    checked.push("lost_or_wrong_receipt");
    let mut engine = self::engine()?;
    render(&mut frame, 100, 100, true);
    paint(&mut frame, BUILDER.rect, Rgba([0, 220, 220, 255]));
    ensure!(
        engine.step(1, 0, 12, e, &frame, None).is_none(),
        "单帧不能出手"
    );
    ensure!(
        engine.step(2, 75, 87, e, &frame, None).is_none(),
        "未知图标被当成已就绪"
    );
    checked.push("unrecognised_slot");
    Ok(checked)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        time::{SystemTime, UNIX_EPOCH},
    };

    #[test]
    fn rendered_hud_and_independent_receipts_complete_one_fight() -> anyhow::Result<()> {
        let report = super::run()?;
        assert_eq!(report.confirmed_casts.successful_casts, 5);
        assert_eq!(report.confirmed_casts.same_target_cast_interval.count, 4);
        assert_eq!(report.judgement.proposals_on_hold, 0);
        assert_eq!(report.fault_cases.len(), 12);
        Ok(())
    }

    #[test]
    fn jpeg_replay_measures_only_labelled_windows_and_waits_for_readback() -> Result<()> {
        let root = std::env::temp_dir().join(format!(
            "xideng-rogue-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        fs::create_dir(&root)?;
        let result = (|| -> Result<Report> {
            let mut pixels = RgbaImage::new(SIZE.0, SIZE.1);
            for (file, ready) in [("ready.jpg", true), ("blocked.jpg", false)] {
                render(&mut pixels, 100, 100, ready);
                let client = image::imageops::crop_imm(&pixels, 1, 31, 1920, 1080).to_image();
                image::DynamicImage::ImageRgba8(client)
                    .into_rgb8()
                    .save(root.join(file))?;
            }
            let evidence = serde_json::json!({
                "target": 1, "approved": true, "single_hostile": true,
                "in_range": true, "facing": true, "idle": true, "combo_points": 0
            });
            let frames: Vec<_> = ["builder", "builder", "hold"]
                .iter()
                .enumerate()
                .map(|(i, judge)| {
                    serde_json::json!({
                        "seq": i+1, "captured_ms": i*75, "delivered_ms": i*75+12,
                        "file": "ready.jpg", "evidence": evidence, "judge": judge
                    })
                })
                .collect();
            let manifest = serde_json::json!({
                "target": 1, "builder": {"config": {"slot": 2,"energy": 45,"rect": BUILDER.rect},
                "ready": "ready.jpg", "blocked": "blocked.jpg"}, "frames": frames
            });
            super::super::replay::run(&manifest.to_string(), &root)
        })();
        for file in ["ready.jpg", "blocked.jpg"] {
            let _ = fs::remove_file(root.join(file));
        }
        fs::remove_dir(root)?;
        let report = result?;
        assert_eq!(report.frames, 3);
        assert_eq!(report.eligible_windows, 1);
        assert_eq!(report.judged_proposals, 1);
        assert_eq!(report.wrong_proposals, 0);
        assert_eq!(report.proposals_on_hold, 0);
        Ok(())
    }
}
