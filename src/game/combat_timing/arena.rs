//! Synthetic PvE timing probe. The only actuator mutates an in-memory fixture.
use super::{Block, Event, Report, Sample, measure};
use anyhow::{Result, ensure};
use serde::Serialize;

const TICK: u64 = 50;
const DEADLINE: u64 = 30_000;
const RANGE: u8 = 5;
const CONTACT: u8 = 2;
const COOLDOWN: u64 = 1_000;
const TARGETS: [u32; 3] = [1, 2, 3];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Serial,
    Overlap,
}

#[derive(Serialize)]
pub struct Comparison {
    serial: Report,
    overlap: Report,
    revoked: Report,
}

pub fn compare() -> Result<Comparison> {
    let serial = measure(&run(Mode::Serial, None), "synthetic_serial")?;
    let overlap = measure(&run(Mode::Overlap, None), "synthetic_overlap")?;
    let revoke_at = 1_200;
    let revoked_log = run(Mode::Overlap, Some(revoke_at));
    let revoked = measure(&revoked_log, "synthetic_revoked")?;
    ensure!(
        serial.confirmed_defeats == TARGETS.len()
            && overlap.confirmed_defeats == serial.confirmed_defeats
            && overlap.successful_casts == serial.successful_casts
            && overlap.duration_ms < serial.duration_ms
            && overlap.casts_while_moving > 0
            && overlap.casts_while_turning > 0
            && overlap.selections_while_moving == TARGETS.len()
            && revoked.confirmed_defeats == 0
            && revoked.duration_ms == revoke_at
            && revoked_log
                .iter()
                .filter(|sample| sample.ms >= revoke_at)
                .all(|sample| {
                    matches!(
                        sample.event,
                        Event::Moving { active: false }
                            | Event::Turning { active: false }
                            | Event::Gap
                    )
                }),
        "合成节奏回归"
    );
    Ok(Comparison {
        serial,
        overlap,
        revoked,
    })
}

fn run(mode: Mode, revoke_at: Option<u64>) -> Vec<Sample> {
    let ends_at = revoke_at.unwrap_or(DEADLINE).min(DEADLINE);
    let mut events = vec![Sample {
        ms: 0,
        event: Event::Gap,
    }];
    let mut now = 0;
    let mut moving = false;
    let mut turning = false;
    let mut cooldown_until = 0;
    let mut energy_ready_at = 0;
    let mut candidate_ready_at = 350;
    for target in TARGETS {
        // The existing fixture order is the authorized scope for this probe.
        now = now.max(candidate_ready_at);
        if now >= ends_at {
            break;
        }
        if mode == Mode::Overlap {
            update_motion(&mut events, now, &mut moving, true, Motion::Move);
        }
        events.push(Sample {
            ms: now,
            event: Event::Select {
                target: Some(target),
            },
        });
        events.push(Sample {
            ms: now,
            event: Event::Range {
                target,
                inside: Some(false),
            },
        });
        let mut distance = 18;
        let mut heading_error = 6;
        let mut inside = false;
        let mut hp = 4;
        let mut next_dispatch = now;
        let encounter_start = now;
        let mut reported_block = false;
        let mut next_candidate_ready_at = None;
        loop {
            now += TICK;
            if now >= ends_at {
                update_motion(&mut events, now, &mut moving, false, Motion::Move);
                update_motion(&mut events, now, &mut turning, false, Motion::Turn);
                events.push(Sample {
                    ms: now,
                    event: Event::Gap,
                });
                return events;
            }
            // Every iteration observes fixture state before deciding. A cast
            // sets health in the adapter; only the next observation sees zero.
            if hp == 0 {
                update_motion(&mut events, now, &mut moving, false, Motion::Move);
                update_motion(&mut events, now, &mut turning, false, Motion::Turn);
                events.push(Sample {
                    ms: now,
                    event: Event::Defeated { target },
                });
                candidate_ready_at = next_candidate_ready_at.unwrap_or(now + 350);
                break;
            }
            // Looking ahead only prepares the next authorized candidate.
            // Selection waits for the independent defeat observation above.
            if mode == Mode::Overlap && hp == 1 && target != TARGETS[TARGETS.len() - 1] {
                next_candidate_ready_at.get_or_insert(now + 350);
            }
            if !inside && distance <= RANGE {
                inside = true;
                // The fixture's target sidesteps as the player enters range.
                heading_error = 1;
                events.push(Sample {
                    ms: now,
                    event: Event::Range {
                        target,
                        inside: Some(true),
                    },
                });
                if mode == Mode::Serial {
                    next_dispatch = next_dispatch.max(now + 350);
                }
            }
            let want_turn = heading_error > 0;
            let want_move = distance > CONTACT && (mode == Mode::Overlap || !want_turn);
            update_motion(&mut events, now, &mut turning, want_turn, Motion::Turn);
            update_motion(&mut events, now, &mut moving, want_move, Motion::Move);

            // One fixture illustrates a temporary weapon lock from a separate
            // observation. It does not consume a cast or alter the cooldown.
            let weapon_available =
                target != 2 || !(1_900..2_600).contains(&(now - encounter_start));
            if !weapon_available && !reported_block {
                events.push(Sample {
                    ms: now,
                    event: Event::Blocked {
                        reason: Block::Equipment,
                    },
                });
                reported_block = true;
            }
            if inside
                && heading_error <= 1
                && weapon_available
                && now >= cooldown_until.max(energy_ready_at).max(next_dispatch)
                && (mode == Mode::Overlap || !moving)
            {
                hp -= 1;
                cooldown_until = now + COOLDOWN;
                // The last hit of each fight needs a longer energy interval.
                energy_ready_at = now + if hp == 1 { 1_450 } else { 0 };
                next_dispatch = now + if mode == Mode::Serial { 1_300 } else { 0 };
                events.push(Sample {
                    ms: now,
                    event: Event::Cast { target },
                });
            }

            if want_turn {
                heading_error -= 1;
            }
            if want_move {
                distance -= 1;
            }
        }
    }
    events
}

enum Motion {
    Move,
    Turn,
}

fn update_motion(
    events: &mut Vec<Sample>,
    ms: u64,
    current: &mut bool,
    active: bool,
    motion: Motion,
) {
    if *current != active {
        let event = match motion {
            Motion::Move => Event::Moving { active },
            Motion::Turn => Event::Turning { active },
        };
        events.push(Sample { ms, event });
        *current = active;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlap_uses_observed_windows_and_keeps_independent_defeat_receipts() -> Result<()> {
        let comparison = compare()?;
        assert_eq!(
            comparison.overlap.same_target_cast_interval.p50_ms,
            Some(COOLDOWN)
        );
        assert_eq!(
            comparison.overlap.defeat_to_next_cast.count,
            TARGETS.len() - 1
        );
        assert_eq!(comparison.overlap.blocked.get("equipment"), Some(&1));
        assert_eq!(comparison.revoked.successful_casts, 1);

        let events = run(Mode::Overlap, None);
        for pair in TARGETS.windows(2) {
            let death = events.iter().position(
                |entry| matches!(entry.event, Event::Defeated { target } if target == pair[0]),
            );
            let selection = events.iter().position(|entry| {
                matches!(entry.event, Event::Select { target: Some(target) } if target == pair[1])
            });
            assert!(matches!((death, selection), (Some(a), Some(b)) if a < b));
        }
        Ok(())
    }
}
