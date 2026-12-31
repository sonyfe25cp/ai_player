//! Shared by the foreground controller, Pi and the offline CLI. This module
//! never owns a window, a model credential or an input handle.
pub mod combat_timing;
pub mod hud;
mod plan;
pub mod replay;
pub mod rogue_hud;
pub mod skills;
pub mod study;
mod verify;
use crate::assistant::pilot::Action;
pub use plan::Plan;
use serde::{Deserialize, Serialize};
pub use verify::{HATECREST, Outcome, Status};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Counter {
    pub name: String,
    pub current: u32,
    pub total: u32,
}

/// A single local sample. Missing OCR is unknown, never proof of removal.
#[derive(Clone, Default, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Observation {
    pub seq: u64,
    pub zone: Option<String>,
    pub target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_health_percent: Option<u8>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub target_engaged: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub player_in_combat: bool,
    pub player_level: Option<u8>,
    pub health_percent: Option<u8>,
    pub mana_percent: Option<u8>,
    pub dead: Option<bool>,
    pub class: Option<String>,
    pub tracker: Vec<Counter>,
    pub quest_completed: Option<String>,
    pub kill: Option<String>,
    pub resurrect: bool,
    pub airborne: Option<bool>,
    pub dialog: Option<String>,
    pub reward_choice: bool,
    pub error: Option<String>,
}

impl Action {
    pub fn name(&self) -> &'static str {
        use Action::*;
        match self {
            Move { .. } => "move",
            Approach { .. } => "approach",
            Target => "target",
            Attack => "attack",
            Cast { .. } => "cast",
            Interact => "interact",
            Npc { .. } => "npc",
            FlightService => "flight_service",
            FlightReady => "flight_ready",
            Flight { .. } => "flight",
            Airborne => "airborne",
            Jump => "jump",
            Map => "map",
            Journal => "journal",
            Dialog { .. } => "dialog",
            Point { .. } => "point",
            Wait => "wait",
            Done { .. } => "done",
            Stop { .. } => "stop",
        }
    }
}

/// No text from the screen, player, model or history is retained in these
/// counters. Hints are developer-authored and cannot broaden permissions.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Experience {
    pub verified: u32,
    pub failed: u32,
    pub uncertain: u32,
    pub blocked: u32,
    pub decisions: u32,
    pub elapsed_ms: u64,
    last_issue: Option<&'static str>,
}
impl Experience {
    pub fn record(
        &mut self,
        status: Status,
        decisions: u32,
        elapsed_ms: u64,
        result: Option<&Outcome>,
    ) {
        match status {
            Status::Verified => self.verified += 1,
            Status::Failed => self.failed += 1,
            Status::Blocked => self.blocked += 1,
            Status::Uncertain => self.uncertain += 1,
            Status::Dispatched => return,
        }
        self.last_issue = match (status, result) {
            (Status::Verified, _) => None,
            (Status::Blocked, Some(r)) if r.evidence.contains("可选奖励") => {
                Some("reward_choice")
            }
            (Status::Failed, Some(r)) if r.evidence.contains("足够的钱") => Some("fare"),
            (Status::Failed, Some(r)) if r.evidence.contains("背包已满") => Some("inventory"),
            (Status::Failed, Some(r))
                if r.evidence.contains("距离") || r.evidence.contains("射程") =>
            {
                Some("distance")
            }
            (Status::Uncertain, Some(r)) if r.action == "dialog" => Some("no_receipt"),
            (Status::Uncertain, Some(r)) if matches!(r.action, "move" | "approach") => Some("path"),
            _ => Some("unconfirmed"),
        };
        self.decisions += decisions;
        self.elapsed_ms += elapsed_ms;
    }

    pub fn hint(&self, stage: &crate::orders::goal::Stage) -> &'static str {
        use crate::orders::goal::Stage;
        // A successful subsequent run retires the temporary adjustment.
        match self.last_issue {
            None => return "",
            Some("reward_choice") => {
                return "前次需要选择奖励。先检查奖励栏，有可选项就交还玩家，不点击完成。";
            }
            Some("fare") => return "前次费用不足。核对当前余额和票价，无法确认足够时停下。",
            Some("inventory") => return "前次背包已满。先检查空间，不丢弃或出售物品。",
            Some("distance") => return "前次距离不足。先核对目标和射程，确认安全才小步接近。",
            Some("no_receipt") => {
                return "前次交付结果不明。先核对日志中是否仍有原任务，禁止盲目重交。";
            }
            Some("path") => return "前次移动未核实。先核对地图和朝向，用附近地标对照移动效果。",
            _ => {}
        }
        match stage {
            Stage::TurnIn => {
                "此前交付未能核实。先确认同名任务已可交，保留完整标题，点完成后等同名提示，切勿重交。"
            }
            Stage::Hunt => "此前击杀未核实。攻击前确认目标和同名计数基线，击杀后等计数刷新。",
            Stage::Flight { .. } => {
                "此前乘机未能核实。先确认航线和指定站点是否开放，搭乘后只观察起飞、落地和地名。"
            }
            Stage::Corpse => "此前未见复活提示。先核对灵魂状态和小地图方向，再小步接近。",
            Stage::Navigate => "此前路线未核实。选取近处地标逐段确认，避免重复走入同一障碍。",
            Stage::Other => "此前目标未能核实。先确认一个可验证的小步骤，不确定就停下。",
        }
    }
}

impl Observation {
    pub fn validate(&self) -> anyhow::Result<()> {
        use anyhow::ensure;
        let valid = |s: &str| {
            !s.trim().is_empty() && s.chars().count() <= 80 && !s.chars().any(char::is_control)
        };
        ensure!(
            self.seq > 0
                && self.tracker.len() <= 32
                && self.health_percent.is_none_or(|n| n <= 100)
                && self.target_health_percent.is_none_or(|n| n <= 100)
                && self.mana_percent.is_none_or(|n| n <= 100),
            "观测帧号、追踪项数量或生命法力百分比无效"
        );
        ensure!(
            [
                &self.zone,
                &self.target,
                &self.class,
                &self.quest_completed,
                &self.kill,
                &self.dialog,
                &self.error
            ]
            .into_iter()
            .flatten()
            .all(|s| valid(s)),
            "观测中的文字无效"
        );
        for (i, c) in self.tracker.iter().enumerate() {
            ensure!(
                valid(&c.name)
                    && c.total > 0
                    && c.current <= c.total
                    && !self.tracker[..i]
                        .iter()
                        .any(|p| verify::same(&p.name, &c.name)),
                "任务计数无效或同名冲突"
            );
        }
        Ok(())
    }
}
