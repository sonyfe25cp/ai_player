//! The player's words determine the stages. Only successful input dispatches
//! change their action history. A fresh observation must confirm each outcome.
use super::{
    Observation, Outcome, skills,
    verify::{Verifier, same},
};
use crate::{
    assistant::pilot::{Action, DialogButton},
    orders::goal::{self, Stage},
};

fn any(text: &str, words: &str) -> bool {
    words.split_whitespace().any(|w| text.contains(w))
}

// Only a deterministic title from the current clause or a locally
// corroborated first selection can bind subsequent quest buttons.
fn requested_title(clause: &str) -> Option<&str> {
    for (l, r) in [('「', '」'), ('《', '》'), ('“', '”'), ('"', '"')] {
        if let Some((_, tail)) = clause.split_once(l) {
            return Some(tail.split_once(r).map_or("", |(title, _)| title));
        }
    }
    for verb in [
        "交付任务",
        "提交任务",
        "交一下任务",
        "交任务",
        "交掉任务",
        "缴任务",
    ] {
        if let Some((_, tail)) = clause.split_once(verb) {
            let title = tail.trim_matches([' ', ':', '：', '吧', '啊', '了', '呀']);
            return (!title.is_empty()).then_some(title);
        }
    }
    None
}

fn restricted_fare(words: &str) -> bool {
    any(
        words,
        "免费 只看 先别飞 不要起飞 不坐 不乘 不飞 预算 不能超过 最多 不超过 上限 不得超过",
    ) || [
        "别",
        "不要",
        "不",
        "不许",
        "禁止",
        "不能",
        "不准",
        "不可以",
        "不可",
        "不允许",
        "不得",
    ]
    .iter()
    .any(|prefix| {
        ["花", "扣", "买", "付", "消费", "支付", "用钱", "用金币"]
            .iter()
            .any(|v| words.contains(&format!("{prefix}{v}")))
    }) || words
        .chars()
        .any(|c| c.is_ascii_digit() || "一二三四五六七八九十百两".contains(c))
        && any(words, "金 银 铜 钱 币")
}

pub struct Plan {
    stages: Vec<Stage>,
    index: usize,
    last_seq: u64,
    verifier: Verifier,
    clauses: Vec<String>,
    title: Option<String>,
    flight_map: bool,
    no_fare: bool,
}

impl Plan {
    pub fn new(text: &str) -> Self {
        let (mut stages, mut clauses): (Vec<_>, Vec<_>) =
            goal::scoped_plan(text).into_iter().unzip();
        if stages.is_empty() {
            stages.push(Stage::Other);
            clauses.push(text.to_owned());
        }
        let words: String = text.chars().filter(|c| !c.is_whitespace()).collect();
        let no_fare = restricted_fare(&words);
        Self {
            stages,
            index: 0,
            last_seq: 0,
            verifier: Verifier::new(&clauses[0], 0),
            clauses,
            title: None,
            flight_map: false,
            no_fare,
        }
    }

    pub fn current(&self) -> &Stage {
        &self.stages[self.index]
    }

    pub fn turning_in(&self) -> bool {
        matches!(self.current(), Stage::TurnIn)
    }

    pub fn needs_destination(&self) -> bool {
        matches!(self.current(), Stage::Flight { destination: None })
    }

    pub fn paused(&self) -> bool {
        self.flight_map && self.needs_destination()
    }

    pub fn set_destination(&mut self, name: String) {
        if self.needs_destination() {
            self.stages[self.index] = Stage::Flight {
                destination: Some(name),
            };
        }
    }

    pub fn label(&self) -> String {
        let name = match self.current() {
            Stage::Hunt => "附近杀怪",
            Stage::TurnIn => "交任务",
            Stage::Flight { .. } => "坐飞机",
            Stage::Corpse => "跑尸",
            Stage::Navigate => "寻路",
            Stage::Other => "执行目标",
        };
        if self.stages.len() == 1 {
            name.into()
        } else {
            format!("{}/{} {name}", self.index + 1, self.stages.len())
        }
    }

    pub fn briefing(&self) -> String {
        let path = match self.current() {
            Stage::Hunt => "选附近的敌对怪物 → 靠近 → 战斗 → 核实击杀",
            Stage::TurnIn => "核对可交任务 → 找交付人 → 对话交付 → 确认结果",
            Stage::Flight { .. } if self.no_fare => "找飞行管理员 → 查看航线后停下，不购买航程",
            Stage::Flight { destination: None } => {
                "先找飞行管理员，打开航线图后等你说站名。搭乘会花费游戏币。"
            }
            Stage::Flight {
                destination: Some(station),
            } => {
                return format!(
                    "{} · 找飞行管理员 → 核对「{station}」→ 搭乘并等待落地（需游戏币）",
                    self.label()
                );
            }
            Stage::Corpse => "核对尸体标记 → 调整方向 → 靠近至可复活",
            Stage::Navigate => "定位目的地 → 沿路前进 → 核对到达位置",
            Stage::Other => "正在根据画面执行。",
        };
        format!("{} · {path}", self.label())
    }

    pub fn guidance(&self, class: Option<&str>) -> String {
        self.guidance_with(class, &skills::Selection::default())
    }

    /// User documents supply strategy only. Plan sequencing, stage restrictions
    /// and evidence gates are shared with the built-in catalog.
    pub fn guidance_with(&self, class: Option<&str>, selection: &skills::Selection) -> String {
        let mut text = format!(
            "{}\n{}",
            self.briefing(),
            selection.guidance(self.current(), class)
        );
        if self.no_fare && matches!(self.current(), Stage::Flight { .. }) {
            text.push_str("\n仅查看航线图，禁止选站、付款。");
        }
        if let Some(title) = &self.title {
            text.push_str(&format!("\n锁定任务标题「{title}」。"));
        }
        if matches!(self.current(), Stage::Hunt) {
            text.push_str(&format!(
                "\n本机已确认新增击杀{}，{}目标数量{}。",
                self.verifier.kills,
                if self.verifier.total_goal {
                    "任务累计"
                } else {
                    "本次新增"
                },
                self.verifier
                    .wanted
                    .map_or_else(|| "需核对原话".to_owned(), |n| n.to_string())
            ));
        }
        text
    }

    pub fn observation(&self) -> Option<&Observation> {
        self.verifier.sample.as_ref()
    }
    pub fn result(&self) -> Option<&Outcome> {
        self.verifier.result.as_ref()
    }
    pub fn confirmed(&self) -> Option<&str> {
        self.verifier.completed.as_deref()
    }
    pub fn awaiting_hand_in(&self) -> bool {
        self.verifier.hand_in.is_some() && self.confirmed().is_none()
    }
    pub fn observe(&mut self, sample: Observation) {
        if sample.seq <= self.last_seq || sample.validate().is_err() {
            return;
        }
        self.last_seq = sample.seq;
        self.verifier
            .observe(&self.stages[self.index], &self.clauses[self.index], sample);
    }

    pub fn allowed_actions(&self) -> Vec<&'static str> {
        let mut actions = vec!["stop"];
        if self.result().is_some_and(Outcome::terminal_error) {
            return actions;
        }
        if self.confirmed().is_some() {
            actions.push("done");
            return actions;
        }
        actions.push("wait");
        if self.result().is_some_and(|r| r.retryable) {
            actions.extend(["move", "target"]);
            return actions;
        }
        if self.awaiting_hand_in()
            || (matches!(self.current(), Stage::Hunt) && self.verifier.awaiting_total())
        {
            return actions;
        }
        if self.verifier.boarded {
            actions.push("airborne");
            return actions;
        }
        if self.flight_map {
            if !self.no_fare && !self.needs_destination() {
                actions.push("flight");
            }
            return actions;
        }
        actions.extend(["move", "jump", "map", "journal"]);
        match self.current() {
            Stage::TurnIn => actions.extend(["dialog", "npc", "interact"]),
            Stage::Flight { destination } => {
                actions.extend(["npc", "interact", "flight_service"]);
                if !self.no_fare {
                    actions.push(if destination.is_some() {
                        "flight"
                    } else {
                        "flight_ready"
                    });
                }
            }
            Stage::Hunt => {
                actions.extend(["target", "point"]);
                if !self
                    .observation()
                    .and_then(|s| s.target.as_deref())
                    .is_some_and(|t| self.verifier.conflicts(t))
                {
                    actions.extend(["attack", "cast"]);
                }
            }
            Stage::Other => {
                let clause = &self.clauses[self.index];
                let task = any(clause, "护送 委托")
                    || (any(clause, "完成 做完 解决") && clause.contains("任务"));
                if task
                    || any(
                        clause,
                        "攻击 战斗 施法 施放 释放 使用 治疗 加血 击杀 杀怪 选中 切换目标",
                    )
                {
                    actions.extend(["target", "point", "attack", "cast"]);
                }
                if task
                    || any(
                        clause,
                        "互动 交谈 交互 对话 寻找 找 采集 拾取 收集 接取 接任务",
                    )
                {
                    actions.push("interact");
                }
                if any(clause, "接任务 接取 接受任务") && !any(clause, "不接 不要接 别接 禁止接")
                {
                    actions.push("dialog");
                }
                actions.push("done");
            }
            Stage::Corpse => {}
            Stage::Navigate => actions.push("done"),
        }
        actions
    }

    pub fn validate(&self, action: &Action) -> Result<(), &'static str> {
        use Action::*;
        if !self.allowed_actions().contains(&action.name()) {
            return Err(match action {
                Done { .. } => "缺少本阶段的完成证据，已停止后续操作。",
                Flight { .. } | FlightReady if self.no_fare => "按你的要求停在航线图，不购买航程。",
                _ if self.awaiting_hand_in() => "已点完成，禁止重复交付。",
                _ if self.verifier.boarded => "已点击航点，禁止重复操作。",
                _ => "当前阶段或观察结果不允许该动作。",
            });
        }
        match action {
            Flight { destination, .. } if !matches!(self.current(),Stage::Flight{destination:Some(name)} if name==destination) =>
            {
                return Err("航点与玩家指定的站名不符，未点击。");
            }
            Point { x, y } | Npc { x, y }
                if !(120..=820).contains(x) || !(180..=760).contains(y) =>
            {
                return Err("场景目标超出允许范围。");
            }
            Dialog { title, button } => {
                if self
                    .observation()
                    .and_then(|s| s.dialog.as_deref())
                    .is_some_and(|name| !same(name, title))
                {
                    return Err("当前面板与提议任务的标题不匹配。");
                }
                if self.turning_in() && *button == DialogButton::Accept {
                    return Err("交付阶段禁止接取新任务。");
                }
                if self.title.as_ref().is_some_and(|s| !same(s, title)) {
                    return Err("对话中的任务标题与本次任务不一致。");
                }
                let clause = &self.clauses[self.index];
                if self.turning_in() && requested_title(clause).is_some_and(|s| !same(s, title)) {
                    return Err("任务标题与玩家指定的任务不一致。");
                }
                if matches!(self.current(), Stage::Other)
                    && !matches!(button, DialogButton::Quest | DialogButton::Accept)
                {
                    return Err("当前委托没有授权交付任务。");
                }
                if self.observation().is_some_and(|s| s.reward_choice) {
                    return Err("需要玩家自行选择任务奖励。");
                }
            }
            _ => {}
        }
        if matches!(
            action,
            Interact | FlightService | Npc { .. } | Dialog { .. }
        ) && self.verifier.last.as_ref() == Some(action)
        {
            return Err("上次互动未见进展，已阻止重复点击。");
        }
        Ok(())
    }

    /// Call only after the OS accepts the action. Wait never resets evidence.
    pub fn record(&mut self, action: &Action) {
        if let Action::Dialog { title, .. } = action
            && self.turning_in()
        {
            self.title = Some(title.clone());
        }
        if matches!(action, Action::FlightReady) {
            self.flight_map = true;
        }
        self.verifier.dispatch(action);
    }

    pub fn advance(&mut self) -> bool {
        if self.index + 1 == self.stages.len()
            || self.confirmed().is_none()
            || matches!(self.current(), Stage::Corpse)
        {
            return false;
        }
        self.index += 1;
        self.flight_map = false;
        self.title = None;
        self.verifier = Verifier::new(&self.clauses[self.index], self.verifier.action_id);
        true
    }
}
