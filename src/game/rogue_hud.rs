//! First-pass rogue decisions from local HUD pixels. The caller supplies
//! independently reviewed target, range and facing evidence. No input handle.
pub mod arena;
pub mod replay;

use super::{hud, skills};
use anyhow::{Context, Result, ensure};
use image::RgbaImage;
use serde::{Deserialize, Serialize};

const SIZE: (u32, u32) = (1922, 1112);
const MAX_AGE_MS: u64 = 180;
const RECEIPT_TIMEOUT_MS: u64 = 550;
const MAX_GAP_MS: u64 = 240;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Builder,
    Finisher,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SkillRule {
    finisher_min_combo: u8,
}

impl SkillRule {
    fn builtin() -> Result<Self> {
        let id = skills::combat_id("潜行者").context("缺少潜行者 Skill")?;
        let source = skills::builtin_source(id).context("缺少内置潜行者 Skill")?;
        let (_, config) = source
            .split_once("```xideng-rogue-policy")
            .context("缺少潜行者本机规则")?;
        let (config, _) = config.split_once("```").context("缺少规则结束标记")?;
        let rule: Self = serde_json::from_str(config.trim())?;
        ensure!((1..=5).contains(&rule.finisher_min_combo), "连击点阈值无效");
        Ok(rule)
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct Slot {
    slot: u8,
    energy: u8,
    rect: [u32; 4],
}

type Signature = [[u8; 3]; 16];

impl Slot {
    fn signature(self, frame: &RgbaImage) -> Option<Signature> {
        let [x, y, w, h] = self.rect;
        if frame.dimensions() != SIZE
            || !(8..=96).contains(&w)
            || !(8..=96).contains(&h)
            || x.checked_add(w)? > SIZE.0
            || y.checked_add(h)? > SIZE.1
        {
            return None;
        }
        Some(std::array::from_fn(|i| {
            let col = i as u32 % 4;
            let row = i as u32 / 4;
            let mut rgb = [0u32; 3];
            for dy in [1, 3] {
                for dx in [1, 3] {
                    let p =
                        frame.get_pixel(x + (4 * col + dx) * w / 16, y + (4 * row + dy) * h / 16);
                    for (out, channel) in rgb.iter_mut().zip(p.0) {
                        *out += u32::from(channel);
                    }
                }
            }
            rgb.map(|sum| (sum / 4) as u8)
        }))
    }
}

fn distance(a: &Signature, b: &Signature) -> u32 {
    a.iter()
        .flatten()
        .zip(b.iter().flatten())
        .map(|(a, b)| u32::from(a.abs_diff(*b)))
        .sum::<u32>()
}

struct CalibratedSlot {
    config: Slot,
    ready: Signature,
    blocked: Signature,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Readiness {
    Ready,
    Blocked,
    Unknown,
}

impl CalibratedSlot {
    fn new(config: Slot, ready: &RgbaImage, blocked: &RgbaImage) -> Result<Self> {
        ensure!(
            (1..=10).contains(&config.slot) && (1..=100).contains(&config.energy),
            "槽位或能量消耗无效"
        );
        let ready = config
            .signature(ready)
            .context("就绪样本的 HUD 尺寸或槽位区域无效")?;
        let blocked = config
            .signature(blocked)
            .context("阻塞样本的 HUD 尺寸或槽位区域无效")?;
        ensure!(distance(&ready, &blocked) >= 48 * 20, "槽位样本差异不足");
        Ok(Self {
            config,
            ready,
            blocked,
        })
    }

    fn readiness(&self, frame: &RgbaImage) -> Readiness {
        let Some(now) = self.config.signature(frame) else {
            return Readiness::Unknown;
        };
        let ready = distance(&now, &self.ready);
        let blocked = distance(&now, &self.blocked);
        if ready <= 48 * 12 && ready + 48 * 8 < blocked {
            Readiness::Ready
        } else if blocked <= 48 * 12 && blocked + 48 * 8 < ready {
            Readiness::Blocked
        } else {
            Readiness::Unknown
        }
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct Evidence {
    target: Option<u32>,
    approved: bool,
    single_hostile: bool,
    in_range: bool,
    facing: bool,
    idle: bool,
    combo_points: Option<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
struct Proposal {
    frame: u64,
    target: u32,
    kind: Kind,
    slot: u8,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    frame: u64,
    target: u32,
    success: bool,
}

struct Engine {
    target: u32,
    rule: SkillRule,
    builder: CalibratedSlot,
    finisher: Option<CalibratedSlot>,
    last: Option<(u64, u64, u64)>,
    pending: Option<(Proposal, u64)>,
    cycle: Cycle,
    valid_hud_frames: u8,
    closed: bool,
    observation_only: bool,
}

enum Cycle {
    Armed,
    WaitBlocked,
    WaitReady,
}

impl Engine {
    fn new(target: u32, builder: CalibratedSlot, finisher: Option<CalibratedSlot>) -> Result<Self> {
        ensure!(target != 0, "需要已选中目标的会话内编号");
        ensure!(
            finisher
                .as_ref()
                .is_none_or(|slot| slot.config.slot != builder.config.slot),
            "攒点与终结技需要不同槽位"
        );
        Ok(Self {
            target,
            rule: SkillRule::builtin()?,
            builder,
            finisher,
            last: None,
            pending: None,
            cycle: Cycle::Armed,
            valid_hud_frames: 0,
            closed: false,
            observation_only: false,
        })
    }

    fn for_recording(mut self) -> Self {
        self.observation_only = true;
        self
    }

    fn step(
        &mut self,
        seq: u64,
        captured: u64,
        delivered: u64,
        evidence: Evidence,
        frame: &RgbaImage,
        receipt: Option<Receipt>,
    ) -> Option<Proposal> {
        if !evidence.approved || evidence.target != Some(self.target) {
            self.closed = true;
        }
        if self.closed
            || seq == 0
            || delivered < captured
            || self
                .last
                .is_some_and(|(old_seq, old_capture, old_delivery)| {
                    seq <= old_seq || captured <= old_capture || delivered < old_delivery
                })
        {
            return None;
        }
        if self
            .last
            .is_some_and(|(_, old, _)| captured - old > MAX_GAP_MS)
        {
            self.valid_hud_frames = 0;
        }
        self.last = Some((seq, captured, delivered));
        if delivered - captured > MAX_AGE_MS {
            self.valid_hud_frames = 0;
            return None;
        }
        let builder = self.builder.readiness(frame);
        if let Some((proposal, submitted)) = self.pending {
            if delivered - submitted > RECEIPT_TIMEOUT_MS {
                self.closed = true;
                return None;
            }
            if !receipt.is_some_and(|r| {
                r.frame == proposal.frame && r.target == proposal.target && captured > submitted
            }) {
                return None;
            }
            self.pending = None;
            // The first-pass policy has no recovery for a rejected cast.
            if !receipt.is_some_and(|r| r.success) {
                self.closed = true;
                return None;
            }
            self.cycle = if builder == Readiness::Blocked {
                Cycle::WaitReady
            } else {
                Cycle::WaitBlocked
            };
            return None;
        }
        self.cycle = match (&self.cycle, builder) {
            (Cycle::WaitBlocked, Readiness::Blocked) => Cycle::WaitReady,
            (Cycle::WaitReady, Readiness::Ready) | (Cycle::Armed, _) => Cycle::Armed,
            _ => return None,
        };
        let energy = hud::rogue_energy(frame);
        let target_health = hud::target_health(frame);
        if !evidence.single_hostile
            || !evidence.in_range
            || !evidence.facing
            || !evidence.idle
            || !matches!(target_health, Some(1..=100))
            || energy.is_none()
        {
            self.valid_hud_frames = 0;
            return None;
        }
        // Two distinct frames for continuity; re-evaluate slot and energy
        // on the latest frame. Readiness from a prior frame is never reused.
        self.valid_hud_frames = (self.valid_hud_frames + 1).min(2);
        if self.valid_hud_frames < 2 {
            return None;
        }
        let energy = energy?;
        let finisher = self.finisher.as_ref().filter(|slot| {
            evidence
                .combo_points
                .is_some_and(|points| (self.rule.finisher_min_combo..=5).contains(&points))
                && energy >= slot.config.energy
                && slot.readiness(frame) == Readiness::Ready
        });
        let (kind, slot) = if let Some(slot) = finisher {
            (Kind::Finisher, slot)
        } else if energy >= self.builder.config.energy && builder == Readiness::Ready {
            (Kind::Builder, &self.builder)
        } else {
            return None;
        };
        let proposal = Proposal {
            frame: seq,
            target: self.target,
            kind,
            slot: slot.config.slot,
        };
        if self.observation_only {
            self.cycle = Cycle::WaitBlocked;
        } else {
            self.pending = Some((proposal, delivered));
        }
        Some(proposal)
    }
}
