//! The switch owns the input capability. Disarming drops both the window
//! binding and its plan, so reopening can never replay an old instruction.
mod boarding;
use super::{
    ACCENT, App, MUTED, Mood,
    capture::{DialogAction, QuestionFrame, Session, Snapshot},
    egui,
    game_input::{Action, GameWindow, valid_key},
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
use serde::{Deserialize, Serialize};
use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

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
        }
    }
}

impl Keys {
    fn validate(&self) -> Result<()> {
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
    profile: Profile,
    id: usize,
    running: Option<Running>,
    previous: String,
}

struct Running {
    order: Order,
    issued: Instant,
    // None means we are waiting for the user to return to the game.
    after: Option<Instant>,
    ai: Option<Pilot>,
    click: Option<Click>,
    last_dialog: Option<(String, DialogButton)>,
    // Only a verified hand-in can start a short local continuation.
    follow_until: Option<Instant>,
}

impl Running {
    fn new(
        order: Order,
        text: &str,
        previous: &str,
        use_ai: bool,
        focused: bool,
        keys: &Keys,
    ) -> Result<Self, &'static str> {
        match order {
            Order::Goal if !use_ai => {
                return Err(
                    "当前只支持单步按键。请先关闭「允许操作游戏」，接入看图模型并勾选「AI 看图执行」，再开启游戏操作并重说指令。",
                );
            }
            Order::Interact if keys.interact.trim().is_empty() => {
                return Err("请先在游戏按键里设置与目标互动键。");
            }
            Order::Stop => return Err("停止指令不能排队执行。"),
            _ => {}
        }
        let now = Instant::now();
        // Exact one-step commands have a known binding, even in vision mode.
        let ai =
            (order == Order::Goal).then(|| Pilot::new(text.trim().to_owned(), previous.to_owned()));
        Ok(Self {
            order,
            issued: now,
            after: focused.then_some(now),
            ai,
            click: None,
            last_dialog: None,
            follow_until: None,
        })
    }
}

fn move_once(
    direction: Direction,
    hold: impl FnOnce(&str, Duration) -> Result<()>,
) -> Result<String> {
    let (label, key, ms) = match direction {
        Direction::Forward => ("前进", "W", 500),
        Direction::Backward => ("后退", "S", 500),
        Direction::TurnLeft => ("左转", "A", 200),
        Direction::TurnRight => ("右转", "D", 200),
        Direction::StrafeLeft => ("左移", "Q", 500),
        Direction::StrafeRight => ("右移", "E", 500),
    };
    hold(key, Duration::from_millis(ms))?;
    Ok(format!("已发送{label}按键 {key}（{ms} 毫秒）。"))
}

enum Aim {
    Scene {
        original: Arc<VideoFrame>,
        size: (u32, u32),
        point: (u16, u16),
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
        } = self
        {
            ensure!(*initial == size, "场景尺寸已改变，已取消点选");
            if starting {
                ensure!(
                    original.time.elapsed() < Duration::from_secs(1),
                    "场景画面已过期，未移动鼠标"
                );
            }
            ensure!(
                pilot::difference(&original.preview, &video.preview, Some(*point)) <= 22
                    && pilot::difference(&original.preview, &video.preview, None) <= 36,
                "场景目标已变化，已取消点选"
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

    fn tick(
        &mut self,
        window: &GameWindow,
        profile: &Profile,
        captured: &QuestionFrame,
        frame: Option<&Snapshot>,
    ) -> Result<bool> {
        let now = Instant::now();
        let video = &captured.video;
        let size = captured.original.dimensions();
        self.aim.check_scene(video, size, self.path.is_none())?;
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
                        return Ok(false);
                    };
                    dest
                }
                Aim::Flight(boarding) => boarding.pixel(),
            };
            self.path = Some(Pointer::start(profile, window, size, dest)?);
        }
        let path = self.path.as_mut().expect("validated pointer path");
        if !path.tick(window, size)? {
            return Ok(false);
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
            return Ok(false);
        }
        let (x, y) = path.destination();
        if let Aim::Dialog(check) = &self.aim {
            let Some(frame) = frame.filter(|f| f.time > arrived) else {
                return Ok(false);
            };
            check.verify(frame, size, (x, y))?;
            let point = ((x * 1000 / size.0) as u16, (y * 1000 / size.1) as u16);
            ensure!(
                pilot::difference(
                    frame.preview.as_rgba8().context("面板截图格式无效")?,
                    &video.preview,
                    Some(point)
                ) <= 22,
                "对话面板已变化，未点击"
            );
        }
        if let Aim::Flight(boarding) = &mut self.aim
            && !boarding.ready(captured, arrived)?
        {
            return Ok(false);
        }
        let (width, height) = size;
        window.send(if matches!(self.decision.action, Proposal::Npc { .. }) {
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
        })?;
        Ok(true)
    }
}

pub(super) struct Control {
    keys: Keys,
    use_ai: bool,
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
            use_ai: false,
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
    fn enable_control(&mut self) -> Result<()> {
        self.control.keys.validate()?;
        let profile = self.control.keys.profile()?;
        let model = if self.control.use_ai {
            let (settings, http) = self.model_settings()?;
            assistant::endpoint_for(&settings.endpoint, http)?;
            ensure!(!settings.model.trim().is_empty(), "请填写视觉模型名");
            let keys = &self.control.keys;
            Some(Model {
                settings,
                http,
                slots: keys.slots.clone(),
                spells: keys.spells.clone(),
                class: keys.class.clone(),
                skills: self.skill_library.selection(),
                interact: !keys.interact.trim().is_empty(),
                attack: keys.attack.clone(),
                map: !keys.map.trim().is_empty(),
                journal: !keys.journal.trim().is_empty(),
            })
        } else {
            None
        };
        let choice = self.selection.as_ref().context("请选择魔兽世界窗口")?;
        let session = self.session.as_ref().context("请先开始捕捉")?;
        ensure!(choice.id == session.window_id(), "请选择正在捕捉的游戏窗口");
        current(session)?;
        let window = GameWindow::bind(choice)?;
        self.control.armed = Some(Armed {
            window,
            profile,
            model,
            id: choice.id,
            previous: String::new(),
            running: None,
        });
        self.cancel_input();
        self.control.status = if self.control.uses_model() {
            "切回游戏并关闭聊天框，可说「附近杀怪」「回去交任务」「坐飞机去暴风城」"
        } else {
            "切回游戏并关闭聊天框，可说「往前走」或「跳一下」。寻路需开启 AI 看图执行。"
        }
        .into();
        Ok(())
    }

    pub(super) fn disable_control(&mut self, reason: &str) {
        self.control.use_ai = false;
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
        if self.options.game != azeroth_companion::model::GAME {
            return None;
        }
        orders::classify(text).or_else(|| {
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
        let GameRequest::Command(parsed) = request else {
            // A status query must neither grant permission nor replace a goal.
            let message = match &self.control.armed {
                None => "游戏操作已关闭。请在「设置 → 游戏操作」勾选「允许操作游戏」。",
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
                Some(_) => {
                    "可以按方向移动。请说「往前走」或「左转」。自动寻路还需要开启「AI 看图执行」。"
                }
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
                None => "游戏操作已关闭。请先开始捕捉，在「设置 → 游戏操作」勾选「允许操作游戏」，再发指令。".into(),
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
                            self.control.status.push_str("。请在十五秒内切回游戏，关闭聊天框。");
                        }
                        self.game_feedback(context, self.control.status.clone());
                        return;
                    }
                    // A new instruction supersedes the old one even when it
                    // turns out to need an unavailable key or vision consent.
                    armed.window.cancel_hold();
                    armed.running = None;
                    if let Some(session) = &self.session {
                        session.set_dialog_ocr(false);
                        session.set_game_ocr(false);
                    }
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
                            if let Some(ai)=&mut run.ai {
                                ai.learn(self.control.experience.get(ai.skill()));
                            }
                            let mut message = run.ai.as_ref().map(Pilot::briefing).unwrap_or_default();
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
        match self
            .control
            .tick(self.session.as_ref(), self.snapshot.as_deref(), context)
        {
            Ok(false) => (),
            Ok(true) => self.game_feedback(context, self.control.status.clone()),
            Err(error) => {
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
            if run.click.as_ref().is_some_and(|c| c.path.is_some()) {
                context.request_repaint_after(Duration::from_millis(8));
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
        if self.has_model() {
            let enabled = self.control.armed.is_some();
            ui.horizontal_wrapped(|ui| {
                ui.add_enabled(
                    !enabled && self.watch.has_picture(),
                    egui::Checkbox::new(&mut self.control.use_ai, "AI 看图执行"),
                )
                .on_hover_text(
                    "看图时发送游戏窗口截图、玩家指令、配好的职业与技能、当前场景规则、游戏区域 OCR 读数、验证结果、进度、上一次完成的目标及最近操作。每条最多 100 次、10 分钟。坐飞机会在核对指定站名后花费游戏币。",
                );
                if self.control.use_ai {
                    let (name, url) = self.vision_destination();
                    ui.colored_label(
                        ACCENT,
                        format!("同意向 {name} 发送完整画面和指令，可能计费"),
                    )
                    .on_hover_text(url);
                } else {
                    ui.colored_label(MUTED, "本地支持单步移动、转向、跳跃、切换目标和互动");
                }
            });
        } else {
            ui.colored_label(
                MUTED,
                "本机支持单步移动、转向、跳跃、切换目标和互动。寻路和施法需要看图模型。",
            );
        }
        ui.horizontal_wrapped(|ui| {
            let mut enabled = self.control.armed.is_some();
            if ui
                .add_enabled(
                    enabled || (self.session.is_some() && self.watch.has_picture()),
                    egui::Checkbox::new(&mut enabled, "允许操作游戏"),
                )
                .on_hover_text("仅本次捕捉有效。仅向所选前台魔兽窗口发送键鼠操作，关闭即取消任务。")
                .changed()
            {
                if enabled {
                    if let Err(error) = self.enable_control() {
                        self.control.status = error.to_string();
                    }
                } else {
                    self.disable_control("已关闭，原指令不会恢复。");
                }
            }
            if self.control.armed.is_some() {
                ui.colored_label(ACCENT, "键鼠已开启 · Ctrl+Alt+F9 急停");
            } else {
                ui.colored_label(
                    MUTED,
                    if self.watch.has_picture() {
                        "只观察 · 开启前请核对下方游戏按键"
                    } else {
                        "只观察 · 开始捕捉后可开启键鼠"
                    },
                );
            }
        });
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
                ui.label("技能槽按数字键，0 对应第十格，清空则禁止施法。");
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
                ui.label("鼠标轨迹 · Input Motion Profile v1");
                ui.add(egui::TextEdit::singleline(&mut keys.profile).margin(egui::Margin::symmetric(8, 6)).desired_width(f32::INFINITY).hint_text("profile.json 完整路径，留空用示例轨迹"));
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
        context: &egui::Context,
    ) -> Result<bool> {
        let Some(armed) = &mut self.armed else {
            return Ok(false);
        };
        ensure!(!armed.window.stop_requested(), "已急停");
        let session = session.context("捕捉已停止")?;
        ensure!(armed.id == session.window_id(), "捕捉窗口已变化");
        let captured = current(session)?;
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
        if let Some(ai) = &mut run.ai {
            session.set_game_ocr(true);
            for (time, sample) in session.game_observations() {
                ai.observe(time, sample);
            }
        }
        if armed.window.holding() || run.after.is_some_and(|after| video.time <= after) {
            return Ok(false);
        }

        let Some(ai) = &mut run.ai else {
            self.status = if let Order::Move(direction) = run.order {
                move_once(direction, |key, duration| armed.window.hold(key, duration))?
            } else {
                let (label, key) = match run.order {
                    Order::Jump => ("跳跃", "Space"),
                    Order::NextTarget => ("切换目标", self.keys.find.trim()),
                    Order::Interact => ("互动", self.keys.interact.trim()),
                    _ => anyhow::bail!("该指令需要授权 AI 看图执行"),
                };
                armed.window.send(Action::Key(key))?;
                format!("已发送{label}按键 {key}。")
            };
            armed.running = None;
            return Ok(true);
        };
        let terminal = ai.terminal();
        if terminal.is_some() {
            run.click = None;
            run.follow_until = None;
            session.set_dialog_ocr(false);
        }
        if let Some(click) = &mut run.click {
            ai.validate(&click.decision.action)?;
            if !click.tick(&armed.window, &armed.profile, &captured, frame)? {
                return Ok(false);
            }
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
                    let visible = f.dialog.as_ref()?.action(title)?;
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
        let decision = if let Some(d) = terminal.or(follow) {
            ai.validate(&d.action)?;
            d
        } else if let Some(d) = ai.propose(model, armed.id, &video, size, context)? {
            d
        } else {
            self.status = ai.status();
            return Ok(false);
        };
        let mut delay = Duration::from_millis(150);
        match &decision.action {
            Proposal::Move { key, ms } => {
                let duration = Duration::from_millis(*ms);
                armed.window.hold(key, duration)?;
                // Observe the first fresh frame after the key has been
                // released and the camera has had time to settle.
                delay = duration + Duration::from_millis(60);
            }
            Proposal::Cast { slot } => armed.window.send(Action::Key(&(slot % 10).to_string()))?,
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

    #[test]
    fn direct_movement_uses_one_bounded_hold_even_when_vision_is_enabled() {
        for (text, key, ms) in [
            ("哎，控制人物往前走。", "W", 500),
            ("后退", "S", 500),
            ("向左转", "A", 200),
            ("右转", "D", 200),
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
                let feedback = move_once(direction, |k, duration| {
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
        assert!(move_once(Direction::Forward, |_, _| anyhow::bail!("已急停")).is_err());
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
        assert!(app.control.armed.is_none() && !app.control.use_ai);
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
        app.control.use_ai = true;
        app.stop_capture();
        assert!(!app.control.use_ai);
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
