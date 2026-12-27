//! Each player order has its own goal, rolling progress, action history and
//! outstanding request. No model worker receives an input capability.
mod approach;
mod plan;
use super::master_scan::Survey;

use anyhow::{Result, ensure};
use azeroth_companion::{
    assistant::{
        Settings,
        pilot::{self, Action, Decision, DialogButton},
    },
    game::{Experience, Observation, Status, skills},
    realtime::VideoFrame,
};
use image::RgbaImage;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

pub(super) struct Model {
    pub settings: Settings,
    pub http: bool,
    pub slots: String,
    pub spells: String,
    pub class: String,
    pub language: &'static str,
    pub skills: skills::Selection,
    pub interact: bool,
    pub attack: String,
    pub map: bool,
    pub journal: bool,
}

struct Pending {
    frame: Arc<VideoFrame>,
    size: (u32, u32),
    cancelled: Arc<AtomicBool>,
    rx: mpsc::Receiver<Result<Decision>>,
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

pub(super) struct Pilot {
    goal: String,
    plan: plan::Plan,
    previous: String,
    progress: String,
    pending: Option<Pending>,
    history: Vec<String>,
    requests: usize,
    stale: u8,
    rejected: u8,
    rejected_reason: Option<&'static str>,
    retry_after: Option<Instant>,
    unchanged: u8,
    previous_target_health: Option<u8>,
    last_combat_key: Option<(String, Instant)>,
    last_combat_select: Option<Instant>,
    opening_target: Option<String>,
    last: Option<Arc<VideoFrame>>,
    started: Instant,
    sample_after: Instant,
    last_sample: Option<Instant>,
    hunt_target_probe: bool,
    stage_start: Instant,
    stage_requests: usize,
    recovery: &'static str,
    approach_note: Option<&'static str>,
    observed_class: Option<String>,
    survey: Survey,
}

impl Model {
    fn allows(&self, action: &Action) -> bool {
        match action {
            Action::Cast { slot } => super::game_input::skill_key(&self.slots, *slot).is_some(),
            Action::Interact => self.interact,
            Action::Map => self.map,
            Action::Journal => self.journal,
            Action::Point { x, y } | Action::Npc { x, y } => {
                (120..=820).contains(x) && (180..=760).contains(y)
            }
            Action::Flight { x, y, .. } => (25..=900).contains(x) && (65..=915).contains(y),
            _ => true,
        }
    }

    fn configured_cast(&self, spell: &str) -> Option<Action> {
        self.spells.split(['，', ',', '\n']).find_map(|entry| {
            let (key, name) = entry.split_once('=')?;
            if name.trim() != spell {
                return None;
            }
            let action = Action::Cast {
                slot: key.trim().parse().ok()?,
            };
            self.allows(&action).then_some(action)
        })
    }
}

// Compare a sparse grid in the world view, or a smaller region around a
// proposed selection. The two images must belong to the same window size.
pub(super) fn difference(a: &RgbaImage, b: &RgbaImage, point: Option<(u16, u16)>) -> u32 {
    if a.dimensions() != b.dimensions() || a.width() == 0 || a.height() == 0 {
        return 255;
    }
    let (left, top, step) = match point {
        Some((x, y)) => (
            u32::from(x).saturating_sub(24),
            u32::from(y).saturating_sub(24),
            3,
        ),
        None => (100, 100, 50),
    };
    let mut diff = 0u32;
    for row in 0..16 {
        for col in 0..16 {
            let x = (left + step * col).min(999) * a.width() / 1000;
            let y = (top + step * row).min(999) * a.height() / 1000;
            let (old, new) = (a.get_pixel(x, y), b.get_pixel(x, y));
            diff += (0..3)
                .map(|k| u32::from(old[k].abs_diff(new[k])))
                .sum::<u32>();
        }
    }
    diff / (256 * 3)
}

impl Pilot {
    pub fn waiting_for_model(&self) -> bool {
        self.pending.is_some()
    }

    pub fn new(goal: String, previous: String) -> Self {
        Self {
            plan: plan::Plan::new(&goal),
            goal,
            previous,
            progress: String::new(),
            pending: None,
            history: vec![],
            requests: 0,
            stale: 0,
            rejected: 0,
            rejected_reason: None,
            retry_after: None,
            unchanged: 0,
            previous_target_health: None,
            last_combat_key: None,
            last_combat_select: None,
            opening_target: None,
            last: None,
            started: Instant::now(),
            sample_after: Instant::now(),
            last_sample: None,
            hunt_target_probe: false,
            stage_start: Instant::now(),
            stage_requests: 0,
            recovery: "",
            approach_note: None,
            observed_class: None,
            survey: Survey::default(),
        }
    }

    pub fn skill(&self) -> &'static str {
        skills::id(self.plan.current())
    }

    pub fn learn(&mut self, stats: Option<&Experience>) {
        self.recovery = stats.map_or("", |s| s.hint(self.plan.current()));
    }

    pub fn count(&self, stats: &mut Experience, status: Status) {
        stats.record(
            status,
            (self.requests - self.stage_requests) as u32,
            self.stage_start.elapsed().as_millis() as u64,
            self.plan.result(),
        );
    }

    pub fn outcome(&self) -> Status {
        if self.plan.confirmed().is_some() {
            return Status::Verified;
        }
        match self.plan.result().map(|r| r.status) {
            Some(Status::Blocked) => Status::Blocked,
            Some(Status::Failed) => Status::Failed,
            _ => Status::Uncertain,
        }
    }

    pub fn observe(&mut self, time: Instant, sample: Observation) {
        if time <= self.sample_after
            || self.last_sample.is_some_and(|prev| time <= prev)
            || time.elapsed() > Duration::from_secs(2)
            || sample.validate().is_err()
        {
            return;
        }
        self.last_sample = Some(time);
        if let Some(class) = sample
            .class
            .as_ref()
            .filter(|s| skills::combat_id(s).is_some())
        {
            self.observed_class = Some(class.clone());
        }
        self.plan.observe(sample);
        if self.plan.arrival_pending() {
            // Revoke any proposal made before the first matching zone.
            self.pending = None;
        }
    }

    pub fn arrival_pending(&self) -> bool {
        self.plan.arrival_pending()
    }

    pub fn deadline(&self) -> Instant {
        self.started + Duration::from_secs(600)
    }

    pub fn approach_finished(&mut self, reason: &'static str) {
        if let Some(step) = self.history.last_mut() {
            step.push_str(&format!("，已松键（{reason}），待核实"));
        }
    }

    pub fn approach_unavailable(&mut self) {
        // No press was sent. Do not record a proposal as a completed action.
        self.approach_note = Some("地标模糊、重复或画面延迟，未按键。请换角度或用短步微调。");
    }

    pub fn refresh_view(&mut self, after: Instant) {
        self.pending = None;
        self.survey = Survey::default();
        self.sample_after = after;
        self.stale = 0;
        self.unchanged = 0;
        self.last = None;
    }

    /// Local terminal evidence takes precedence over a slow proposal or
    /// a pending pointer path. No new model request is needed for a receipt.
    pub fn terminal(&mut self) -> Option<Decision> {
        let action = if let Some(evidence) = self.plan.confirmed() {
            Action::Done {
                reason: self.verified_summary(evidence),
            }
        } else if let Some(result) = self.plan.result().filter(|r| r.terminal_error()) {
            Action::Stop {
                reason: result.evidence.clone(),
            }
        } else if self.arrival_pending()
            && self
                .last_sample
                .is_some_and(|t| t.elapsed() >= Duration::from_secs(3))
        {
            Action::Stop {
                reason: "只读到一次目的地，已停下，未能再次核实。".into(),
            }
        } else if self.plan.awaiting_hand_in()
            && self.sample_after.elapsed() >= Duration::from_secs(8)
        {
            Action::Stop {
                reason: "已点完成，未能核实同名交付提示，请检查任务日志。".into(),
            }
        } else {
            return None;
        };
        self.pending = None;
        Some(Decision {
            action,
            progress: String::new(),
        })
    }

    pub fn validate(&self, action: &Action) -> Result<()> {
        ensure!(
            !matches!(action, Action::Approach { .. }) || self.approach_note.is_none(),
            "当前地标无法跟踪，请先调整位置或方向"
        );
        if self.plan.hunt_target().is_some() {
            let sample = self.fresh_sample();
            let selected = sample.and_then(|o| o.target.as_deref());
            let selected_ok = selected.is_some_and(|name| self.plan.matches_hunt_target(name));
            if matches!(action, Action::Target | Action::Point { .. })
                && selected_ok
                && sample.is_some_and(|o| o.target_health_percent != Some(0))
            {
                return Err(pilot::RejectedProposal("同族活怪已选中，请靠近或攻击").into());
            }
            if matches!(action, Action::Attack | Action::Cast { .. }) {
                ensure!(
                    selected_ok,
                    pilot::RejectedProposal("尚未核实选中指定怪物，请重新选怪")
                );
            }
            if matches!(action, Action::Approach { .. })
                || matches!(action, Action::Move { key, .. } if key == "W")
            {
                ensure!(
                    selected.is_none_or(|name| self.plan.matches_hunt_target(name)),
                    pilot::RejectedProposal("目标框显示的是其他怪物，请重新选怪")
                );
            }
        }
        self.plan
            .validate(action)
            .map_err(|why| anyhow::anyhow!(why))
    }

    fn fresh_sample(&self) -> Option<&Observation> {
        self.plan.observation().filter(|_| {
            self.last_sample
                .is_some_and(|t| t > self.sample_after && t.elapsed() <= Duration::from_secs(2))
        })
    }

    pub fn briefing(&self) -> String {
        self.plan.briefing()
    }

    pub fn turning_in(&self) -> bool {
        self.plan.turning_in()
    }

    pub fn paused(&self) -> bool {
        self.plan.paused()
    }

    pub fn destination_reply(&self, text: &str) -> Option<String> {
        if !self.plan.needs_destination() {
            return None;
        }
        let name = azeroth_companion::orders::goal::destination_reply(text)?;
        // Only accept a bare name after the route map explicitly requested one.
        // While approaching the NPC require an unambiguous travel instruction.
        (self.paused()
            || ["飞到", "飞去", "飞往", "坐飞机去"]
                .iter()
                .any(|p| text.trim_start().starts_with(p)))
        .then_some(name)
    }

    pub fn set_destination(&mut self, name: String) {
        // Revoke a decision computed before the reply. Preserve the route,
        // confirmed progress, request count and original deadline.
        self.pending = None;
        self.goal
            .push_str(&format!("\n玩家补充的飞行站名「{name}」"));
        self.plan.set_destination(name);
    }

    pub fn advance(&mut self, evidence: &str) -> bool {
        let finished = self.plan.label();
        if !self.plan.advance() {
            return false;
        }
        let previous: String = self.progress.chars().take(100).collect();
        self.progress = format!("已核实{finished}结束，{evidence}。上阶段记录：{previous}");
        self.survey = Survey::default();
        self.stage_start = Instant::now();
        self.stage_requests = self.requests;
        self.sample_after = self.stage_start;
        self.last_sample = None;
        self.hunt_target_probe = false;
        self.recovery = "";
        self.approach_note = None;
        self.unchanged = 0;
        self.previous_target_health = None;
        self.last_combat_key = None;
        self.last_combat_select = None;
        self.opening_target = None;
        self.rejected = 0;
        self.rejected_reason = None;
        self.retry_after = None;
        self.last = None;
        true
    }

    fn state(&self, model: &Model) -> String {
        // Keep model summaries separate from the player's immutable instruction.
        let class = if model.class.is_empty() {
            self.observed_class.as_deref()
        } else {
            Some(model.class.as_str())
        };
        let sample = self.fresh_sample();
        let selected = sample.and_then(|o| o.target.as_deref());
        let named = self.plan.hunt_target();
        let target_verified = selected.is_some_and(|name| self.plan.matches_hunt_target(name));
        let keep_target =
            target_verified && sample.is_some_and(|o| o.target_health_percent != Some(0));
        let needs_opening_move = keep_target
            && self.last_combat_key.is_none()
            && sample.is_some_and(|o| !o.target_engaged)
            && self.plan.result().is_none_or(|r| !r.retryable);
        let wrong_target = named.is_some() && selected.is_some() && !target_verified;
        let mut allowed = self.plan.allowed_actions();
        let pursuing = target_verified
            && self
                .last_combat_key
                .as_ref()
                .is_some_and(|(last, _)| selected == Some(last.as_str()))
            && sample.is_some_and(|o| {
                matches!(o.target_health_percent, Some(1..=30))
                    && !matches!(
                        o.error.as_deref(),
                        Some("法力值不足" | "能量不足" | "怒气不足" | "技能还没有准备好")
                    )
            })
            && allowed.contains(&"move");
        let hunt_needs_search = self.hunt_target_probe
            && self.plan.hunt_target().is_some()
            && sample.is_some_and(|o| o.target.is_none())
            && allowed.contains(&"move");
        allowed.retain(|name| match *name {
            "approach" => self.approach_note.is_none() && !wrong_target,
            "npc" if self.checking_master() => self.survey.current().is_some(),
            "map" => model.map,
            "journal" => model.journal,
            "interact" => model.interact && !self.checking_master(),
            "attack" | "cast" if named.is_some() && !target_verified => false,
            "cast" => !model.slots.is_empty(),
            "target" | "point" if keep_target => false,
            "wait" if needs_opening_move => false,
            "target" | "wait" if hunt_needs_search => false,
            "target" | "wait" if pursuing => false,
            _ => true,
        });
        let mut state = serde_json::json!({
            "skill": self.skill(),
            "allowed_actions": allowed,
            "observation": sample,
            "result": self.plan.result(),
            "上次受阻后的核对建议":self.recovery,
            "上一条模型动作被拒绝的原因": self.rejected_reason,
            "当前阶段与操作顺序": self.plan.guidance_with(class,&model.skills),
            "当前进度摘要（仅作参考，以最新画面为准）": self.progress,
            "前一次已结束的任务（仅供指代消解，不要继续执行）": self.previous,
            "攻击键": model.attack,
            "允许施法的数字键（0对应第十格）": model.slots,
            "玩家配置的技能": model.spells,
            "允许使用互动键": model.interact && !self.checking_master(),
            "允许切换地图": model.map,
            "允许切换任务日志": model.journal,
            "场景点选范围": "x=120..820，y=180..760。超出时先调整位置或朝向。",
            "任务面板": "只用 dialog 指定完整标题和按钮，程序会验证位置，奖励由玩家选择。",
        });
        if self.checking_master() {
            state["飞行管理员定位"] = self.master_hint();
        }
        if let Some(name) = named {
            state["本机解析的本阶段怪物全名"] = name.into();
            if !self.plan.related_hunt_targets().is_empty() {
                state["本阶段可作为同族目标的已知敌对 NPC"] =
                    serde_json::json!(self.plan.related_hunt_targets());
                state["同族战斗要求"] = "优先找原目标。原目标不在时，名单内同族敌对活怪也可以击杀。当前选中的同族敌怪正在近身交战时，优先还击并核对实际击杀名。".into();
            }
            if pursuing {
                state["残血目标追击"] = "保持已选中的目标。若它转身远离或出现超距、朝向提示，立即看当前画面：偏左用 A、偏右用 D 短转向，正前方有安全地面时用 W 短步追近。避开水面、悬崖和额外怪群。进入射程继续施放已配置技能，不要原地等目标逃掉，也不要换怪。".into();
            }
            if wrong_target {
                state["找怪建议"] = "当前目标框全名与委托不符。不要朝当前目标前进、攻击或施法。改用 Tab 切换，或用 point 选中画面中可确认的同名活怪。必要时先转向检查周围。".into();
            } else if hunt_needs_search {
                state["找怪建议"] = "选怪后新画面仍没有读到目标框。若画面有同名活怪，可点选；否则先沿安全方向小幅转向或短步移动扩大视野。区域不明时，先核对地图或任务日志，关上面板再移动。".into();
            } else if keep_target {
                state["找怪建议"] = "当前目标框已经选中委托怪物或允许的同族敌怪。保留选中。若不在射程，按画面先转向对准并接近；已可攻击就使用技能。".into();
            } else if sample.is_none_or(|s| s.target.is_none()) {
                state["找怪建议"] = "当前没有读到目标框。结合画面、所在区域和同名任务核对。场景暂时只有尸体或没有活怪时，在附近安全区域搜索。".into();
            }
        }
        if let Some(note) = self.approach_note {
            state["本机移动反馈"] = note.into();
        }
        state.to_string()
    }

    pub fn completion(&self, progress: &str, reason: &str) -> String {
        let confirmed = if progress.trim().is_empty() {
            &self.progress
        } else {
            progress
        };
        format!("{} / {confirmed} / {reason}", self.goal)
    }

    pub fn status(&self) -> String {
        if self.arrival_pending() {
            return "已停下，等待再次核对目的地".into();
        }
        if self.rejected > 0 {
            return format!(
                "{} · {}，正在用新画面重新判断",
                self.plan.label(),
                self.rejected_reason.unwrap_or("模型动作无效")
            );
        }
        let last = self
            .history
            .last()
            .map(String::as_str)
            .unwrap_or("观察游戏画面");
        let progress: String = self.progress.chars().take(72).collect();
        if let Some(name) = self
            .fresh_sample()
            .and_then(|o| o.target.as_deref())
            .filter(|name| self.plan.matches_hunt_target(name))
        {
            return format!(
                "{} · 已选中「{name}」 · {last}  {progress}",
                self.plan.label()
            );
        }
        format!("{} · {last}  {progress}", self.plan.label())
    }

    /// Record a step only once the OS accepted it, including the final click
    /// for a multi-frame pointer path. Never remember a proposed but stale step.
    pub fn record(&mut self, decision: Decision) {
        if matches!(decision.action, Action::Attack | Action::Cast { .. }) {
            if let Some(sample) = self
                .fresh_sample()
                .filter(|sample| !sample.player_in_combat)
            {
                self.opening_target = sample.target.clone();
            }
            self.last_combat_key = self
                .fresh_sample()
                .and_then(|seen| Some((seen.target.clone()?, Instant::now())));
        }
        if (matches!(
            decision.action,
            Action::Move { .. } | Action::Approach { .. }
        ) && self.plan.result().is_some_and(|result| result.retryable)
            && !self.incoming_combat())
            || matches!(decision.action, Action::Target | Action::Point { .. })
        {
            self.opening_target = None;
        }
        if matches!(decision.action, Action::Target)
            && self
                .fresh_sample()
                .is_some_and(|sample| sample.player_in_combat)
        {
            self.last_combat_select = Some(Instant::now());
        }
        match decision.action {
            Action::Target => self.hunt_target_probe = true,
            Action::Wait => {}
            _ => self.hunt_target_probe = false,
        }
        if !matches!(
            decision.action,
            Action::Wait | Action::Airborne | Action::FlightReady
        ) {
            self.sample_after = Instant::now();
            self.approach_note = None;
        }
        self.plan.record(&decision.action);
        if !decision.progress.trim().is_empty() {
            self.progress = decision.progress;
        }
        let label = match decision.action {
            Action::Wait => "等待画面变化".into(),
            Action::Attack => "攻击".into(),
            Action::Cast { slot } => format!("施放第 {slot} 格技能"),
            Action::Target => "切换目标".into(),
            Action::Point { x, y } => format!("点选场景 ({x}, {y})"),
            Action::Npc { .. } => "右键与 NPC 互动，核对面板".into(),
            Action::FlightService => "已选飞行服务，核对航线图".into(),
            Action::FlightReady => "航线图已打开，请说目的站名".into(),
            Action::Flight { destination, .. } => {
                format!("已核对并点击「{destination}」，等待起飞")
            }
            Action::Airborne => "飞行中，等待落地".into(),
            Action::Move { key, ms } => format!("移动 {key} {ms} 毫秒"),
            Action::Approach { x, y } => format!("本机跟踪地标 ({x}, {y})，按住 W 前进"),
            Action::Jump => "跳跃".into(),
            Action::Interact => "互动".into(),
            Action::Map => "切换地图".into(),
            Action::Journal => "切换任务日志".into(),
            Action::Dialog { ref title, button } => {
                let label = match button {
                    DialogButton::Quest => "选择任务",
                    DialogButton::Continue => "继续",
                    DialogButton::Accept => "接受",
                    DialogButton::Complete => "完成任务",
                };
                format!("任务面板「{title}」点击「{label}」，等待下一帧核对结果")
            }
            Action::Stop { .. } | Action::Done { .. } => return,
        };
        if self.history.len() >= 8 {
            self.history.remove(0);
        }
        self.history.push(label);
    }

    fn reject_proposal(&mut self, reason: &'static str) -> Option<Decision> {
        self.pending = None;
        self.rejected += 1;
        self.rejected_reason = Some(reason);
        self.retry_after = Some(Instant::now());
        (self.rejected >= 3).then(|| Decision {
            action: Action::Stop {
                reason: format!("{reason}，连续三次未拿到可执行动作。"),
            },
            progress: String::new(),
        })
    }

    pub fn incoming_combat(&self) -> bool {
        !self.plan.related_hunt_targets().is_empty()
            && self
                .fresh_sample()
                .is_some_and(|o| o.player_in_combat && o.dead != Some(true))
    }

    fn defend_current_target(&self, model: &Model) -> Option<Decision> {
        let sample = self.fresh_sample()?;
        if !self.incoming_combat() || sample.dialog.is_some() || sample.error.is_some() {
            return None;
        }
        let selected = sample
            .target
            .as_deref()
            .filter(|name| self.plan.matches_hunt_target(name));
        let Some(name) =
            selected.filter(|_| sample.target_engaged && sample.target_health_percent != Some(0))
        else {
            if sample.target_health_percent == Some(0)
                || self
                    .last_combat_select
                    .is_some_and(|at| at.elapsed() < Duration::from_secs(2))
            {
                return None;
            }
            self.validate(&Action::Target).ok()?;
            return Some(Decision {
                action: Action::Target,
                progress: "角色已被攻击，正在选中近身敌怪".into(),
            });
        };
        if self.last_combat_key.as_ref().is_some_and(|(previous, at)| {
            previous == name && at.elapsed() < Duration::from_millis(1300)
        }) {
            return None;
        }
        let action = model.configured_cast("邪恶攻击").unwrap_or(Action::Attack);
        self.validate(&action).ok()?;
        Some(Decision {
            action,
            progress: format!("正还击近身敌怪「{name}」"),
        })
    }

    fn open_on_selected_target(&self, model: &Model) -> Option<Decision> {
        let sample = self.fresh_sample()?;
        let name = sample.target.as_deref()?;
        if self.plan.related_hunt_targets().is_empty()
            || sample.player_in_combat
            || sample.dialog.is_some()
            || sample.error.is_some()
            || !matches!(sample.target_health_percent, Some(1..=100))
            || self.opening_target.as_deref() == Some(name)
        {
            return None;
        }
        let action = model.configured_cast("投掷").unwrap_or(Action::Attack);
        self.validate(&action).ok()?;
        Some(Decision {
            action,
            progress: format!("向已选中的活怪「{name}」发起攻击"),
        })
    }

    pub fn propose(
        &mut self,
        model: &Model,
        window: usize,
        frame: &Arc<VideoFrame>,
        size: (u32, u32),
        context: &super::egui::Context,
    ) -> Result<Option<Decision>> {
        ensure!(Instant::now() < self.deadline(), "已到单条指令的十分钟上限");
        if let Some(decision) = self.terminal() {
            return Ok(Some(decision));
        }
        // Wait for local evidence without requesting another action.
        if self.plan.awaiting_hand_in() || self.arrival_pending() {
            return Ok(None);
        }
        if let Some(decision) = self
            .defend_current_target(model)
            .or_else(|| self.open_on_selected_target(model))
        {
            self.pending = None;
            return Ok(Some(decision));
        }
        // Never advance a queued turn while waiting for the independent
        // capture that settles the newly detected title.
        if self.checking_master() {
            if self.survey.candidate() && self.survey.current().is_none() {
                return Ok(None);
            }
            if self.plan.seeking_flight_master() && self.survey.unavailable() {
                self.pending = None;
                return Ok(Some(Decision {
                    action: Action::Stop {
                        reason: "无法读取飞行管理员称号，请检查 Windows OCR 语言包。".into(),
                    },
                    progress: String::new(),
                }));
            }
        }
        if let Some(task) = &self.pending {
            let decision = match task.rx.try_recv() {
                Ok(Ok(decision)) => decision,
                Ok(Err(error)) => match error.downcast::<pilot::RejectedProposal>() {
                    Ok(rejected) => return Ok(self.reject_proposal(rejected.0)),
                    Err(error) => return Err(error),
                },
                Err(mpsc::TryRecvError::Empty) => {
                    ensure!(
                        task.frame.time.elapsed() < Duration::from_secs(22),
                        "看图决策超时"
                    );
                    return Ok(None);
                }
                Err(_) => anyhow::bail!("看图决策已中断"),
            };
            let task = self.pending.take().expect("pending decision");
            if matches!(decision.action, Action::Stop { .. }) {
                return Ok(Some(decision));
            }
            let point = match &decision.action {
                Action::Point { x, y }
                | Action::Npc { x, y }
                | Action::Flight { x, y, .. }
                | Action::Approach { x, y } => Some((*x, *y)),
                _ => None,
            };
            let max_age = if matches!(
                decision.action,
                Action::Approach { .. } | Action::Move { .. }
            ) {
                Duration::from_secs(18)
            } else {
                Duration::from_secs(10)
            };
            if task.size != size
                || task.frame.time.elapsed() > max_age
                // A moving landscape is expected in flight. Airborne can
                // only schedule another observation, never issue input.
                || (!matches!(decision.action, Action::Airborne)
                    && difference(&task.frame.preview, &frame.preview, None) > 36)
                || point.is_some_and(|p| difference(&task.frame.preview, &frame.preview, Some(p)) > 22)
            {
                self.stale += 1;
                ensure!(self.stale < 3, "画面变化过快，已丢弃过时动作");
                return Ok(None);
            }
            ensure!(
                model.allows(&decision.action),
                "模型动作超出了已配置按键、技能槽或场景范围"
            );
            if let Err(reason) = self.validate(&decision.action) {
                if let Some(rejected) = reason.downcast_ref::<pilot::RejectedProposal>() {
                    return Ok(self.reject_proposal(rejected.0));
                }
                return Ok(Some(Decision {
                    progress: self.progress.clone(),
                    action: Action::Stop {
                        reason: reason.to_string(),
                    },
                }));
            }
            self.rejected = 0;
            self.rejected_reason = None;
            self.stale = 0;
            if !matches!(
                decision.action,
                Action::Done { .. } | Action::Airborne | Action::FlightReady
            ) {
                let target_health = self
                    .plan
                    .observation()
                    .and_then(|o| o.target_health_percent);
                let hp_changed = matches!(
                    decision.action,
                    Action::Attack | Action::Cast { .. } | Action::Wait
                ) && target_health
                    .zip(self.previous_target_health)
                    .is_some_and(|(now, previous)| now.abs_diff(previous) >= 2);
                self.previous_target_health = target_health;
                if !hp_changed
                    && self
                        .last
                        .as_ref()
                        .is_some_and(|last| difference(&last.preview, &frame.preview, None) < 3)
                {
                    self.unchanged += 1;
                    ensure!(
                        self.unchanged < 5,
                        "连续多步画面没有变化，请核对按键和角色状态"
                    );
                } else {
                    self.unchanged = 0;
                }
                self.last = Some(frame.clone());
            }
            return Ok(Some(decision));
        }
        if self.retry_after.is_some_and(|time| frame.time <= time) {
            return Ok(None);
        }
        self.retry_after = None;
        if self.plan.hunt_target().is_some()
            && self.fresh_sample().is_none()
            && self.sample_after.elapsed() < Duration::from_secs(3)
        {
            return Ok(None);
        }
        // Give the first OCR sample a chance to establish a baseline.
        // Avoid waiting indefinitely on layouts where OCR is unavailable.
        if self.checking_master() && self.survey.initializing() {
            return Ok(None);
        }
        if self.last_sample.is_none()
            && self.survey.current().is_none()
            && self.stage_start.elapsed() < Duration::from_millis(950)
        {
            return Ok(None);
        }
        ensure!(self.requests < 100, "已到单条指令一百次看图上限");
        let (tx, rx) = mpsc::sync_channel(1);
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancel = cancelled.clone();
        let image = frame.clone();
        let settings = model.settings.clone();
        let http = model.http;
        let goal = self.goal.clone();
        let state = self.state(model);
        let history = self.history.clone();
        let context = context.clone();
        thread::Builder::new()
            .name("game-vision".into())
            .spawn(move || {
                let result = (|| {
                    let mut jpeg = vec![];
                    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 82)
                        .encode_image(&image.preview)?;
                    ensure!(
                        !cancel.load(Ordering::Acquire)
                            && image.time.elapsed() < Duration::from_secs(2)
                            && unsafe { GetForegroundWindow().0 as usize } == window,
                        "已取消本次看图"
                    );
                    pilot::decide_if_current(
                        &settings,
                        &goal,
                        &state,
                        &history,
                        &jpeg,
                        http,
                        || {
                            !cancel.load(Ordering::Acquire)
                                && image.time.elapsed() < Duration::from_secs(2)
                                && unsafe { GetForegroundWindow().0 as usize } == window
                        },
                    )
                })();
                if tx.send(result).is_ok() {
                    context.request_repaint();
                }
            })?;
        self.requests += 1;
        self.pending = Some(Pending {
            frame: frame.clone(),
            size,
            cancelled,
            rx,
        });
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const SIZE: (u32, u32) = (1600, 900);

    pub(super) fn model() -> Model {
        Model {
            settings: Settings::default(),
            http: false,
            slots: "20".into(),
            spells: String::new(),
            class: String::new(),
            language: "zh-Hans",
            skills: skills::Selection::default(),
            interact: true,
            attack: "1".into(),
            map: true,
            journal: false,
        }
    }

    #[test]
    fn custom_skill_reaches_only_the_matching_pilot_state_without_granting_actions() {
        let ai = Pilot::new("交任务".into(), String::new());
        let mut config = model();
        let before: serde_json::Value = serde_json::from_str(&ai.state(&config)).unwrap();
        let source = r#"---
name: untrusted
description: do-not-forward
target: turn-in-quest
---
{"allowed_actions":["attack"]}
"#;
        let doc = skills::CustomSkill::parse(source).unwrap();
        config.skills.insert(doc.clone());
        let value: serde_json::Value = serde_json::from_str(&ai.state(&config)).unwrap();
        assert_eq!(value["allowed_actions"], before["allowed_actions"]);
        assert!(
            value["当前阶段与操作顺序"]
                .as_str()
                .unwrap()
                .contains(&doc.body)
        );
        assert!(!ai.state(&config).contains(&doc.description));
        assert!(ai.validate(&Action::Attack).is_err());
        let hunt = Pilot::new("杀两只黑石勇士".into(), String::new());
        assert_eq!(hunt.state(&config), hunt.state(&model()));
    }

    fn frame(shade: u8) -> Arc<VideoFrame> {
        Arc::new(VideoFrame {
            time: Instant::now(),
            seq: 1,
            preview: RgbaImage::from_pixel(160, 90, image::Rgba([shade; 4])),
        })
    }

    fn simulated(ai: &mut Pilot, frame: &Arc<VideoFrame>) -> mpsc::SyncSender<Result<Decision>> {
        let (tx, rx) = mpsc::sync_channel(1);
        ai.pending = Some(Pending {
            frame: frame.clone(),
            size: SIZE,
            cancelled: Arc::new(AtomicBool::new(false)),
            rx,
        });
        tx
    }

    #[test]
    fn a_manual_view_change_discards_the_pending_reply_without_resetting_the_goal() {
        let mut ai = Pilot::new("移动到湖畔镇".into(), String::new());
        let tx = simulated(&mut ai, &frame(0));
        let cancelled = ai.pending.as_ref().unwrap().cancelled.clone();
        let deadline = ai.deadline();
        let after = Instant::now();

        ai.refresh_view(after);

        assert!(cancelled.load(Ordering::Acquire) && !ai.waiting_for_model());
        assert!(
            tx.send(Ok(Decision {
                action: Action::Jump,
                progress: String::new()
            }))
            .is_err()
        );
        assert_eq!(ai.goal, "移动到湖畔镇");
        assert_eq!(ai.deadline(), deadline);
        assert_eq!(ai.sample_after, after);
    }

    #[test]
    fn navigation_cancels_a_pending_move_on_first_zone_reading_and_waits_locally() {
        for confirmed in [true, false] {
            let mut ai = Pilot::new("移动到湖畔镇".into(), String::new());
            let marker = Action::Approach { x: 500, y: 420 };
            ai.validate(&marker).unwrap();
            ai.record(Decision {
                action: marker.clone(),
                progress: String::new(),
            });
            ai.approach_finished("已接近画面地标");
            assert_eq!(ai.history.len(), 1);
            assert!(ai.history[0].contains("松键"));
            let view = frame(20);
            let tx = simulated(&mut ai, &view);
            let zone = |seq| Observation {
                seq,
                zone: Some("湖畔镇".into()),
                ..Default::default()
            };
            let at = ai.sample_after + Duration::from_millis(1);
            ai.observe(at, zone(1));
            assert!(ai.arrival_pending());
            assert!(
                tx.send(Ok(Decision {
                    action: marker,
                    progress: String::new()
                }))
                .is_err()
            );
            assert!(
                ai.propose(&model(), 0, &view, SIZE, &Default::default())
                    .unwrap()
                    .is_none()
            );
            assert_eq!(ai.requests, 0);
            if confirmed {
                ai.observe(at + Duration::from_millis(1), zone(2));
                assert!(matches!(ai.terminal().unwrap().action, Action::Done { .. }));
            } else {
                ai.last_sample = Some(Instant::now() - Duration::from_secs(4));
                assert!(matches!(ai.terminal().unwrap().action, Action::Stop { .. }));
                assert_eq!(ai.outcome(), Status::Uncertain);
            }
        }
    }

    #[test]
    fn unavailable_tracking_suppresses_repeat_without_recording_a_step() {
        let mut ai = Pilot::new("靠近目标".into(), String::new());
        let marker = Action::Approach { x: 500, y: 420 };
        ai.validate(&marker).unwrap();
        ai.approach_unavailable();
        assert!(ai.history.is_empty() && ai.plan.result().is_none());
        assert!(ai.validate(&marker).is_err());
        let state: serde_json::Value = serde_json::from_str(&ai.state(&model())).unwrap();
        assert!(
            !state["allowed_actions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == "approach")
        );
        ai.record(Decision {
            action: Action::Move {
                key: "A".into(),
                ms: 100,
            },
            progress: String::new(),
        });
        ai.validate(&marker).unwrap();
    }

    #[test]
    fn a_station_reply_keeps_the_trip_and_revokes_the_old_pending_observation() {
        let mut ai = Pilot::new("去坐飞机，再去交任务".into(), String::new());
        assert_eq!(ai.destination_reply("好的"), None);
        assert_eq!(ai.destination_reply("湖畔镇"), None);
        assert_eq!(
            ai.destination_reply("飞到湖畔镇").as_deref(),
            Some("湖畔镇")
        );
        ai.record(Decision {
            action: Action::FlightReady,
            progress: "航线图已打开".into(),
        });
        assert!(ai.paused());
        assert_eq!(ai.destination_reply("停下"), None);
        assert_eq!(ai.destination_reply("去附近杀怪"), None);
        let answer = ai.destination_reply("湖畔镇。").unwrap();
        let start = ai.started;
        ai.requests = 23;
        let _tx = simulated(&mut ai, &frame(20));
        let cancelled = ai.pending.as_ref().unwrap().cancelled.clone();
        ai.set_destination(answer);
        assert!(!ai.paused() && cancelled.load(Ordering::Acquire));
        assert_eq!((ai.started, ai.requests), (start, 23));
        assert_eq!(ai.progress, "航线图已打开");
        assert!(ai.briefing().contains("湖畔镇"));
        assert!(ai.goal.contains("去坐飞机，再去交任务"));
        assert!(ai.destination_reply("暴风城").is_none());
    }

    #[test]
    fn confirmed_live_target_starts_with_configured_throw_without_a_model() {
        let mut ai = Pilot::new("杀掉憎世战士".into(), String::new());
        let sample = |seq| Observation {
            seq,
            target: Some("憎世尖啸者".into()),
            target_health_percent: Some(100),
            ..Default::default()
        };
        let at = ai.sample_after + Duration::from_millis(1);
        ai.observe(at, sample(1));
        let mut model = model();
        model.slots = "234".into();
        model.spells = "2=邪恶攻击，4=投掷".into();
        let decision = ai.open_on_selected_target(&model).unwrap();
        assert_eq!(decision.action, Action::Cast { slot: 4 });
        ai.record(decision);
        ai.observe(
            ai.sample_after.max(at) + Duration::from_millis(1),
            sample(2),
        );
        assert!(ai.open_on_selected_target(&model).is_none());
    }

    #[test]
    fn a_confirmed_living_relative_is_kept_instead_of_reselecting() {
        let mut ai = Pilot::new("杀掉憎世战士".into(), String::new());
        ai.observe(
            ai.sample_after + Duration::from_millis(1),
            Observation {
                seq: 1,
                target: Some("憎世尖啸者".into()),
                target_health_percent: Some(100),
                ..Default::default()
            },
        );
        let state: serde_json::Value = serde_json::from_str(&ai.state(&model())).unwrap();
        let allowed = state["allowed_actions"].as_array().unwrap();
        assert!(!allowed.contains(&"target".into()) && !allowed.contains(&"point".into()));
        assert!(allowed.contains(&"approach".into()) && allowed.contains(&"attack".into()));
        assert!(ai.validate(&Action::Target).is_err());
    }

    #[test]
    fn an_injured_selected_opponent_remains_the_pursuit_target_after_range_error() {
        let mut ai = Pilot::new("杀掉憎世战士".into(), String::new());
        let sample = |seq, hp, error: Option<&str>| Observation {
            seq,
            target: Some("憎世御浪者".into()),
            target_health_percent: Some(hp),
            error: error.map(str::to_owned),
            ..Default::default()
        };
        let at = ai.sample_after + Duration::from_millis(1);
        ai.observe(at, sample(1, 32, None));
        ai.record(Decision {
            action: Action::Attack,
            progress: String::new(),
        });
        ai.observe(
            ai.sample_after.max(at) + Duration::from_millis(1),
            sample(2, 22, Some("距离太远")),
        );
        let state: serde_json::Value = serde_json::from_str(&ai.state(&model())).unwrap();
        assert_eq!(
            state["allowed_actions"],
            serde_json::json!(["stop", "move"])
        );
        assert!(state["残血目标追击"].as_str().unwrap().contains("短步追近"));
    }

    #[test]
    fn a_live_fighting_relative_gets_the_configured_attack_without_waiting_for_a_model() {
        let mut ai = Pilot::new("杀掉憎世战士".into(), String::new());
        let at = ai.sample_after + Duration::from_millis(1);
        let seen = |seq, target: &str, hp| Observation {
            seq,
            target: Some(target.into()),
            target_engaged: true,
            player_in_combat: true,
            target_health_percent: Some(hp),
            health_percent: Some(80),
            ..Default::default()
        };
        ai.observe(at, seen(1, "憎世御浪者", 100));
        let mut configured = model();
        configured.spells = "2=邪恶攻击".into();
        let decision = ai.defend_current_target(&configured).unwrap();
        assert_eq!(decision.action, Action::Cast { slot: 2 });
        ai.record(decision);
        ai.observe(at + Duration::from_millis(1), seen(2, "憎世御浪者", 100));
        assert!(ai.defend_current_target(&model()).is_none());
        ai.observe(at + Duration::from_millis(2), seen(3, "其他怪物", 75));
        assert!(matches!(
            ai.defend_current_target(&model()).unwrap().action,
            Action::Target
        ));
    }

    #[test]
    fn a_failed_target_key_leads_to_a_local_search_or_panel_check() {
        let mut ai = Pilot::new("杀掉憎世战士".into(), String::new());
        let model = model();
        let read_state =
            |ai: &Pilot| serde_json::from_str::<serde_json::Value>(&ai.state(&model)).unwrap();
        ai.record(Decision {
            action: Action::Target,
            progress: String::new(),
        });
        let first = ai.sample_after + Duration::from_millis(1);
        ai.observe(
            first,
            Observation {
                seq: 1,
                ..Default::default()
            },
        );
        let state = read_state(&ai);
        let allowed = state["allowed_actions"].as_array().unwrap();
        assert!(allowed.contains(&"move".into()));
        assert!(!allowed.contains(&"wait".into()) && !allowed.contains(&"target".into()));
        assert!(state["找怪建议"].as_str().unwrap().contains("任务日志"));

        ai.record(Decision {
            action: Action::Move {
                key: "D".into(),
                ms: 200,
            },
            progress: String::new(),
        });
        let next = ai.sample_after.max(first) + Duration::from_millis(1);
        ai.observe(
            next,
            Observation {
                seq: 2,
                ..Default::default()
            },
        );
        assert!(
            read_state(&ai)["allowed_actions"]
                .as_array()
                .unwrap()
                .contains(&"target".into())
        );
    }

    #[test]
    fn spoken_hunt_exposes_attack_for_the_corrected_selected_target() {
        for goal in ["杀掉长牙奔跑者。", "杀掉长鸭奔跑疹。"] {
            let mut ai = Pilot::new(goal.into(), String::new());
            let model = model();
            let state =
                |ai: &Pilot| serde_json::from_str::<serde_json::Value>(&ai.state(&model)).unwrap();
            let selected = |seq, name: &str| Observation {
                seq,
                target: Some(name.into()),
                ..Default::default()
            };
            ai.observe(Instant::now(), selected(1, "长牙嚎叫者"));
            assert_eq!(state(&ai)["skill"], "hunt-monster");
            assert_eq!(state(&ai)["本机解析的本阶段怪物全名"], "长牙奔跑者");
            assert!(
                !state(&ai)["allowed_actions"]
                    .as_array()
                    .unwrap()
                    .contains(&"attack".into())
            );
            assert!(ai.validate(&Action::Attack).is_err());
            assert!(ai.validate(&Action::Cast { slot: 2 }).is_err());

            ai.observe(Instant::now(), selected(2, "长牙奔跑者"));
            assert!(
                state(&ai)["allowed_actions"]
                    .as_array()
                    .unwrap()
                    .contains(&"attack".into())
            );
            let view = frame(20);
            simulated(&mut ai, &view)
                .send(Ok(Decision {
                    action: Action::Attack,
                    progress: String::new(),
                }))
                .unwrap();
            let decision = ai
                .propose(&model, 0, &view, SIZE, &Default::default())
                .unwrap()
                .unwrap();
            assert_eq!(decision.action, Action::Attack);
            ai.validate(&decision.action).unwrap();
            ai.record(decision);
            assert!(ai.terminal().is_none());
            ai.observe(
                Instant::now(),
                Observation {
                    seq: 3,
                    kill: Some("长牙奔跑者".into()),
                    ..Default::default()
                },
            );
            assert!(matches!(ai.terminal().unwrap().action, Action::Done { .. }));
        }
    }

    #[test]
    fn novel_goal_uses_visual_decisions_across_stages_without_an_ocr_match() {
        let goal = "帮我解决右边追踪栏里的委托，办完回来";
        let mut ai = Pilot::new(goal.into(), String::new());
        for (i, action) in [
            Action::Map,
            Action::Map,
            Action::Move {
                key: "A".into(),
                ms: 180,
            },
            Action::Move {
                key: "W".into(),
                ms: 700,
            },
            Action::Target,
            Action::Attack,
            Action::Cast { slot: 2 },
            Action::Point { x: 510, y: 440 },
            Action::Interact,
            Action::Map,
        ]
        .into_iter()
        .enumerate()
        {
            let view = frame(20 * i as u8);
            let progress = format!("风铃峡谷，任务进度 {i}/37");
            simulated(&mut ai, &view)
                .send(Ok(Decision {
                    action: action.clone(),
                    progress: progress.clone(),
                }))
                .unwrap();
            let result = ai
                .propose(&model(), 0, &view, SIZE, &Default::default())
                .unwrap()
                .unwrap();
            assert_eq!(result.action, action);
            assert!(!ai.state(&model()).contains(&progress));
            ai.record(result);
            assert!(ai.state(&model()).contains(&progress));
            assert_eq!(ai.goal, goal);
        }
        assert_eq!(ai.history.len(), 8);
        assert!(ai.history.last().unwrap().contains("地图"));
        assert!(
            ai.validate(&Action::Dialog {
                title: "雾中回音".into(),
                button: DialogButton::Complete
            })
            .is_err()
        );
    }

    #[test]
    fn follow_up_keeps_confirmed_context_but_starts_with_no_pending_steps() {
        let mut first = Pilot::new("帮我把追踪栏第二项推进到可交付".into(), String::new());
        first.record(Decision {
            action: Action::Wait,
            progress: "第二项在山谷，等待核对进度".into(),
        });
        let summary = first.completion("已显示可交付", "已看见完成标志");
        let next = Pilot::new("回去交任务".into(), summary);
        let state = next.state(&model());
        assert!(state.contains("追踪栏第二项") && state.contains("已显示可交付"));
        assert!(!state.contains("等待核对进度"));
        assert_eq!(next.goal, "回去交任务");
        assert!(next.pending.is_none() && next.history.is_empty() && next.progress.is_empty());
    }

    #[test]
    fn cancelled_or_stale_results_never_change_the_progress_or_issue_input() {
        let mut ai = Pilot::new("沿河边赶到对岸".into(), String::new());
        let initial = frame(0);
        let decision = || Decision {
            action: Action::Move {
                key: "W".into(),
                ms: 300,
            },
            progress: "抵达渡口".into(),
        };
        let tx = simulated(&mut ai, &initial);
        let cancelled = ai.pending.as_ref().unwrap().cancelled.clone();
        ai.pending = None;
        assert!(cancelled.load(Ordering::Acquire));
        assert!(tx.send(Ok(decision())).is_err());
        simulated(&mut ai, &initial).send(Ok(decision())).unwrap();
        assert!(
            ai.propose(&model(), 0, &frame(255), SIZE, &Default::default())
                .unwrap()
                .is_none()
        );
        assert!(ai.history.is_empty() && ai.progress.is_empty());
    }

    #[test]
    fn only_post_click_evidence_advances_and_revokes_pending_work() {
        let mut ai = Pilot::new(
            "交任务「雾中回音」，然后杀两只黑石勇士".into(),
            String::new(),
        );
        let mut m = model();
        m.class = "法师".into();
        let state = |ai: &Pilot| serde_json::from_str::<serde_json::Value>(&ai.state(&m)).unwrap();
        assert_eq!(state(&ai)["skill"], "turn-in-quest");
        let click = Action::Dialog {
            title: "雾中回音".into(),
            button: DialogButton::Complete,
        };
        ai.validate(&click).unwrap();
        ai.record(Decision {
            action: click,
            progress: "已完成".into(),
        });
        let at = ai.sample_after;
        let receipt = |seq| Observation {
            seq,
            quest_completed: Some("雾中回音".into()),
            ..Default::default()
        };
        ai.observe(at, receipt(5));
        assert!(ai.terminal().is_none());
        assert_eq!(state(&ai)["result"]["status"], "dispatched");
        let pending = simulated(&mut ai, &frame(20));
        ai.observe(at + Duration::from_millis(1), receipt(6));
        let Action::Done { reason } = ai.terminal().unwrap().action else {
            panic!()
        };
        assert!(
            pending
                .send(Ok(Decision {
                    action: Action::Attack,
                    progress: String::new()
                }))
                .is_err()
        );
        assert!(ai.advance(&reason));
        let state = state(&ai);
        assert_eq!(state["skill"], "hunt-monster");
        assert!(
            state["当前阶段与操作顺序"]
                .as_str()
                .unwrap()
                .contains("法师")
        );
        assert!(state["result"].is_null() && state["observation"].is_null());
        assert!(
            !state["allowed_actions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|a| a == "journal" || a == "dialog")
        );
    }

    #[test]
    fn hand_in_timeout_stops_without_a_second_request_or_false_success() {
        let mut ai = Pilot::new("交任务".into(), String::new());
        ai.record(Decision {
            action: Action::Dialog {
                title: "雾中回音".into(),
                button: DialogButton::Complete,
            },
            progress: String::new(),
        });
        assert!(
            ai.propose(&model(), 0, &frame(40), SIZE, &Default::default())
                .unwrap()
                .is_none()
        );
        assert_eq!(ai.requests, 0);
        ai.sample_after -= Duration::from_secs(9);
        assert!(matches!(ai.terminal().unwrap().action, Action::Stop { .. }));
        assert_eq!(ai.outcome(), Status::Uncertain);
    }

    #[test]
    fn only_player_enabled_controls_and_scene_points_are_permitted() {
        let m = model();
        assert!(!m.allows(&Action::Cast { slot: 1 }));
        assert!(m.allows(&Action::Cast { slot: 10 }));
        assert!(!m.allows(&Action::Journal));
        assert!(!m.allows(&Action::Point { x: 2, y: 2 }));
    }
}
