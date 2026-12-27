use super::Observation;
use crate::{
    assistant::pilot::{Action, DialogButton},
    orders::goal::Stage,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Dispatched,
    Verified,
    Failed,
    Uncertain,
    Blocked,
}

#[derive(Clone, Debug, Serialize)]
pub struct Outcome {
    pub action_id: u64,
    pub action: &'static str,
    pub status: Status,
    pub evidence: String,
    pub retryable: bool,
}

impl Outcome {
    pub fn terminal_error(&self) -> bool {
        self.status == Status::Blocked || (self.status == Status::Failed && !self.retryable)
    }

    fn new(id: u64, action: &'static str, status: Status, evidence: impl Into<String>) -> Self {
        Self {
            action_id: id,
            action,
            status,
            evidence: evidence.into(),
            retryable: false,
        }
    }
}

#[derive(Default)]
pub(super) struct Verifier {
    pub sample: Option<Observation>,
    pub result: Option<Outcome>,
    pub completed: Option<String>,
    pub hand_in: Option<String>,
    pub boarded: bool,
    pub flew: bool,
    pub kills: u32,
    pub wanted: Option<u32>,
    pub total_goal: bool,
    pub last: Option<Action>,
    pub action_id: u64,
    before: Option<Observation>,
    attack_target: Option<String>,
    pub(super) named_target: Option<String>,
    attack_id: u64,
    attack_kind: Option<&'static str>,
    saw_live_attack_target: bool,
    // Never add a delayed progress update to the banner for the same kill.
    counter_base: Option<super::Counter>,
    banners: u32,
    zero_bars: u32,
    stable_zone: u8,
    // A repeated kill banner or tracker count may be sampled many times.
    pending_kill: bool,
    recoveries: u8,
}

fn compact(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| {
            if c == '：' {
                ':'
            } else {
                c.to_ascii_lowercase()
            }
        })
        .collect()
}

pub(super) fn same(a: &str, b: &str) -> bool {
    !a.trim().is_empty() && compact(a) == compact(b)
}

fn quantity(text: &str) -> Option<u32> {
    let s = compact(text);
    if [
        "几只", "一些", "一直", "持续", "直到", "若干", "一群", "所有", "全部", "刷完",
    ]
    .iter()
    .any(|w| s.contains(w))
    {
        return None;
    }
    let digits = "零一二三四五六七八九";
    let value = |c: char| {
        if c == '两' {
            Some(2)
        } else {
            digits.chars().position(|x| x == c).map(|n| n as u32)
        }
    };
    for (i, c) in s.char_indices() {
        if !matches!(c, '只' | '个' | '头' | '名') {
            continue;
        }
        let n = &s[..i];
        let raw = n
            .rsplit(|c: char| !c.is_ascii_digit() && c != '十' && value(c).is_none())
            .next()?;
        if raw.is_empty() {
            continue;
        }
        let x = match raw.parse::<u32>() {
            Ok(v) => v,
            Err(_) => match raw.chars().collect::<Vec<_>>().as_slice() {
                ['十'] => 10,
                ['十', b] => 10 + value(*b)?,
                [a, '十'] => value(*a)? * 10,
                [a, '十', b] => value(*a)? * 10 + value(*b)?,
                [a] => value(*a)?,
                _ => return None,
            },
        };
        return (1..=1000).contains(&x).then_some(x);
    }
    if s.chars().any(|c| c.is_ascii_digit()) {
        None
    } else {
        Some(1)
    }
}

// Extract only a named opponent. A generic hunt still needs a resolved
// current target to correlate tracker increments with our own actions.
fn opponent(clause: &str) -> Option<String> {
    let s = compact(clause);
    let mut rest = [
        "击杀", "击败", "消灭", "打死", "打掉", "杀死", "杀掉", "杀", "打", "刷", "清",
    ]
    .iter()
    .find_map(|v| s.split_once(v).map(|(_, tail)| tail))?;
    if let Some((_, tail)) = rest.split_once(['只', '头', '名', '个']) {
        rest = tail;
    }
    for prefix in ["附近的", "周围的", "附近", "周围", "任务要求的", "指定的"] {
        rest = rest.strip_prefix(prefix).unwrap_or(rest);
    }
    let name = rest.trim_matches(['「', '」', '《', '》', '“', '”', '吧', '啊', '啦', '呀']);
    // Correct only complete, known speech transcriptions.
    // HUD labels and kill receipts still have to use the canonical name.
    let name = match name {
        "长鸭奔跑疹" => "长牙奔跑者",
        "曾氏战士" => "憎世战士",
        _ => name,
    };
    if matches!(
        name,
        "" | "怪" | "任务怪" | "怪物" | "敌人" | "怪兽" | "野兽" | "小怪" | "附近的怪" | "几只怪"
    ) {
        None
    } else {
        Some(name.into())
    }
}

// Named members of the Hatecrest naga family in Feralas (NPC 5331–5337).
pub const HATECREST: &[&str] = &[
    "憎世战士",
    "憎世御浪者",
    "憎世毒蛇守卫",
    "憎世侍从",
    "憎世尖啸者",
    "憎世巫师",
    "憎世海妖",
];

fn navigation_goal(clause: &str) -> Option<String> {
    let text = compact(clause);
    let destination = [
        "前往",
        "走到",
        "跑到",
        "导航到",
        "带我去",
        "带我到",
        "走向",
        "跑向",
        "绕到",
        "移动到",
        "移动至",
        "靠近",
        "走近",
        "前进到",
    ]
    .iter()
    .find_map(|v| text.split_once(v).map(|(_, tail)| tail))?;
    let name = destination.trim_matches(['「', '」', '《', '》', '“', '”', '吧', '啊']);
    if name.chars().count() < 2
        || [
            "不要", "别", "但是", "但", "或者", "避开", "而非", "不是", "然后",
        ]
        .iter()
        .any(|w| text.contains(w))
    {
        return None;
    }
    Some(name.to_owned())
}

impl Verifier {
    pub fn new(clause: &str, id: u64) -> Self {
        Self {
            wanted: quantity(clause),
            total_goal: ["总计", "累计", "总共", "达到", "共计", "计数到", "杀到"]
                .iter()
                .any(|w| clause.contains(w)),
            named_target: opponent(clause),
            action_id: id,
            ..Self::default()
        }
    }

    pub fn dispatch(&mut self, action: &Action) {
        use Action::*;
        match action {
            Wait | Stop { .. } | Done { .. } | FlightReady | Airborne => return,
            Dialog {
                title,
                button: DialogButton::Complete,
            } => self.hand_in = Some(title.clone()),
            Flight { .. } => self.boarded = true,
            Attack | Cast { .. } => {
                self.pending_kill = true;
                self.attack_id = self.action_id + 1;
                self.attack_kind = Some(action.name());
                let selected = self.sample.as_ref().and_then(|o| o.target.clone());
                self.saw_live_attack_target &= self.attack_target == selected;
                self.attack_target = selected;
                self.saw_live_attack_target |= self.attack_target.is_some()
                    && self.sample.as_ref().is_some_and(|sample| {
                        matches!(sample.target_health_percent, Some(1..=100))
                    });
                if self.counter_base.is_none()
                    && let Some(s) = &self.sample
                {
                    self.counter_base = s
                        .tracker
                        .iter()
                        .find(|row| self.relevant(&row.name))
                        .cloned();
                }
            }
            _ => {}
        }
        self.action_id += 1;
        self.before = self.sample.clone();
        self.last = Some(action.clone());
        self.result = Some(Outcome::new(
            self.action_id,
            action.name(),
            Status::Dispatched,
            "已发送，等待新观测",
        ));
    }

    fn report(&mut self, status: Status, text: impl Into<String>) {
        let name = self.last.as_ref().map_or("observe", Action::name);
        self.result = Some(Outcome::new(self.action_id, name, status, text));
    }

    pub(super) fn finish(&mut self, evidence: String) {
        self.report(Status::Verified, evidence.clone());
        self.completed = Some(evidence);
    }

    pub fn observe(&mut self, stage: &Stage, clause: &str, now: Observation) {
        if now.seq == 0 || self.sample.as_ref().is_some_and(|s| s.seq >= now.seq) {
            return;
        }
        let old = self.sample.replace(now.clone());
        if self.completed.is_some() || self.result.as_ref().is_some_and(Outcome::terminal_error) {
            return;
        }
        if now.dead == Some(true) && !matches!(stage, Stage::Corpse) {
            self.report(Status::Blocked, "已识别死亡提示，停止当前操作并交还玩家");
            return;
        }
        if now.reward_choice && (matches!(stage, Stage::TurnIn) || now.dialog.is_some()) {
            self.report(Status::Blocked, "出现可选奖励，交还玩家");
            return;
        }
        if self.result.as_ref().is_some_and(|r| r.retryable) {
            return;
        }
        if self.last.is_some()
            && let Some(err) = &now.error
            && self.before.as_ref().and_then(|s| s.error.as_ref()) != Some(err)
            && !self.waiting_for_empty_target_bar()
            && !(matches!(stage, Stage::Hunt)
                && matches!(self.last, Some(Action::Cast { .. } | Action::Attack))
                && matches!(
                    err.as_str(),
                    "法力值不足" | "能量不足" | "怒气不足" | "技能还没有准备好"
                ))
        {
            let recoverable = matches!(stage, Stage::Hunt)
                && matches!(self.last, Some(Action::Cast { .. } | Action::Attack))
                && matches!(
                    err.as_str(),
                    "距离太远"
                        | "超出射程"
                        | "你距离目标太远了"
                        | "你必须面对目标"
                        | "目标不在视野中"
                )
                && self.recoveries < 2;
            self.report(Status::Failed, format!("游戏提示：{err}"));
            if recoverable {
                self.recoveries += 1;
                self.pending_kill = false;
                let r = self.result.as_mut().expect("just reported");
                r.retryable = true;
                r.evidence
                    .push_str("。先核对目标并调整位置或朝向，禁止直接重放攻击。");
            }
            return;
        }
        if let Some(title) = &self.hand_in {
            if now
                .quest_completed
                .as_ref()
                .is_some_and(|name| same(name, title))
                && !self
                    .before
                    .as_ref()
                    .and_then(|s| s.quest_completed.as_ref())
                    .is_some_and(|name| same(name, title))
            {
                self.finish(format!("已看到同名任务交付提示「{title}」"));
            } else {
                self.report(Status::Uncertain, "未见同名交付提示，禁止重复点击");
            }
            return;
        }
        if matches!(stage, Stage::Hunt)
            && self.total_goal
            && let (Some(wanted), Some(name)) = (self.wanted, self.named_target.as_ref())
            && let Some(row) = now
                .tracker
                .iter()
                .find(|r| same(&r.name, name) && r.current >= wanted)
            && old
                .as_ref()
                .is_some_and(|s| s.tracker.iter().any(|r| r == row))
        {
            self.finish(format!(
                "已连续核实「{}」总进度 {}/{}",
                row.name, row.current, row.total
            ));
            return;
        }
        match stage {
            Stage::Corpse if now.resurrect => {
                self.finish("已出现可复活提示，请玩家自行确认复活".into());
                return;
            }
            Stage::Flight {
                destination: Some(station),
            } if self.boarded => {
                if now.airborne == Some(true) {
                    self.flew = true;
                }
                if self.flew
                    && now.airborne == Some(false)
                    && now.zone.as_ref().is_some_and(|z| same(z, station))
                {
                    self.finish(format!("已观察到起飞并在「{station}」落地"));
                } else {
                    self.report(
                        Status::Uncertain,
                        if self.flew {
                            "已起飞，等待目的站落地证据"
                        } else {
                            "等待起飞证据，禁止重复购票"
                        },
                    );
                }
                return;
            }
            Stage::Hunt if self.pending_kill => {
                self.hunt(&now, old.as_ref());
                if self.completed.is_some() || !self.pending_kill {
                    return;
                }
            }
            Stage::Navigate => {
                if let Some(zone) = now
                    .zone
                    .as_deref()
                    .filter(|z| navigation_goal(clause).is_some_and(|name| same(z, &name)))
                {
                    self.stable_zone = if old.as_ref().and_then(|s| s.zone.as_deref()) == Some(zone)
                    {
                        self.stable_zone.saturating_add(1)
                    } else {
                        1
                    };
                    if self.stable_zone >= 2 {
                        self.finish(format!("两次新观测均显示目的地「{zone}」"));
                        return;
                    }
                } else {
                    self.stable_zone = 0;
                }
            }
            _ => {}
        }
        let Some(last) = &self.last else { return };
        if self
            .result
            .as_ref()
            .is_some_and(|r| r.status == Status::Verified)
        {
            return;
        }
        let changed = match last {
            Action::Target | Action::Point { .. } => {
                now.target.is_some()
                    && now.target != self.before.as_ref().and_then(|s| s.target.clone())
            }
            Action::Interact | Action::Npc { .. } => {
                now.dialog.is_some()
                    && now.dialog != self.before.as_ref().and_then(|s| s.dialog.clone())
            }
            Action::Dialog {
                button: DialogButton::Quest,
                title,
            } => {
                now.dialog.as_ref().is_some_and(|s| same(s, title))
                    && now.dialog != self.before.as_ref().and_then(|s| s.dialog.clone())
            }
            _ => false,
        };
        if changed {
            self.report(Status::Verified, "已观察到目标或对话面板改变");
        } else {
            self.report(Status::Uncertain, "未取得独立结果证据，按新画面核对");
        }
    }

    pub fn pending_zone(&self) -> bool {
        self.stable_zone == 1
            && self.completed.is_none()
            && !self.result.as_ref().is_some_and(Outcome::terminal_error)
    }

    pub fn awaiting_total(&self) -> bool {
        self.total_goal
            && self.wanted.is_some_and(|wanted| {
                self.sample.as_ref().is_some_and(|s| {
                    s.tracker.iter().any(|r| {
                        r.current >= wanted
                            && self.named_target.as_ref().is_some_and(|t| same(&r.name, t))
                    })
                })
            })
    }

    pub fn conflicts(&self, target: &str) -> bool {
        self.named_target.as_ref().is_some_and(|name| {
            !same(name, target)
                && !self
                    .related_hunt_targets()
                    .iter()
                    .any(|other| same(other, target))
        })
    }

    pub(super) fn related_hunt_targets(&self) -> &'static [&'static str] {
        if !self.total_goal
            && self.wanted == Some(1)
            && self
                .named_target
                .as_deref()
                .is_some_and(|name| HATECREST.contains(&name))
        {
            HATECREST
        } else {
            &[]
        }
    }

    pub(super) fn waiting_for_empty_target_bar(&self) -> bool {
        self.pending_kill
            && self.saw_live_attack_target
            && self.sample.as_ref().is_some_and(|sample| {
                sample.target == self.attack_target && sample.target_health_percent == Some(0)
            })
    }

    fn relevant(&self, name: &str) -> bool {
        if self.conflicts(name) {
            return false;
        }
        self.attack_target
            .as_ref()
            .map_or(self.named_target.is_some(), |s| same(s, name))
    }

    fn hunt(&mut self, now: &Observation, old: Option<&Observation>) {
        self.saw_live_attack_target &= now.target == self.attack_target;
        let mut observed = self.kills;
        if let Some(base) = &self.counter_base
            && self.relevant(&base.name)
            && let Some(current) = now
                .tracker
                .iter()
                .find(|r| same(&r.name, &base.name) && r.total == base.total)
        {
            observed = observed.max(current.current.saturating_sub(base.current));
        }
        if let Some(name) = now.kill.as_ref().filter(|s| self.relevant(s))
            && !old
                .and_then(|s| s.kill.as_ref())
                .is_some_and(|prev| same(prev, name))
            && !self
                .before
                .as_ref()
                .and_then(|s| s.kill.as_ref())
                .is_some_and(|prev| same(prev, name))
        {
            self.banners += 1;
            observed = observed.max(self.banners);
        }
        // Two independent readings of the same continuously selected bar
        // reaching zero can corroborate a kill even if no toast is shown.
        if self.saw_live_attack_target
            && now.target_health_percent == Some(0)
            && now.target.as_deref().is_some_and(|name| {
                self.attack_target
                    .as_deref()
                    .is_some_and(|target| same(name, target))
                    && self.relevant(name)
                    && old.is_some_and(|prev| {
                        prev.target_health_percent == Some(0)
                            && prev
                                .target
                                .as_deref()
                                .is_some_and(|target| same(name, target))
                    })
            })
        {
            self.saw_live_attack_target = false;
            self.zero_bars += 1;
            observed = observed.max(self.zero_bars);
        }
        if observed > self.kills {
            self.kills = observed;
            self.saw_live_attack_target = false;
            self.pending_kill = false;
            let line = if let Some(name) = self
                .attack_target
                .as_ref()
                .filter(|name| !self.related_hunt_targets().is_empty() && self.relevant(name))
            {
                format!("本阶段已核实击杀「{name}」")
            } else {
                format!("本阶段已核实新增击杀 {} 只", self.kills)
            };
            self.result = Some(Outcome::new(
                self.attack_id,
                self.attack_kind.unwrap_or("attack"),
                Status::Verified,
                line.clone(),
            ));
            if !self.total_goal && self.wanted.is_some_and(|n| self.kills >= n) {
                self.completed = Some(line);
            }
        }
    }
}
