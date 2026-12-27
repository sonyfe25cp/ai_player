//! The player's words determine the stages. Only successful input dispatches
//! change their action history. A fresh observation must confirm each outcome.
use super::{
    Observation, Outcome, skills,
    verify::{Verifier, same},
};
use crate::{
    assistant::pilot::{Action, DialogButton, valid_waypoint},
    orders::goal::{self, ScopedStage, Stage},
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
    stages: Vec<ScopedStage>,
    index: usize,
    last_seq: u64,
    last_master_seq: u64,
    verifier: Verifier,
    title: Option<String>,
    flight_map: bool,
    no_fare: bool,
}

impl Plan {
    pub fn new(text: &str) -> Self {
        let mut stages = goal::scoped_plan(text);
        if stages.is_empty() {
            stages.push(ScopedStage::new(Stage::Other, text));
        }
        let words: String = text.chars().filter(|c| !c.is_whitespace()).collect();
        let no_fare = restricted_fare(&words);
        Self {
            verifier: Verifier::new(&stages[0].clause, 0),
            stages,
            index: 0,
            last_seq: 0,
            last_master_seq: 0,
            title: None,
            flight_map: false,
            no_fare,
        }
    }

    pub fn current(&self) -> &Stage {
        &self.stages[self.index].stage
    }

    pub fn turning_in(&self) -> bool {
        matches!(self.current(), Stage::TurnIn)
    }

    pub fn hunt_target(&self) -> Option<&str> {
        if matches!(self.current(), Stage::Hunt) {
            self.verifier.named_target.as_deref()
        } else {
            None
        }
    }

    pub fn matches_hunt_target(&self, selected: &str) -> bool {
        self.hunt_target().is_some() && !self.verifier.conflicts(selected)
    }

    pub fn related_hunt_targets(&self) -> &'static [&'static str] {
        if self.hunt_target().is_some() {
            self.verifier.related_hunt_targets()
        } else {
            &[]
        }
    }

    pub fn needs_destination(&self) -> bool {
        !self.seeking_flight_master()
            && matches!(self.current(), Stage::Flight { destination: None })
    }

    pub fn seeking_flight_master(&self) -> bool {
        self.stages[self.index].seek_only
    }

    /// None means any locally verified flight master is acceptable.
    pub fn flight_master_role(&self) -> Option<&'static str> {
        self.stages[self.index]
            .master_role
            .filter(|role| *role != "飞行管理员")
    }

    /// Called only by the desktop after local title and frame checks. Its
    /// frame can coincide with the HUD sample, but cannot be from a prior
    /// stage or cause later HUD observations to be skipped.
    pub fn confirm_flight_master(&mut self, seq: u64) -> bool {
        if !self.seeking_flight_master()
            || seq <= self.last_master_seq
            || seq < self.last_seq
            || (seq == self.last_seq && self.observation().is_none())
            || self.confirmed().is_some()
            || self.result().is_some_and(Outcome::terminal_error)
        {
            return false;
        }
        let role = self.flight_master_role().unwrap_or("飞行管理员");
        self.last_master_seq = seq;
        self.verifier
            .finish(format!("已在画面中核实「{role}」称号，未进行互动"));
        true
    }

    pub fn paused(&self) -> bool {
        self.flight_map && self.needs_destination()
    }

    pub fn set_destination(&mut self, name: String) {
        if self.needs_destination() {
            self.stages[self.index].stage = Stage::Flight {
                destination: Some(name),
            };
        }
    }

    pub fn label(&self) -> String {
        let name = match self.current() {
            Stage::Hunt => "附近杀怪",
            Stage::TurnIn => "交任务",
            Stage::Flight { .. } if self.seeking_flight_master() => "寻找飞行管理员",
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
            Stage::Flight { .. } if self.seeking_flight_master() => {
                let role = self.flight_master_role().unwrap_or("飞行管理员");
                return format!(
                    "{} · 找到「{role}」称号后停下，不互动、不选站。",
                    self.label()
                );
            }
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
        if self.seeking_flight_master() {
            text.push_str("\n本阶段只寻人。先检查当前画面；若可见候选称号，请 wait 等待本机核实。只在必要时小幅调整朝向，禁止互动、打开面板、购票或自行报告完成。");
        } else if self.no_fare && matches!(self.current(), Stage::Flight { .. }) {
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
    /// Brake at the first matching zone, but wait for independent confirmation.
    pub fn arrival_pending(&self) -> bool {
        matches!(self.current(), Stage::Navigate) && self.verifier.pending_zone()
    }
    pub fn awaiting_hand_in(&self) -> bool {
        self.verifier.hand_in.is_some() && self.confirmed().is_none()
    }
    pub fn observe(&mut self, sample: Observation) {
        if sample.seq <= self.last_seq || sample.validate().is_err() {
            return;
        }
        self.last_seq = sample.seq;
        let step = &self.stages[self.index];
        self.verifier.observe(&step.stage, &step.clause, sample);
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
        if self.seeking_flight_master() {
            actions.push("move");
            return actions;
        }
        if self.result().is_some_and(|r| r.retryable) {
            actions.extend(["move", "target"]);
            return actions;
        }
        if self.awaiting_hand_in()
            || self.arrival_pending()
            || (matches!(self.current(), Stage::Hunt) && self.verifier.awaiting_total())
            || (self.hunt_target().is_some() && self.verifier.waiting_for_empty_target_bar())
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
        let ground_route = self.stages[self.index].forward_route
            || matches!(
                self.current(),
                Stage::Navigate
                    | Stage::Corpse
                    | Stage::TurnIn
                    | Stage::Flight { .. }
                    | Stage::Hunt
            );
        if ground_route
            && !self.observation().is_some_and(|s| {
                s.dialog.is_some() || s.reward_choice || s.airborne == Some(true) || s.resurrect
            })
        {
            actions.push("approach");
        }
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
                let clause = &self.stages[self.index].clause;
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
                Attack | Cast { .. }
                    if self.hunt_target().is_some()
                        && self
                            .observation()
                            .and_then(|s| s.target.as_deref())
                            .is_some_and(|name| self.verifier.conflicts(name)) =>
                {
                    "当前选中的目标与委托怪物名称不符，请重新选中目标。"
                }
                _ => "当前阶段或观察结果不允许该动作。",
            });
        }
        match action {
            Flight { destination, .. } if !matches!(self.current(),Stage::Flight{destination:Some(name)} if name==destination) =>
            {
                return Err("航点与玩家指定的站名不符，未点击。");
            }
            Approach { x, y } if !valid_waypoint(*x, *y) => {
                return Err("地面路标超出前方允许范围。");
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
                let clause = &self.stages[self.index].clause;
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
        self.verifier = Verifier::new(&self.stages[self.index].clause, self.verifier.action_id);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        game::Status,
        orders::{Order, parse},
    };

    #[test]
    fn a_search_uses_the_flight_skill_but_grants_no_interaction_or_fare() {
        for (text, role) in [
            ("找狮鹫管理员", Some("狮鹫管理员")),
            ("向后转，再去找狮鹫管理员", Some("狮鹫管理员")),
            ("转身找狮鹫管理员", Some("狮鹫管理员")),
            ("转身，然后找狮鹫管理员", Some("狮鹫管理员")),
            ("去找飞行管理员", None),
            ("找一下飞行师吧", None),
            ("请帮我去附近找狮鹫管理员。", Some("狮鹫管理员")),
            ("找附近的双足飞龙管理员", Some("双足飞龙管理员")),
            ("带我去狮鹫管理员那", Some("狮鹫管理员")),
            ("带我去狮鹫管理员那里，先别点", Some("狮鹫管理员")),
            ("帮我找施交管理员。", Some("狮鹫管理员")),
            ("先去找施救管理员，不要花钱", Some("狮鹫管理员")),
            ("只找狮鹫管理员", Some("狮鹫管理员")),
        ] {
            assert_eq!(parse(text), Some(Order::Goal), "{text}");
            let mut plan = Plan::new(text);
            assert_eq!(skills::id(plan.current()), "take-flight", "{text}");
            assert!(plan.seeking_flight_master(), "{text}");
            assert_eq!(plan.flight_master_role(), role);
            assert!(!plan.needs_destination());
            assert!(!plan.paused());
            plan.set_destination("湖畔镇".into());
            assert_eq!(plan.current(), &Stage::Flight { destination: None });
            assert_eq!(plan.allowed_actions(), ["stop", "wait", "move"]);
            for action in [
                Action::Done {
                    reason: "看到了".into(),
                },
                Action::Interact,
                Action::Approach { x: 500, y: 420 },
                Action::Npc { x: 420, y: 333 },
                Action::FlightService,
                Action::FlightReady,
                Action::Flight {
                    destination: "湖畔镇".into(),
                    x: 520,
                    y: 323,
                },
            ] {
                assert!(plan.validate(&action).is_err(), "{text} {action:?}");
            }
        }
    }

    #[test]
    fn only_an_explicit_trip_opens_the_route_workflow() {
        for text in [
            "去找狮鹫管理员坐飞机去湖畔镇",
            "先去找狮鹫管理员，然后飞到湖畔镇",
            "带我去狮鹫管理员那里再坐飞机去湖畔镇",
        ] {
            let mut plan = Plan::new(text);
            assert_eq!(
                plan.current(),
                &Stage::Flight {
                    destination: Some("湖畔镇".into())
                },
                "{text}"
            );
            assert_eq!(plan.flight_master_role(), Some("狮鹫管理员"));
            assert!(!plan.seeking_flight_master());
            assert!(plan.allowed_actions().contains(&"flight"));
            assert!(!plan.confirm_flight_master(1));
        }
        let mut plan = Plan::new("找狮鹫管理员，然后前往湖畔镇");
        assert!(plan.seeking_flight_master());
        assert!(plan.confirm_flight_master(1));
        assert!(plan.advance());
        assert_eq!(plan.current(), &Stage::Navigate);
        assert_eq!(plan.flight_master_role(), None);
        assert!(!plan.seeking_flight_master());
        assert!(!plan.allowed_actions().contains(&"flight"));
    }

    #[test]
    fn only_current_local_evidence_can_complete_a_search() {
        let goal = "去找狮鹫管理员";
        let mut plan = Plan::new(goal);
        let sample = |seq| Observation {
            seq,
            target: Some("狮鹫管理员".into()),
            ..Default::default()
        };
        plan.observe(sample(8));
        assert!(!plan.confirm_flight_master(0));
        assert!(!plan.confirm_flight_master(7));
        assert!(plan.confirmed().is_none());
        assert!(plan.confirm_flight_master(8));
        assert!(!plan.confirm_flight_master(9));
        assert!(plan.confirmed().unwrap().contains("狮鹫管理员"));
        assert_eq!(plan.result().unwrap().status, Status::Verified);
        assert_eq!(plan.allowed_actions(), ["stop", "done"]);

        let mut blocked = Plan::new(goal);
        blocked.observe(Observation {
            dead: Some(true),
            ..sample(1)
        });
        assert!(!blocked.confirm_flight_master(2));
        assert_eq!(blocked.result().unwrap().status, Status::Blocked);

        let mut mixed = Plan::new("找狮鹫管理员，然后去找双足飞龙管理员，再去交任务");
        mixed.observe(sample(8));
        assert!(mixed.confirm_flight_master(12));
        assert!(mixed.advance());
        assert!(!mixed.confirm_flight_master(8));
        assert_eq!(mixed.flight_master_role(), Some("双足飞龙管理员"));
        mixed.observe(sample(9));
        assert_eq!(mixed.observation().unwrap().seq, 9);
        assert!(!mixed.confirm_flight_master(12));
        assert!(mixed.confirm_flight_master(13));
    }
}
