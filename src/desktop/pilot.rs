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
    unchanged: u8,
    last: Option<Arc<VideoFrame>>,
    started: Instant,
    sample_after: Instant,
    last_sample: Option<Instant>,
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
            unchanged: 0,
            last: None,
            started: Instant::now(),
            sample_after: Instant::now(),
            last_sample: None,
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
        self.plan
            .validate(action)
            .map_err(|why| anyhow::anyhow!(why))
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
        self.recovery = "";
        self.approach_note = None;
        self.unchanged = 0;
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
        let mut allowed = self.plan.allowed_actions();
        allowed.retain(|name| match *name {
            "approach" => self.approach_note.is_none(),
            "npc" if self.checking_master() => self.survey.current().is_some(),
            "map" => model.map,
            "journal" => model.journal,
            "interact" => model.interact && !self.checking_master(),
            "cast" => !model.slots.is_empty(),
            _ => true,
        });
        let sample = self.plan.observation().filter(|_| {
            self.last_sample
                .is_some_and(|t| t > self.sample_after && t.elapsed() <= Duration::from_secs(2))
        });
        let mut state = serde_json::json!({
            "skill": self.skill(),
            "allowed_actions": allowed,
            "observation": sample,
            "result": self.plan.result(),
            "上次受阻后的核对建议":self.recovery,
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
        let last = self
            .history
            .last()
            .map(String::as_str)
            .unwrap_or("观察游戏画面");
        let progress: String = self.progress.chars().take(72).collect();
        format!("{} · {last}  {progress}", self.plan.label())
    }

    /// Record a step only once the OS accepted it, including the final click
    /// for a multi-frame pointer path. Never remember a proposed but stale step.
    pub fn record(&mut self, decision: Decision) {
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
                Ok(result) => result?,
                Err(mpsc::TryRecvError::Empty) => {
                    ensure!(
                        task.frame.time.elapsed() < Duration::from_secs(12),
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
            if task.size != size
                || task.frame.time.elapsed() > Duration::from_secs(10)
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
            if let Err(reason) = self.plan.validate(&decision.action) {
                return Ok(Some(Decision {
                    progress: self.progress.clone(),
                    action: Action::Stop {
                        reason: reason.into(),
                    },
                }));
            }
            self.stale = 0;
            if !matches!(
                decision.action,
                Action::Done { .. } | Action::Airborne | Action::FlightReady
            ) {
                if self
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
