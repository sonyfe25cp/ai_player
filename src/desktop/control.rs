//! The switch owns the input capability. Disarming drops both the window
//! binding and its plan, so reopening can never replay an old instruction.
mod boarding;
mod npc;
mod npc_hover;
mod steering;
use super::{
    ACCENT, App, MUTED, Mood,
    capture::{DialogAction, QuestionFrame, Session, Snapshot},
    egui,
    flight_master::FlightMaster,
    game_input::{Action, GameWindow, PlayerInput, skill_key, valid_key},
    motion::Profile,
    pilot::{self, Model, Pilot},
    pointer::Pointer,
    quest::DialogCheck,
    settings_path,
};
use anyhow::{Context, Result, ensure};
use azeroth_companion::{
    assistant::{
        self,
        pilot::{Action as Proposal, Decision, DialogButton},
    },
    game::{Experience, Status, skills},
    orders::{self, Direction, GameRequest, Order},
    realtime::VideoFrame,
};
use boarding::Boarding;
use npc::{LocalClick, Retry};
use serde::{Deserialize, Serialize};
use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};
use steering::{Travel, Update};

#[derive(Serialize, Deserialize)]
#[serde(default)]
struct Keys {
    find: String,
    attack: String,
    interact: String,
    map: String,
    journal: String,
    slots: String,
    spells: String,
    class: String,
    profile: String,
    turn_ms: u64,
}

impl Default for Keys {
    fn default() -> Self {
        Self {
            find: "Tab".into(),
            attack: "1".into(),
            interact: String::new(),
            map: "M".into(),
            journal: "L".into(),
            slots: "1234".into(),
            spells: String::new(),
            class: String::new(),
            profile: String::new(),
            turn_ms: 800,
        }
    }
}

impl Keys {
    fn validate(&self) -> Result<()> {
        ensure!(
            (100..=800).contains(&self.turn_ms),
            "转身时长应为 100 到 800 毫秒"
        );
        ensure!(
            self.slots.len() <= 10 && self.slots.chars().all(|c| c.is_ascii_digit()),
            "技能槽只填写数字，例如 1234"
        );
        ensure!(
            self.class.is_empty() || skills::combat_id(&self.class).is_some(),
            "请选择有效的战斗职业"
        );
        let mut mapped = std::collections::HashSet::new();
        for row in self
            .spells
            .split([',', '，'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let (key, name) = row
                .split_once('=')
                .context("技能格式如 1=技能名，2=技能名")?;
            let key = key.trim();
            ensure!(
                key.len() == 1
                    && self.slots.contains(key)
                    && mapped.insert(key)
                    && (1..=24).contains(&name.trim().chars().count())
                    && name.chars().all(|c| c.is_alphanumeric() || c == ' '),
                "请核对技能名，每个数字只能对应一个已允许的技能槽"
            );
        }
        let mut unique = std::collections::HashSet::new();
        for (key, required) in [
            (&self.find, true),
            (&self.attack, true),
            (&self.interact, false),
            (&self.map, false),
            (&self.journal, false),
        ] {
            if !required && key.trim().is_empty() {
                continue;
            }
            ensure!(valid_key(key), "请检查游戏按键，每项填写一个有效按键。");
            ensure!(
                unique.insert(key.trim().to_ascii_uppercase()),
                "不同操作请设置不同的按键。"
            );
        }
        Ok(())
    }

    fn profile(&self) -> Result<Profile> {
        let path = self.profile.trim().trim_matches('"');
        if path.is_empty() {
            return Ok(Profile::default());
        }
        let path = Path::new(path);
        ensure!(
            path.is_absolute() && !path.to_string_lossy().starts_with(r"\\"),
            "请填写本机轨迹文件的完整路径"
        );
        Profile::load(path)
    }

    fn save(&self) -> Result<()> {
        self.validate()?;
        self.profile()?;
        let path = settings_path()
            .context("找不到本地设置目录")?
            .with_file_name("game-keys.json");
        std::fs::create_dir_all(path.parent().context("无法保存按键")?)?;
        std::fs::write(path, serde_json::to_vec_pretty(self)?)?;
        Ok(())
    }
}

struct Armed {
    window: GameWindow,
    model: Option<Model>,
    decision_reported: bool,
    profile: Profile,
    id: usize,
    running: Option<Running>,
    retry: Option<Retry>,
    previous: String,
}

impl Armed {
    fn cancel_order(&mut self, session: Option<&Session>) {
        self.window.end_order();
        self.running = None;
        self.retry = None;
        if let Some(session) = session {
            session.set_dialog_ocr(false);
            session.set_game_ocr(false);
        }
    }
}

struct Running {
    order: Order,
    issued: Instant,
    // None means we are waiting for the user to return to the game.
    after: Option<Instant>,
    adjusting_view: bool,
    ai: Option<Pilot>,
    npc: Option<LocalClick>,
    click: Option<Click>,
    travel: Option<Travel>,
    last_dialog: Option<(String, DialogButton)>,
    // Only a verified hand-in can start a short local continuation.
    follow_until: Option<Instant>,
}

const SLOT_DISABLED: &str = "该技能槽未获授权，未发送按键。请在「游戏按键」里核对允许的技能槽。";
const MODEL_REQUIRED: &str = "请在「设置 → 模型接入」配置看图模型，接入后重新打开「授权操作」。";
const VIEW_SETTLE: Duration = Duration::from_millis(150);

impl Running {
    fn new(
        order: Order,
        text: &str,
        previous: &str,
        has_vision_model: bool,
        focused: bool,
        keys: &Keys,
    ) -> Result<Self, &'static str> {
        match order {
            Order::Goal if !has_vision_model => return Err(MODEL_REQUIRED),
            Order::Interact if keys.interact.trim().is_empty() => {
                return Err("请先在游戏按键里设置与目标互动键。");
            }
            Order::Map if keys.map.trim().is_empty() => return Err("请先在游戏按键里设置地图键。"),
            Order::Journal if keys.journal.trim().is_empty() => {
                return Err("请先在游戏按键里设置任务日志键。");
            }
            Order::ClickAgain => return Err(npc::NEED_TARGET),
            Order::Cast(slot) if skill_key(&keys.slots, slot).is_none() => {
                return Err(SLOT_DISABLED);
            }
            Order::Stop => return Err("停止指令不能排队执行。"),
            _ => {}
        }
        let now = Instant::now();
        // Direct requests never grant an open-ended vision task.
        let ai =
            (order == Order::Goal).then(|| Pilot::new(text.trim().to_owned(), previous.to_owned()));
        Ok(Self {
            order,
            issued: now,
            after: focused.then_some(now),
            adjusting_view: false,
            ai,
            npc: LocalClick::from_order(order, text)?,
            click: None,
            travel: None,
            last_dialog: None,
            follow_until: None,
        })
    }

    fn pause_for_view_change(&mut self, now: Instant) {
        self.after = Some(now + VIEW_SETTLE);
        if self.adjusting_view {
            return;
        }
        self.adjusting_view = true;
        self.click = None;
        self.follow_until = None;
        if let Some(npc) = &mut self.npc {
            npc.refresh_view();
        }
        if let Some(ai) = &mut self.ai {
            if self.travel.take().is_some() {
                ai.approach_finished("视角调整");
            }
            ai.refresh_view(now);
        }
    }
}

fn tap_once(order: Order, keys: &Keys, send: impl FnOnce(&str) -> Result<()>) -> Result<String> {
    let (label, key) = match order {
        Order::Jump => ("跳跃", "Space"),
        Order::NextTarget => ("切换目标", keys.find.trim()),
        Order::Interact => ("互动", keys.interact.trim()),
        Order::Map => ("地图", keys.map.trim()),
        Order::Journal => ("任务日志", keys.journal.trim()),
        Order::Attack => ("攻击", keys.attack.trim()),
        Order::Cast(slot) => ("技能", skill_key(&keys.slots, slot).context(SLOT_DISABLED)?),
        _ => anyhow::bail!("该指令不能用单次按键执行"),
    };
    send(key)?;
    Ok(format!("已发送{label}按键 {key}。"))
}

fn move_once(
    direction: Direction,
    turn_ms: u64,
    hold: impl FnOnce(&str, Duration) -> Result<()>,
) -> Result<String> {
    let (label, key, ms) = match direction {
        Direction::Forward => ("前进", "W", 500),
        Direction::Backward => ("后退", "S", 500),
        Direction::TurnLeft => ("左转", "A", 200),
        Direction::TurnRight => ("右转", "D", 200),
        Direction::TurnAround => ("向后转", "D", turn_ms),
        Direction::StrafeLeft => ("左移", "Q", 500),
        Direction::StrafeRight => ("右移", "E", 500),
    };
    hold(key, Duration::from_millis(ms))?;
    if direction == Direction::TurnAround {
        return Ok(format!(
            "已按转身设置发送 {key}（{ms} 毫秒），实际朝向取决于游戏键位和转速。"
        ));
    }
    Ok(format!("已发送{label}按键 {key}（{ms} 毫秒）。"))
}

enum Aim {
    Scene {
        original: Arc<VideoFrame>,
        size: (u32, u32),
        point: (u16, u16),
        master: Option<FlightMaster>,
    },
    Dialog(DialogCheck),
    Flight(Boarding),
}

impl Aim {
    fn check_scene(&self, video: &VideoFrame, size: (u32, u32), starting: bool) -> Result<()> {
        if let Self::Scene {
            original,
            size: initial,
            point,
            ..
        } = self
        {
            ensure!(*initial == size, "场景尺寸已改变，已取消点选");
            ensure!(
                (!starting || original.time.elapsed() < Duration::from_secs(1))
                    && pilot::difference(&original.preview, &video.preview, Some(*point)) <= 22
                    && pilot::difference(&original.preview, &video.preview, None) <= 36,
                PlayerInput::ViewChanged
            );
        }
        Ok(())
    }
}

struct Click {
    decision: Decision,
    aim: Aim,
    path: Option<Pointer>,
    arrived: Option<Instant>,
}

impl Click {
    fn new(decision: Decision, aim: Aim) -> Self {
        Self {
            decision,
            aim,
            path: None,
            arrived: None,
        }
    }

    fn prepare(
        &mut self,
        window: &GameWindow,
        profile: &Profile,
        captured: &QuestionFrame,
        frame: Option<&Snapshot>,
    ) -> Result<Option<(Instant, Action<'static>)>> {
        let now = Instant::now();
        let video = &captured.video;
        let size = captured.original.dimensions();
        self.aim.check_scene(video, size, self.path.is_none())?;
        if let Aim::Scene {
            master: Some(master),
            ..
        } = &self.aim
        {
            ensure!(
                master.still_visible(&captured.original),
                PlayerInput::ViewChanged
            );
        }
        if let Aim::Flight(boarding) = &self.aim {
            boarding.check_map(captured, self.path.is_none())?;
        }
        if self.path.is_none() {
            let dest = match &mut self.aim {
                Aim::Scene { point: (x, y), .. } => (
                    u32::from(*x) * (size.0 - 1) / 1000,
                    u32::from(*y) * (size.1 - 1) / 1000,
                ),
                Aim::Dialog(check) => {
                    let Some(dest) = check.observe(frame, size, now)? else {
                        return Ok(None);
                    };
                    dest
                }
                Aim::Flight(boarding) => boarding.pixel(),
            };
            self.path = Some(Pointer::start(profile, window, size, dest)?);
        }
        let path = self.path.as_mut().expect("validated pointer path");
        if !path.tick(window, size)? {
            return Ok(None);
        }
        let arrived = *self.arrived.get_or_insert_with(Instant::now);
        let timeout = if matches!(self.aim, Aim::Flight(_)) {
            6
        } else {
            3
        };
        ensure!(
            arrived.elapsed() < Duration::from_secs(timeout),
            "等待点击复核超时"
        );
        if video.time <= arrived {
            return Ok(None);
        }
        let (x, y) = path.destination();
        if let Aim::Dialog(check) = &self.aim {
            let Some(frame) = frame.filter(|f| f.time > arrived) else {
                return Ok(None);
            };
            check.verify(frame, size, (x, y))?;
            let dialog = frame.dialog.as_ref().context("缺少面板截图，未点击")?;
            let point = ((x * 1000 / size.0) as u16, (y * 1000 / size.1) as u16);
            ensure!(
                pilot::difference(&dialog.video.preview, &video.preview, Some(point)) <= 22,
                "对话面板已变化，未点击"
            );
        }
        if let Aim::Flight(boarding) = &mut self.aim
            && !boarding.ready(captured, arrived)?
        {
            return Ok(None);
        }
        Ok(Some((arrived, self.button_at((x, y), size))))
    }

    fn button_at(&self, (x, y): (u32, u32), (width, height): (u32, u32)) -> Action<'static> {
        if matches!(self.decision.action, Proposal::Npc { .. }) {
            Action::RightClick {
                x,
                y,
                width,
                height,
            }
        } else {
            Action::Click {
                x,
                y,
                width,
                height,
            }
        }
    }
}

pub(super) struct Control {
    keys: Keys,
    armed: Option<Armed>,
    experience: std::collections::BTreeMap<&'static str, Experience>,
    status: String,
}

impl Default for Control {
    fn default() -> Self {
        let keys = settings_path()
            .and_then(|path| std::fs::read(path.with_file_name("game-keys.json")).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self {
            keys,
            armed: None,
            experience: Default::default(),
            status: String::new(),
        }
    }
}

fn current(session: &Session) -> Result<QuestionFrame> {
    ensure!(!session.ended(), "捕捉已停止");
    session
        .question_frame()
        .filter(|f| f.video.time.elapsed() < Duration::from_secs(1))
        .context("请等待新的游戏画面")
}

impl App {
    pub(super) fn toggle_control(&mut self) {
        if self.control.enabled() {
            self.disable_control("已关闭授权，原指令不会恢复。");
        } else if let Err(error) = self.enable_control() {
            self.control.status = format!("未能授权操作 · {error}");
            self.caption("溪灯  /  游戏操作", self.control.status.clone());
        }
    }

    fn enable_control(&mut self) -> Result<()> {
        ensure!(
            self.options.game == azeroth_companion::model::GAME,
            "当前游戏仅支持观察和问答"
        );
        self.control.keys.validate()?;
        let profile = self.control.keys.profile()?;
        let choice = self.selection.as_ref().context("请选择魔兽世界窗口")?;
        let session = self.session.as_ref().context("请先开始捕捉")?;
        ensure!(choice.id == session.window_id(), "请选择正在捕捉的游戏窗口");
        current(session)?;
        let window = GameWindow::bind(choice)?;
        self.authorize_window(window, choice.id, profile);
        Ok(())
    }

    fn authorize_window(&mut self, window: GameWindow, id: usize, profile: Profile) {
        let model = self.control_model();
        self.control.status = match &model {
            Ok(_) => {
                "切回游戏并关闭聊天框，可说「附近杀怪」「回去交任务」「坐飞机去暴风城」".into()
            }
            Err(error) => format!("本机键鼠已可用。看图执行暂不可用 · {error}"),
        };
        self.control.armed = Some(Armed {
            window,
            profile,
            model: model.ok(),
            decision_reported: false,
            id,
            previous: String::new(),
            running: None,
            retry: None,
        });
        self.cancel_input();
    }

    fn control_model(&self) -> Result<Model> {
        ensure!(self.has_model(), "请在「模型接入」配置看图模型");
        let (settings, http) = self.model_settings()?;
        assistant::endpoint_for(&settings.endpoint, http)?;
        ensure!(!settings.model.trim().is_empty(), "请填写视觉模型名");
        let keys = &self.control.keys;
        Ok(Model {
            settings,
            http,
            slots: keys.slots.clone(),
            spells: keys.spells.clone(),
            class: keys.class.clone(),
            language: self.options.language,
            skills: self.skill_library.selection(),
            interact: !keys.interact.trim().is_empty(),
            attack: keys.attack.clone(),
            map: !keys.map.trim().is_empty(),
            journal: !keys.journal.trim().is_empty(),
        })
    }

    pub(super) fn disable_control(&mut self, reason: &str) {
        if self.control.armed.take().is_some() {
            if let Some(session) = &self.session {
                session.set_dialog_ocr(false);
                session.set_game_ocr(false);
            }
            self.cancel_input();
            self.control.status = reason.into();
        }
    }

    fn game_feedback(&mut self, context: &egui::Context, message: String) {
        self.caption("溪灯  /  游戏操作", message.clone());
        // Starting TTS cancels the microphone. Keep it open for the next
        // command (especially Stop) while continuous control is active.
        if self.mood == Mood::Idle && !(self.control.enabled() && self.input.continuous()) {
            self.say(context, message);
        }
    }

    pub(super) fn game_request(&self, text: &str) -> Option<GameRequest> {
        if self.options.game != azeroth_companion::model::GAME
            || azeroth_companion::timeline::model_review_request(text).is_some()
            || azeroth_companion::timeline::ReviewQuery::parse(text).is_some()
        {
            return None;
        }
        orders::classify_desktop(text).or_else(|| {
            self.control
                .armed
                .as_ref()?
                .running
                .as_ref()?
                .ai
                .as_ref()?
                .destination_reply(text)
                .map(|_| GameRequest::Command(Order::Goal))
        })
    }

    pub(super) fn game_command(
        &mut self,
        context: &egui::Context,
        text: &str,
        request: GameRequest,
    ) {
        if request == GameRequest::Command(Order::ClickAgain)
            && let Some(armed) = &mut self.control.armed
        {
            if armed.running.as_ref().is_some_and(|run| run.npc.is_some()) {
                self.game_feedback(context, self.control.status.clone());
            } else if let Some(retry) = armed.retry.take().filter(Retry::fresh) {
                // Rebuild the unsent player request. Never reuse a position or model reply.
                self.game_command(context, &retry.text, GameRequest::Command(retry.order));
            } else {
                self.game_feedback(context, npc::NEED_TARGET.into());
            }
            return;
        }
        self.control.forget_click();
        let GameRequest::Command(parsed) = request else {
            // A clarification must neither grant permission nor replace a goal.
            let message = match &self.control.armed {
                None => "游戏操作已关闭。请在捕捉后打开右上角的「授权操作」。",
                Some(_) if request == GameRequest::SkillSlotNeeded => {
                    "未发送按键。请说出技能编号，例如「用技能2」。第十格对应数字键 0。"
                }
                Some(armed)
                    if armed
                        .running
                        .as_ref()
                        .and_then(|r| r.ai.as_ref())
                        .is_some_and(Pilot::paused) =>
                {
                    "正在等你说目的站名。核对站名后搭乘会花费游戏币。"
                }
                Some(armed) if armed.running.as_ref().is_some_and(|r| r.after.is_none()) => {
                    "可以，正在等你切回游戏。请先关闭游戏聊天框。"
                }
                Some(armed) if armed.running.is_some() => {
                    "可以，正在执行上一条指令。说出新目标就能换指令。"
                }
                Some(armed) if armed.model.is_some() => {
                    "可以。直接说方向或目标，比如「往前走」或「去找尸体」。"
                }
                Some(_) => "可以按方向移动。请说「往前走」或「左转」。自动寻路需要接入看图模型。",
            };
            self.game_feedback(context, message.into());
            return;
        };
        let enabled = self.control.enabled();
        if parsed == Order::Stop {
            self.disable_control("已按指令关闭游戏操作。");
        }
        if enabled {
            self.cancel_agent_answer();
        }
        self.stop_speech();
        self.interrupt_agent();
        let response = match parsed {
            Order::Stop => "已停止，游戏操作已关闭。".to_owned(),
            order => match &mut self.control.armed {
                None => "游戏操作已关闭。请先开始捕捉，打开右上角的「授权操作」，再发指令。".into(),
                Some(armed) if armed.window.stop_requested() => {
                    self.disable_control("已急停。");
                    "已急停，游戏操作已关闭。".into()
                }
                Some(armed) if !armed.window.is_foreground() && !context.input(|i| i.focused) => {
                    "请先切回游戏，再说一次指令。".into()
                }
                Some(armed) => {
                    let focused = armed.window.is_foreground();
                    if order == Order::Goal
                        && let Some(run) = &mut armed.running
                        && let Some(ai) = &mut run.ai
                        && let Some(name) = ai.destination_reply(text)
                    {
                        ai.set_destination(name);
                        run.issued = Instant::now();
                        if run.travel.take().is_some() {
                            armed.window.cancel_hold();
                            ai.approach_finished("目的站已更新");
                            run.after = Some(Instant::now() + Duration::from_millis(60));
                        }
                        if !focused {
                            armed.window.cancel_hold();
                            run.click = None;
                            if let Some(session) = &self.session {
                                session.set_dialog_ocr(false);
                            }
                            run.after = None;
                        } else {
                            run.after = Some(run.after.unwrap_or(run.issued).max(run.issued));
                        }
                        self.control.status = ai.briefing();
                        if !focused {
                            self.control
                                .status
                                .push_str("。请在十五秒内切回游戏，关闭聊天框。");
                        }
                        self.game_feedback(context, self.control.status.clone());
                        return;
                    }
                    // A new instruction supersedes the old one even when it
                    // turns out to need an unavailable key or model.
                    armed.cancel_order(self.session.as_ref());
                    let run = Running::new(
                        order,
                        text,
                        &armed.previous,
                        armed.model.is_some(),
                        focused,
                        &self.control.keys,
                    );
                    let reply = match run {
                        Err(message) => message.to_owned(),
                        Ok(mut run) => {
                            if let Some(ai) = &mut run.ai {
                                ai.learn(self.control.experience.get(ai.skill()));
                            }
                            let mut message =
                                run.ai.as_ref().map(Pilot::briefing).unwrap_or_default();
                            armed.running = Some(run);
                            if !focused {
                                message.push_str(" 请在十五秒内切回游戏，关闭聊天框。");
                            } else if order != Order::Goal {
                                // Report only the actual dispatch, after the next fresh frame.
                                self.control.status = "已识别指令，正在等待新画面。".into();
                                return;
                            }
                            message
                        }
                    };
                    self.control.status = reply.clone();
                    reply
                }
            },
        };
        self.game_feedback(context, response);
    }

    pub(super) fn poll_control(&mut self, context: &egui::Context) {
        if self.control.armed.is_none() {
            return;
        }
        let mut model_decision = false;
        let tick = self.control.tick(
            self.session.as_ref(),
            super::current_snapshot(self.session.as_ref(), self.snapshot.as_deref()),
            self.options.language,
            context,
            &mut model_decision,
        );
        // The binding owns the exact model snapshot and is discarded on
        // configuration changes. Keep persistence out of the input path.
        if model_decision
            && tick.is_ok()
            && let Some(armed) = &mut self.control.armed
            && !armed.decision_reported
        {
            armed.decision_reported = true;
            self.note_model_use(crate::desktop::providers::Capability::Decision);
        }
        match tick {
            Ok(false) => (),
            Ok(true) => self.game_feedback(context, self.control.status.clone()),
            Err(error) => {
                if let Some(input) = error.downcast_ref::<PlayerInput>()
                    && let Some(armed) = &mut self.control.armed
                {
                    match input {
                        PlayerInput::Keyboard(_) => armed.cancel_order(self.session.as_ref()),
                        PlayerInput::Mouse | PlayerInput::ViewChanged => {
                            armed.window.end_order();
                            if let Some(run) = &mut armed.running {
                                run.pause_for_view_change(Instant::now());
                            }
                            if let Some(session) = &self.session {
                                session.set_dialog_ocr(false);
                                session.set_steering(false);
                            }
                        }
                    }
                    // A real stop or failed key release still invalidates the binding.
                    if !armed.window.stop_requested() {
                        if matches!(input, PlayerInput::Keyboard(_)) {
                            self.control.status = format!(
                                "{error}，已取消当前指令。授权仍开启，请松开按键后重新下达指令。"
                            );
                            self.game_feedback(context, self.control.status.clone());
                        } else if armed.running.is_some() {
                            self.control.status = "等待视角稳定，随后继续当前指令".into();
                            context.request_repaint_after(VIEW_SETTLE);
                        }
                        return;
                    }
                }
                if let Some(ai) = self
                    .control
                    .armed
                    .as_ref()
                    .and_then(|a| a.running.as_ref())
                    .and_then(|r| r.ai.as_ref())
                {
                    ai.count(
                        self.control.experience.entry(ai.skill()).or_default(),
                        Status::Failed,
                    );
                }
                let message = format!("{error}，游戏操作已关闭。");
                self.disable_control(&message);
                self.game_feedback(context, message);
            }
        }
        if let Some(run) = self.control.armed.as_ref().and_then(|a| a.running.as_ref()) {
            if run.ai.is_some() {
                context.request_repaint_after(Duration::from_millis(250));
            }
            // The model worker wakes us on completion. Poll faster only
            // when waiting for a fresh frame or updating a pointer path.
            if run
                .click
                .as_ref()
                .is_some_and(|c| c.path.is_some() && c.arrived.is_none())
            {
                // Animate at the display cadence; a timer here can miss every other vsync.
                context.request_repaint();
            } else if run.travel.is_some() || run.ai.as_ref().is_some_and(Pilot::checking_master) {
                context.request_repaint_after(Duration::from_millis(30));
            } else if run.ai.as_ref().is_some_and(Pilot::paused) {
                context.request_repaint_after(Duration::from_millis(250));
            } else if !run.ai.as_ref().is_some_and(Pilot::waiting_for_model) {
                let delay = run
                    .after
                    .map(|t| t.saturating_duration_since(Instant::now()))
                    .unwrap_or(Duration::from_millis(50));
                context.request_repaint_after(delay.max(Duration::from_millis(20)));
            }
        }
    }

    pub(super) fn game_controls(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            if ui.link("管理 Skill").clicked() {
                self.settings_tab = super::ui::SettingsTab::Skills;
            }
            let n = self.skill_library.active_count();
            if n > 0 {
                ui.colored_label(
                    ACCENT,
                    format!("已启用 {n} 份自定义策略，命中时正文随画面发给模型"),
                );
            } else if self.skill_library.load_error().is_some() {
                ui.colored_label(ACCENT, "自定义库读取失败，当前只使用内置策略");
            } else {
                ui.colored_label(MUTED, "使用内置场景与职业策略");
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("AI 看图执行")
                .on_hover_text(
                    "看图时发送游戏窗口截图、玩家指令、配好的职业与技能、当前场景规则、游戏区域 OCR 读数、验证结果、进度、上一次完成的目标及最近操作。每条最多 100 次、10 分钟。坐飞机会在核对指定站名后花费游戏币。",
                );
            match &self.control.armed {
                Some(armed) => match &armed.model {
                    Some(model) => {
                        ui.colored_label(
                            ACCENT,
                            format!("已授权 · 复杂目标会向 {} 发送游戏画面和指令，可能计费", model.settings.model),
                        )
                        .on_hover_text(&model.settings.endpoint);
                    }
                    None => {
                        ui.colored_label(MUTED, "已授权 · 看图模型暂不可用");
                    }
                },
                None => {
                    ui.colored_label(MUTED, "未授权 · 与本机键鼠共用右上角的「授权操作」");
                }
            }
        });
        if self.control.enabled() {
            ui.colored_label(ACCENT, "已授权操作当前游戏窗口 · Ctrl+Alt+F9 或 F12 急停");
        } else {
            ui.colored_label(
                MUTED,
                "核对下方按键后，开始捕捉并打开右上角的「授权操作」。",
            );
        }
        if !self.control.status.is_empty() {
            ui.colored_label(ACCENT, &self.control.status);
        }
        if !self.control.experience.is_empty() {
            ui.collapsing("本次运行的场景验证统计", |ui| {
                for (name, e) in &self.control.experience {
                    let total = e.verified + e.failed + e.blocked + e.uncertain;
                    ui.label(format!(
                        "{name} · 核实 {}/{} ({:.0}%) · 受阻 {} · 失败 {} · 未确认 {}",
                        e.verified,
                        total,
                        e.verified as f64 * 100.0 / total.max(1) as f64,
                        e.blocked,
                        e.failed,
                        e.uncertain
                    ));
                    ui.colored_label(
                        MUTED,
                        format!(
                            "平均 {:.1} 次看图 · {:.1} 秒",
                            e.decisions as f64 / total.max(1) as f64,
                            e.elapsed_ms as f64 / 1000.0 / total.max(1) as f64
                        ),
                    );
                }
                ui.label(
                    "仅统计已结束的阶段，未核实不计作成功。下次遇到同一场景时会补充核对提示。",
                );
                if ui.button("清空场景统计和提示").clicked() {
                    self.control.experience.clear();
                }
            });
        }
    }

    pub(super) fn key_controls(&mut self, ui: &mut egui::Ui) {
        let keys = &mut self.control.keys;
        super::ui::section(ui, "游戏按键", |ui| {
            ui.label("用自己的话说目标，例如「帮我完成右边追踪的任务，再回去交付」。说「停止操作」可随时中止。");
            ui.add_enabled_ui(self.control.armed.is_none(), |ui| {
                egui::Grid::new("game-bindings").show(ui, |ui| {
                    for (label, value) in [
                        ("选怪", &mut keys.find),
                        ("攻击技能", &mut keys.attack),
                        ("与目标互动", &mut keys.interact),
                        ("地图", &mut keys.map),
                        ("任务日志", &mut keys.journal),
                    ] {
                        ui.label(label);
                        ui.add(egui::TextEdit::singleline(value).hint_text("手动").margin(egui::Margin::symmetric(8, 6)).desired_width(76.).char_limit(5));
                        ui.end_row();
                    }
                });
                ui.label("说「往前走」「后退」「左转」「向右平移」可在本机短按一次。W/S 前后移动，A/D 转向，Q/E 平移。");
                ui.label("看图寻路时，本机可跟踪前方地标，持续按住 W 并用 A/D 微调。单段最多 6 秒，接近、丢失或受阻时松键复核。");
                ui.label("说「用技能2」会按一次数字键 2。0 对应第十格，清空允许的技能槽则禁止施法。");
                ui.horizontal(|ui| {
                    ui.label("允许的技能槽");
                    ui.add(egui::TextEdit::singleline(&mut keys.slots).margin(egui::Margin::symmetric(8, 6)).desired_width(102.).char_limit(10));
                });
                egui::ComboBox::from_label("战斗职业")
                    .selected_text(if keys.class.is_empty() {"自动识别"} else {&keys.class})
                    .show_ui(ui,|ui|{
                        ui.selectable_value(&mut keys.class,String::new(),"自动识别");
                        for &name in skills::CLASSES {ui.selectable_value(&mut keys.class,name.to_string(),name);}
                    });
                ui.label("技能名称（选填，随指令发给看图模型）");
                ui.add(egui::TextEdit::singleline(&mut keys.spells).margin(egui::Margin::symmetric(8, 6)).desired_width(f32::INFINITY).char_limit(260).hint_text("1=技能名，2=技能名"));
                ui.horizontal_wrapped(|ui| {
                    ui.label("向后转 · 按住 D");
                    ui.add(egui::Slider::new(&mut keys.turn_ms, 100..=800).step_by(10.).suffix(" 毫秒"));
                });
                ui.colored_label(MUTED, "按游戏内的转向速度校准。若 D 已改为平移，请先恢复右转键位。");
                ui.label("鼠标轨迹 · Input Motion Profile v1");
                ui.add(egui::TextEdit::singleline(&mut keys.profile).margin(egui::Margin::symmetric(8, 6)).desired_width(f32::INFINITY).hint_text("profile.json 完整路径，留空用平滑轨迹"));
                if ui.button("保存游戏按键").clicked() {
                    self.notice = match keys.save() {
                        Ok(()) => "已保存按键。游戏操作每次启动仍默认关闭。".into(),
                        Err(error) => error.to_string(),
                    };
                }
            });
            ui.colored_label(
                MUTED,
                "关闭游戏操作后可编辑。支持单个字母、数字、Tab、Space、方向键或 F1–F11。",
            );
            ui.label("请核对游戏内键位。互动、地图和任务日志留空时，AI 不会使用对应按键。");
            ui.label("AI 会看图决定路线、目标和技能。自动操作有账号风险，请确认游戏规则允许。");
        });
    }
}

// A fresh, exact-title match can only advance a hand-in. Every resulting
// click still goes through DialogCheck's two readings and arrival check.
fn next_hand_in(previous: DialogButton, visible: DialogAction) -> Option<DialogButton> {
    match (previous, visible) {
        (DialogButton::Quest, DialogAction::Continue(..)) => Some(DialogButton::Continue),
        (DialogButton::Quest | DialogButton::Continue, DialogAction::Complete(..)) => {
            Some(DialogButton::Complete)
        }
        _ => None,
    }
}

impl Control {
    pub(super) fn forget_click(&mut self) {
        if let Some(armed) = &mut self.armed {
            armed.retry = None;
        }
    }

    pub(super) fn switch_hint(&self) -> &'static str {
        if self.enabled() {
            "已授权操作本次捕捉的前台游戏窗口。关闭会立即取消当前指令并释放按键。\n急停 · Ctrl+Alt+F9 或 F12"
        } else {
            "开启本次捕捉窗口的键鼠和 AI 看图执行授权。复杂目标会向已接入的模型发送游戏画面和指令，可能计费。"
        }
    }

    pub(super) fn status_text(&self) -> &str {
        &self.status
    }

    pub fn enabled(&self) -> bool {
        self.armed.is_some()
    }

    pub fn uses_model(&self) -> bool {
        self.armed.as_ref().is_some_and(|a| a.model.is_some())
    }

    pub fn subtitle(&self) -> Option<&str> {
        self.armed
            .as_ref()?
            .running
            .as_ref()
            .map(|_| self.status.as_str())
    }

    // One synchronous, guarded dispatch per UI update at most.
    fn tick(
        &mut self,
        session: Option<&Session>,
        frame: Option<&Snapshot>,
        language: &'static str,
        context: &egui::Context,
        model_decision: &mut bool,
    ) -> Result<bool> {
        let Some(armed) = &mut self.armed else {
            return Ok(false);
        };
        ensure!(!armed.window.stop_requested(), "已急停");
        let session = session.context("捕捉已停止")?;
        ensure!(armed.id == session.window_id(), "捕捉窗口已变化");
        let captured = current(session)?;
        armed.window.check_interruption()?;
        let video = captured.video.clone();
        let size = captured.original.dimensions();
        let Some(run) = &mut armed.running else {
            return Ok(false);
        };
        let now = Instant::now();
        if run.ai.as_ref().is_some_and(Pilot::paused) {
            ensure!(
                armed.window.is_foreground() || context.input(|i| i.focused),
                "已切出游戏"
            );
            ensure!(
                run.after
                    .is_some_and(|t| t.elapsed() < Duration::from_secs(60)),
                "等待目的站名超时"
            );
            return Ok(false);
        }
        if run.after.is_none() {
            ensure!(
                now.duration_since(run.issued) < Duration::from_secs(15),
                "等待切回游戏超时"
            );
            if !armed.window.is_foreground() {
                return Ok(false);
            }
            run.after = Some(now);
        }
        ensure!(armed.window.is_foreground(), "已切出游戏");
        if let Some(ai) = &run.ai {
            ensure!(now < ai.deadline(), "已到单条指令的十分钟上限");
        }
        ensure!(!armed.window.mouse_in_use(), PlayerInput::Mouse);
        if run.adjusting_view {
            if run.after.is_some_and(|after| video.time <= after) {
                return Ok(false);
            }
            armed.window.cursor(size.0, size.1)?;
            run.adjusting_view = false;
            if let Some(ai) = &mut run.ai {
                ai.refresh_view(run.after.unwrap_or(now));
            }
        }
        let mut terminal = None;
        if let Some(ai) = &mut run.ai {
            session.set_game_ocr(true);
            session.set_steering(
                ai.checking_master() || run.click.is_some() || armed.window.holding(),
            );
            let mut interrupted = false;
            for (time, sample) in session.game_observations() {
                ai.observe(time, sample);
                // Don't let a second, incomplete HUD sample hide an earlier
                // dialog or arrival signal from this same batch.
                interrupted |= run
                    .travel
                    .as_ref()
                    .is_some_and(|t| ai.validate(&t.action).is_err());
            }
            // Evidence must preempt an active hold, including ordinary timed
            // moves. Waiting for key-up first can overshoot a destination.
            terminal = ai.terminal();
            if terminal.is_none() && ai.incoming_combat() {
                if run.travel.take().is_some() {
                    armed.window.cancel_hold();
                    ai.approach_finished("进入被动战斗，优先还击");
                }
                if run
                    .click
                    .as_ref()
                    .is_some_and(|click| matches!(click.decision.action, Proposal::Point { .. }))
                {
                    run.click = None;
                }
            }
            if terminal.is_some() || ai.arrival_pending() {
                armed.window.cancel_hold();
                if run.travel.take().is_some() {
                    ai.approach_finished("收到阶段核对信号");
                }
                run.click = None;
                if terminal.is_none() {
                    self.status = ai.status();
                    run.after = Some(Instant::now() + Duration::from_millis(60));
                    return Ok(false);
                }
            }
            if run.click.is_none()
                && terminal.is_none()
                && let Some(model) = &armed.model
                && ai.survey_flight(
                    &captured,
                    model.language,
                    armed.window.holding(),
                    run.after.is_some_and(|after| video.time > after),
                    context,
                )
            {
                armed.window.cancel_hold();
                run.after = Some(Instant::now() + Duration::from_millis(60));
                self.status = "看到了候选称号，正在停下核对".into();
                return Ok(false);
            }
            if let Some(travel) = &mut run.travel {
                let update = if !armed.window.holding() {
                    Update::Brake("按键已到期")
                } else if interrupted || ai.validate(&travel.action).is_err() {
                    Update::Brake("场景或目标状态已变化")
                } else {
                    travel.update(&video, size, Instant::now())
                };
                let reason = match update {
                    Update::Wait => return Ok(false),
                    Update::Renew(turn) => {
                        if armed.window.renew_forward(travel.until, turn)? {
                            return Ok(false);
                        }
                        "按键已到期"
                    }
                    Update::Brake(why) => why,
                };
                armed.window.cancel_hold();
                run.travel = None;
                ai.approach_finished(reason);
                self.status = ai.status();
                run.after = Some(Instant::now() + Duration::from_millis(60));
                return Ok(false);
            }
        }
        if armed.window.holding()
            || (terminal.is_none() && run.after.is_some_and(|after| video.time <= after))
        {
            return Ok(false);
        }

        if run.npc.is_some() {
            let result = run.advance_npc(
                &captured,
                language,
                context,
                &armed.window,
                &armed.profile,
                &mut self.status,
            )?;
            let Some(outcome) = result else {
                return Ok(false);
            };
            self.status = match outcome {
                npc::Outcome::Sent(message) => message,
                npc::Outcome::Missed(message, retry) => {
                    armed.retry = Some(retry);
                    message
                }
            };
            armed.running = None;
            return Ok(true);
        }
        let Some(ai) = &mut run.ai else {
            self.status = if let Order::Move(direction) = run.order {
                move_once(direction, self.keys.turn_ms, |key, duration| {
                    armed.window.hold(key, duration)
                })?
            } else {
                tap_once(run.order, &self.keys, |key| {
                    armed.window.send(Action::Key(key))
                })?
            };
            armed.running = None;
            return Ok(true);
        };
        if terminal.is_some() {
            run.click = None;
            run.follow_until = None;
            session.set_dialog_ocr(false);
        }
        if let Some(click) = &mut run.click {
            ai.validate(&click.decision.action)?;
            let Some((_, action)) =
                click.prepare(&armed.window, &armed.profile, &captured, frame)?
            else {
                return Ok(false);
            };
            armed.window.send(action)?;
            let click = run.click.take().expect("completed click");
            if let Proposal::Dialog { title, button } = &click.decision.action {
                run.last_dialog = Some((title.clone(), *button));
                if ai.turning_in() && matches!(button, DialogButton::Quest | DialogButton::Continue)
                {
                    run.follow_until = Some(Instant::now() + Duration::from_secs(2));
                }
            }
            if matches!(click.aim, Aim::Dialog(_)) {
                session.set_dialog_ocr(run.follow_until.is_some());
            }
            ai.record(click.decision);
            self.status = ai.status();
            run.after = Some(Instant::now() + Duration::from_millis(150));
            return Ok(false);
        }
        let model = armed.model.as_ref().context("看图授权已过期")?;
        let mut follow = None;
        if let Some(until) = run.follow_until {
            if now < until {
                let next = run.last_dialog.as_ref().and_then(|(title, button)| {
                    let f = frame.filter(|f| f.frame_size == size && Some(f.time) > run.after)?;
                    let visible = f.dialog.as_ref()?.panel.action(title)?;
                    let button = next_hand_in(*button, visible)?;
                    Some(Decision {
                        action: Proposal::Dialog {
                            title: title.clone(),
                            button,
                        },
                        progress: String::new(),
                    })
                });
                if next.is_none() {
                    return Ok(false);
                }
                follow = next;
            } else {
                session.set_dialog_ocr(false);
            }
            run.follow_until = None;
        }
        let pending = ai.waiting_for_model();
        let mut decision = if let Some(d) = terminal.or(follow) {
            ai.validate(&d.action)?;
            d
        } else if let Some(d) = ai.propose(model, armed.id, &video, size, context)? {
            // A local OCR failure or a rejected proposal can also yield Stop.
            *model_decision = pending && !matches!(d.action, Proposal::Stop { .. });
            d
        } else {
            self.status = ai.status();
            return Ok(false);
        };
        ai.refine_approach(&mut decision);
        // A corrected torso point must still pass the ordinary phase and
        // duplicate-action checks before starting the pointer.
        ai.validate(&decision.action)?;
        let mut delay = Duration::from_millis(150);
        match &decision.action {
            Proposal::Approach { x, y } => {
                let Some(travel) = Travel::start(
                    &video,
                    size,
                    (*x, *y),
                    self.keys.turn_ms,
                    Instant::now(),
                    ai.deadline(),
                ) else {
                    ai.approach_unavailable();
                    self.status = "无法稳定跟踪地标，未按键，正在重新观察".into();
                    run.after = Some(Instant::now());
                    return Ok(false);
                };
                armed.window.start_forward(travel.until)?;
                session.set_steering(true);
                run.travel = Some(travel);
                delay = Duration::ZERO;
            }
            Proposal::Move { key, ms } => {
                let duration = Duration::from_millis(*ms);
                armed.window.hold(key, duration)?;
                session.set_steering(true);
                // Observe the first fresh frame after the key has been
                // released and the camera has had time to settle.
                delay = duration + Duration::from_millis(60);
            }
            Proposal::Cast { slot } => {
                let key = skill_key(&self.keys.slots, *slot).context(SLOT_DISABLED)?;
                armed.window.send(Action::Key(key))?;
            }
            Proposal::Jump => armed.window.send(Action::Key("Space"))?,
            Proposal::Target => {
                armed.window.send(Action::Key(self.keys.find.trim()))?;
                delay = Duration::from_millis(80);
            }
            Proposal::Attack => armed.window.send(Action::Key(self.keys.attack.trim()))?,
            Proposal::Interact => armed.window.send(Action::Key(self.keys.interact.trim()))?,
            Proposal::Map => armed.window.send(Action::Key(self.keys.map.trim()))?,
            Proposal::Journal => armed.window.send(Action::Key(self.keys.journal.trim()))?,
            Proposal::Point { x, y } | Proposal::Npc { x, y } => {
                self.status = "正在移向场景目标，点击前将复核画面".into();
                let aim = Aim::Scene {
                    original: video,
                    size,
                    point: (*x, *y),
                    master: ai.master(),
                };
                run.click = Some(Click::new(decision, aim));
                return Ok(false);
            }
            Proposal::Dialog { title, button } => {
                ensure!(
                    !run.last_dialog
                        .as_ref()
                        .is_some_and(|(t, b)| t == title && b == button),
                    "尚未确认面板变化，已阻止重复点击"
                );
                self.status = format!("正在核对任务「{title}」与面板按钮");
                session.set_dialog_ocr(true);
                let aim = Aim::Dialog(DialogCheck::new(title.clone(), *button, Instant::now()));
                run.click = Some(Click::new(decision, aim));
                return Ok(false);
            }
            Proposal::FlightService => {
                self.status = "正在核对飞行管理员的搭乘选项".into();
                session.set_dialog_ocr(true);
                let aim = Aim::Dialog(DialogCheck::flight_service(now));
                run.click = Some(Click::new(decision, aim));
                return Ok(false);
            }
            Proposal::FlightReady => {
                session.set_steering(false);
                ai.record(decision);
                run.after = Some(now);
                self.status =
                    "航线图已打开，要飞到哪个站？请在一分钟内说站名，搭乘会花费游戏币。".into();
                return Ok(true);
            }
            Proposal::Flight { destination, x, y } => {
                self.status = format!("正在悬停核对「{destination}」，站名一致才会点击");
                let aim = Aim::Flight(Boarding::new(captured, (*x, *y), destination.clone()));
                run.click = Some(Click::new(decision, aim));
                return Ok(false);
            }
            Proposal::Airborne => delay = Duration::from_secs(5),
            Proposal::Wait => delay = Duration::from_millis(700),
            Proposal::Done { reason } => {
                let status = ai.outcome();
                ai.count(self.experience.entry(ai.skill()).or_default(), status);
                if ai.advance(reason) {
                    ai.learn(self.experience.get(ai.skill()));
                    run.last_dialog = None;
                    self.status = ai.briefing();
                    run.after = Some(Instant::now());
                    return Ok(true);
                }
                if status == Status::Verified {
                    armed.previous = ai.completion(&decision.progress, reason);
                    self.status = format!("本机已核实 · {reason}");
                } else {
                    self.status = format!("AI 报告结果，本机未能核实，已停下 · {reason}");
                }
                session.set_game_ocr(false);
                session.set_dialog_ocr(false);
                armed.running = None;
                return Ok(true);
            }
            Proposal::Stop { reason } => {
                ai.count(self.experience.entry(ai.skill()).or_default(), ai.outcome());
                session.set_game_ocr(false);
                session.set_dialog_ocr(false);
                self.status = format!("AI 已停下 · {reason}");
                armed.running = None;
                return Ok(true);
            }
        }
        ai.record(decision);
        self.status = ai.status();
        run.after = Some(Instant::now() + delay);
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Control {
        pub(in crate::desktop) fn arm_inert_order(&mut self) {
            self.armed = Some(Armed {
                window: GameWindow::inert(),
                model: None,
                decision_reported: false,
                retry: None,
                profile: Profile::default(),
                id: 0,
                running: Some(
                    Running::new(Order::Jump, "跳一下", "", false, false, &self.keys).unwrap(),
                ),
                previous: String::new(),
            });
        }
    }

    #[test]
    fn manual_switch_drops_the_order_and_old_speech() {
        let mut app = App::new();
        app.control.arm_inert_order();
        let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        app.listening_cancel = Some(cancelled.clone());
        app.toggle_control();
        assert!(!app.control.enabled() && app.control.subtitle().is_none());
        assert!(cancelled.load(std::sync::atomic::Ordering::Relaxed));
    }

    #[test]
    fn authorizing_a_window_uses_the_configured_model_without_a_separate_switch() {
        let mut app = App::new();
        app.models = super::super::providers::Models::new(true);
        app.settings = assistant::Settings {
            endpoint: "http://127.0.0.1:12345/v1".into(),
            model: String::new(),
            key: String::new(),
        };
        app.authorize_window(GameWindow::inert(), 0, Profile::default());
        assert!(app.control.enabled() && !app.control.uses_model());
        assert!(app.control.status_text().contains("请填写视觉模型名"));
        app.toggle_control();

        app.settings.model = "vision-model".into();
        for _ in 0..2 {
            app.authorize_window(GameWindow::inert(), 0, Profile::default());
            assert!(app.control.enabled() && app.control.uses_model());
            app.toggle_control();
            assert!(!app.control.enabled() && !app.control.uses_model());
        }

        app.authorize_window(GameWindow::inert(), 0, Profile::default());
        app.disable_control("已急停。");
        assert!(!app.control.enabled() && !app.control.uses_model());
    }

    #[test]
    fn direct_movement_uses_one_bounded_hold_even_when_vision_is_enabled() {
        for (text, key, ms) in [
            ("哎，控制人物往前走。", "W", 500),
            ("后退", "S", 500),
            ("向左转", "A", 200),
            ("右转", "D", 200),
            ("向后转。", "D", 650),
            ("往左走", "Q", 500),
            ("向右平移", "E", 500),
        ] {
            for vision in [true, false] {
                let order = orders::parse(text).unwrap();
                let run = Running::new(order, text, "", vision, true, &Keys::default()).unwrap();
                assert!(run.ai.is_none() && run.after == Some(run.issued));
                let Order::Move(direction) = run.order else {
                    panic!("{text}")
                };
                let mut sent = None;
                let feedback = move_once(direction, 650, |k, duration| {
                    sent = Some((k.to_owned(), duration));
                    Ok(())
                })
                .unwrap();
                assert_eq!(sent, Some((key.to_owned(), Duration::from_millis(ms))));
                assert!(feedback.contains(key));
            }
        }
        let text = "控制人物往前走到路口再左转";
        let run = Running::new(
            orders::parse(text).unwrap(),
            text,
            "",
            true,
            false,
            &Keys::default(),
        )
        .unwrap();
        assert!(run.ai.is_some() && run.after.is_none());
        assert!(move_once(Direction::Forward, 800, |_, _| anyhow::bail!("已急停")).is_err());
    }

    #[test]
    fn numbered_skills_dispatch_once_locally_and_report_only_successful_input() {
        let keys = Keys {
            slots: "20".into(),
            ..Keys::default()
        };
        for vision in [false, true] {
            for (text, expected) in [("用技能2。", "2"), ("按按技能2。", "2"), ("放技能十", "0")]
            {
                let order = orders::parse(text).unwrap();
                let run = Running::new(order, text, "", vision, true, &keys).unwrap();
                assert!(run.ai.is_none() && run.after == Some(run.issued));
                let mut sent = Vec::new();
                let reply = tap_once(run.order, &keys, |key| {
                    sent.push(key.to_owned());
                    Ok(())
                })
                .unwrap();
                assert_eq!(sent, [expected]);
                assert_eq!(reply, format!("已发送技能按键 {expected}。"));
                assert!(tap_once(run.order, &keys, |_| anyhow::bail!("已急停")).is_err());
            }
            let order = orders::parse("使用技能1").unwrap();
            assert_eq!(
                Running::new(order, "使用技能1", "", vision, false, &keys).err(),
                Some(SLOT_DISABLED)
            );
            assert!(tap_once(order, &keys, |_| panic!("unauthorized key")).is_err());
        }
    }

    #[test]
    fn direct_keys_use_the_configured_binding_and_never_start_a_model() {
        let mut keys = Keys {
            map: "F2".into(),
            journal: "J".into(),
            attack: "3".into(),
            ..Keys::default()
        };
        for (text, expected) in [
            ("打开地图", "F2"),
            ("打开任务日志", "J"),
            ("攻击当前目标", "3"),
        ] {
            let Some(GameRequest::Command(order)) = orders::classify_desktop(text) else {
                panic!("{text}");
            };
            for vision in [false, true] {
                let run = Running::new(order, text, "", vision, true, &keys).unwrap();
                assert!(run.ai.is_none() && run.npc.is_none());
                let mut sent = None;
                tap_once(run.order, &keys, |key| {
                    sent = Some(key.to_string());
                    Ok(())
                })
                .unwrap();
                assert_eq!(sent.as_deref(), Some(expected));
            }
        }
        keys.map.clear();
        keys.journal.clear();
        for order in [Order::Map, Order::Journal] {
            assert!(Running::new(order, "", "", true, true, &keys).is_err());
        }
    }

    #[test]
    fn only_goals_use_vision_and_missing_permissions_never_create_a_run() {
        let keys = Keys {
            interact: "F".into(),
            ..Keys::default()
        };
        let plan = |text, vision, keys: &Keys| {
            Running::new(orders::parse(text).unwrap(), text, "", vision, true, keys)
        };
        for vision in [true, false] {
            for text in ["快点往前走", "跳一下", "切换目标", "与目标互动"] {
                let run = plan(text, vision, &keys).unwrap();
                assert!(run.ai.is_none() && run.after == Some(run.issued), "{text}");
            }
            assert!(plan("与目标互动", vision, &Keys::default()).is_err());
            assert!(plan("快停下", vision, &keys).is_err());
        }
        let goal = "OK已经可以了，快去找尸体。";
        assert!(plan(goal, false, &keys).is_err());
        let ai = plan(goal, true, &keys).unwrap().ai.unwrap();
        assert!(ai.completion("", "").starts_with(goal));
    }

    #[test]
    fn check_scene_before_motion_and_again_before_click() {
        let size = (1920, 1080);
        let now = Instant::now();
        let image = |value, time| {
            Arc::new(VideoFrame {
                seq: 1,
                time,
                preview: image::RgbaImage::from_pixel(160, 90, image::Rgba([value; 4])),
            })
        };
        let view = image(30, now);
        let aim = |original| Aim::Scene {
            original,
            size,
            point: (510, 430),
            master: None,
        };
        assert!(aim(view.clone()).check_scene(&view, size, true).is_ok());
        assert!(
            aim(image(30, now - Duration::from_secs(2)))
                .check_scene(&view, size, true)
                .is_err()
        );
        for starting in [true, false] {
            assert!(
                aim(view.clone())
                    .check_scene(&view, (1600, 900), starting)
                    .is_err()
            );
            assert!(
                aim(view.clone())
                    .check_scene(&image(230, now), size, starting)
                    .is_err()
            );
        }
    }

    #[test]
    fn changing_view_drops_an_unsent_click_but_keeps_the_goal_and_sent_click_guard() {
        let mut run =
            Running::new(Order::Goal, "回去交任务", "", true, true, &Keys::default()).unwrap();
        let title = "任务标题".to_string();
        let now = Instant::now();
        let button = DialogButton::Complete;
        run.last_dialog = Some((title.clone(), DialogButton::Continue));
        run.follow_until = Some(now + Duration::from_secs(2));
        run.click = Some(Click::new(
            Decision {
                action: Proposal::Dialog {
                    title: title.clone(),
                    button,
                },
                progress: String::new(),
            },
            Aim::Dialog(DialogCheck::new(title.clone(), button, now)),
        ));

        run.pause_for_view_change(now);

        assert!(run.adjusting_view && run.click.is_none() && run.follow_until.is_none());
        assert!(run.ai.is_some() && run.order == Order::Goal);
        assert_eq!(run.last_dialog, Some((title, DialogButton::Continue)));
        assert_eq!(run.after, Some(now + VIEW_SETTLE));
    }

    #[test]
    fn local_dialog_chain_can_only_advance_a_hand_in() {
        use DialogButton::*;
        assert_eq!(
            next_hand_in(Quest, DialogAction::Continue(1, 2)),
            Some(Continue)
        );
        for last in [Quest, Continue] {
            assert_eq!(
                next_hand_in(last, DialogAction::Complete(1, 2)),
                Some(Complete)
            );
        }
        for last in [Quest, Accept, Continue, Complete] {
            for blocked in [
                DialogAction::Accept(1, 2),
                DialogAction::Quest(1, 2),
                DialogAction::ChooseReward,
            ] {
                assert_eq!(next_hand_in(last, blocked), None);
            }
        }
        assert_eq!(next_hand_in(Continue, DialogAction::Continue(1, 2)), None);
        assert_eq!(next_hand_in(Complete, DialogAction::Complete(1, 2)), None);
    }

    #[test]
    fn game_orders_while_disarmed_are_not_queued_or_sent_to_chat() {
        let context = egui::Context::default();
        let mut app = App::new();
        app.speech = false;
        assert!(!app.control.enabled() && !app.control.uses_model());
        for text in [
            "OK已经可以了，快去找尸体。",
            "你可以替我移动。",
            "帮我护送走在前面的商人过桥",
            "回去交任务",
            "去附近杀怪",
            "去叫交任务",
            "去坐飞机",
            "先杀怪再去交任务，最后坐飞机去湖畔镇",
            "向左转",
            "用技能2。",
            "按按技能2。",
            "右键点击杜假尔朗德瑞克施救管理员。",
            "你点呀。",
            "右键点击旅店老板",
            "打开地图",
            "施放火球术",
            "停止操作",
        ] {
            app.ask(&context, text.into(), None);
            assert!(app.control.armed.is_none());
            assert!(app.history.is_empty() && app.request_id == 0);
            assert!(app.captions.last().unwrap().1.contains("已关闭"));
        }
        assert!(app.game_request("开启游戏操作").is_none());
        assert!(app.enable_control().is_err());
        assert!(app.control.armed.is_none());
        app.stop_capture();
        assert!(!app.control.enabled() && !app.control.uses_model());
    }

    #[test]
    fn preferences_store_bindings_only_and_reject_invalid_actions() {
        let mut keys = Keys {
            spells: "1=技能名，2=技能名".into(),
            ..Default::default()
        };
        assert!(keys.validate().is_ok());
        let data = serde_json::to_value(&keys).unwrap();
        assert!(data.get("armed").is_none() && data.get("use_ai").is_none());
        keys.attack = "TAB".into();
        assert!(keys.validate().is_err());
        keys.attack = "1".into();
        keys.journal = "M".into();
        assert!(keys.validate().is_err());
        keys.journal.clear();
        keys.interact = "F".into();
        assert!(keys.validate().is_ok());
        keys.spells = "6=火球术".into();
        assert!(keys.validate().is_err());
        keys.spells = "2=火球术，2=寒冰箭".into();
        assert!(keys.validate().is_err());
        keys.profile = "profile.json".into();
        assert!(keys.profile().is_err());
    }
}
