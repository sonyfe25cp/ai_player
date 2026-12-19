//! The switch owns the input capability. Disarming drops both the window
//! binding and its plan, so reopening can never replay an old instruction.
use super::{
    ACCENT, App, MUTED, Mood,
    capture::{Session, Snapshot},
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
    orders::{self, Direction, Order},
    realtime::VideoFrame,
};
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
}

impl Running {
    fn new(order: Order, text: &str, previous: &str, use_ai: bool, focused: bool) -> Self {
        let now = Instant::now();
        // An unqualified direction is one bounded key hold even with vision enabled.
        let ai = (use_ai && !matches!(order, Order::Move(_)))
            .then(|| Pilot::new(text.trim().to_owned(), previous.to_owned()));
        Self {
            order,
            issued: now,
            after: focused.then_some(now),
            ai,
            click: None,
            last_dialog: None,
        }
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
    fn tick(
        &mut self,
        window: &GameWindow,
        profile: &Profile,
        video: &VideoFrame,
        size: (u32, u32),
        frame: Option<&Snapshot>,
    ) -> Result<bool> {
        let now = Instant::now();
        self.aim.check_scene(video, size, self.path.is_none())?;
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
            };
            self.path = Some(Pointer::start(profile, window, size, dest)?);
        }
        let path = self.path.as_mut().expect("validated pointer path");
        if !path.tick(window, size)? {
            return Ok(false);
        }
        let arrived = *self.arrived.get_or_insert_with(Instant::now);
        ensure!(
            arrived.elapsed() < Duration::from_secs(3),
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
                "任务面板已变化，未点击"
            );
        }
        window.send(Action::Click {
            x,
            y,
            width: size.0,
            height: size.1,
        })?;
        Ok(true)
    }
}

pub(super) struct Control {
    keys: Keys,
    use_ai: bool,
    armed: Option<Armed>,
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
            status: String::new(),
        }
    }
}

type GameFrame = (Arc<VideoFrame>, (u32, u32));

fn current(session: &Session) -> Result<GameFrame> {
    ensure!(!session.ended(), "捕捉已停止");
    session
        .game_frame()
        .filter(|(v, _)| v.time.elapsed() < Duration::from_secs(1))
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
        self.control.status = "等待指令 · 切回游戏并关闭聊天框后，可说「往前走」".into();
        Ok(())
    }

    pub(super) fn disable_control(&mut self, reason: &str) {
        self.control.use_ai = false;
        if self.control.armed.take().is_some() {
            if let Some(session) = &self.session {
                session.set_dialog_ocr(false);
            }
            self.cancel_input();
            self.control.status = reason.into();
        }
    }

    fn game_feedback(&mut self, context: &egui::Context, message: String) {
        self.caption("溪灯  /  游戏操作", message.clone());
        if self.mood == Mood::Idle {
            self.say(context, message);
        }
    }

    pub(super) fn game_command(&mut self, context: &egui::Context, text: &str) -> bool {
        if self.options.game != azeroth_companion::model::GAME {
            return false;
        }
        let Some(parsed) = orders::parse(text) else {
            return false;
        };
        self.stop_speech();
        self.interrupt_agent();
        let response = match parsed {
            Order::Stop => {
                self.disable_control("已按指令关闭游戏操作。");
                "已停止，游戏操作已关闭。".to_owned()
            }
            order => match &mut self.control.armed {
                None => "游戏操作已关闭。请先开始捕捉，在「设置 → 游戏操作」勾选「允许操作游戏」，再发指令。".into(),
                Some(armed) if armed.window.stop_requested() => {
                    self.disable_control("已急停。");
                    "已急停，游戏操作已关闭。".into()
                }
                Some(armed) if !armed.window.is_foreground() && !context.input(|i| i.focused) => {
                    "请先切回游戏，再说一次指令。".into()
                }
                Some(armed) if order == Order::Goal && armed.model.is_none() => {
                    "这条指令需要看图模型。请接入模型，勾选「AI 看图执行」后再开启游戏操作。".into()
                }
                Some(armed)
                    if armed.model.is_none()
                        && order == Order::Interact
                        && self.control.keys.interact.trim().is_empty() =>
                {
                    "请先在游戏按键里设置与目标互动键。".into()
                }
                Some(armed) => {
                    armed.window.cancel_hold();
                    let focused = armed.window.is_foreground();
                    armed.running = Some(Running::new(
                        order,
                        text,
                        &armed.previous,
                        armed.model.is_some(),
                        focused,
                    ));
                    if let Some(session) = &self.session {
                        session.set_dialog_ocr(false);
                    }
                    let reply = if !focused {
                        "请在十五秒内切回游戏，关闭聊天框。".to_owned()
                    } else if matches!(order, Order::Move(_)) {
                        // Report the actual key dispatch once, after the next fresh frame.
                        self.control.status = "已识别移动指令，正在等待新画面。".into();
                        return true;
                    } else if armed.model.is_some() {
                        "收到，我会根据游戏画面逐步执行。".into()
                    } else {
                        "收到。".into()
                    };
                    self.control.status = reply.clone();
                    reply
                }
            },
        };
        self.game_feedback(context, response);
        true
    }

    pub(super) fn poll_control(&mut self, context: &egui::Context) {
        if self.control.armed.is_none() {
            return;
        }
        match self
            .control
            .tick(self.session.as_ref(), self.snapshot.as_deref())
        {
            Ok(false) => (),
            Ok(true) => self.game_feedback(context, self.control.status.clone()),
            Err(error) => {
                let message = format!("{error}，游戏操作已关闭。");
                self.disable_control(&message);
                self.game_feedback(context, message);
            }
        }
        if self
            .control
            .armed
            .as_ref()
            .and_then(|a| a.running.as_ref())
            .is_some_and(|r| r.click.as_ref().is_some_and(|click| click.path.is_some()))
        {
            context.request_repaint_after(Duration::from_millis(8));
        }
    }

    pub(super) fn game_controls(&mut self, ui: &mut egui::Ui) {
        if self.has_model() {
            let enabled = self.control.armed.is_some();
            ui.horizontal_wrapped(|ui| {
                ui.add_enabled(
                    !enabled && self.watch.has_picture(),
                    egui::Checkbox::new(&mut self.control.use_ai, "AI 看图执行"),
                )
                .on_hover_text(
                    "每步发送游戏窗口截图、玩家指令、配好的技能、进度、上一次完成的目标及最近操作。每条最多 100 次、10 分钟。",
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
                "可在本机单步移动和转向。接入看图模型后，还可执行寻路和施法等指令。",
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
    fn tick(&mut self, session: Option<&Session>, frame: Option<&Snapshot>) -> Result<bool> {
        let Some(armed) = &mut self.armed else {
            return Ok(false);
        };
        ensure!(!armed.window.stop_requested(), "已急停");
        let session = session.context("捕捉已停止")?;
        ensure!(armed.id == session.window_id(), "捕捉窗口已变化");
        let (video, size) = current(session)?;
        let Some(run) = &mut armed.running else {
            return Ok(false);
        };
        let now = Instant::now();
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
        if armed.window.holding() || run.after.is_some_and(|after| video.time <= after) {
            return Ok(false);
        }

        let Some(ai) = &mut run.ai else {
            self.status = if let Order::Move(direction) = run.order {
                move_once(direction, |key, duration| armed.window.hold(key, duration))?
            } else {
                let key = match run.order {
                    Order::Jump => "Space",
                    Order::NextTarget => &self.keys.find,
                    Order::Interact => &self.keys.interact,
                    _ => anyhow::bail!("该指令需要授权 AI 看图执行"),
                };
                armed.window.send(Action::Key(key.trim()))?;
                "已发送按键。".into()
            };
            armed.running = None;
            return Ok(true);
        };
        if let Some(click) = &mut run.click {
            if !click.tick(&armed.window, &armed.profile, &video, size, frame)? {
                return Ok(false);
            }
            let click = run.click.take().expect("completed click");
            if let Proposal::Dialog { title, button } = &click.decision.action {
                run.last_dialog = Some((title.clone(), *button));
                session.set_dialog_ocr(false);
            }
            ai.record(click.decision);
            self.status = ai.status();
            run.after = Some(Instant::now() + Duration::from_millis(350));
            return Ok(false);
        }
        let model = armed.model.as_ref().context("看图授权已过期")?;
        let Some(decision) = ai.propose(model, armed.id, &video, size)? else {
            self.status = ai.status();
            return Ok(false);
        };
        let mut delay = Duration::from_millis(350);
        match &decision.action {
            Proposal::Move { key, ms } => {
                let duration = Duration::from_millis(*ms);
                armed.window.hold(key, duration)?;
                delay += duration;
            }
            Proposal::Cast { slot } => armed.window.send(Action::Key(&(slot % 10).to_string()))?,
            Proposal::Jump => armed.window.send(Action::Key("Space"))?,
            Proposal::Target => armed.window.send(Action::Key(self.keys.find.trim()))?,
            Proposal::Attack => armed.window.send(Action::Key(self.keys.attack.trim()))?,
            Proposal::Interact => armed.window.send(Action::Key(self.keys.interact.trim()))?,
            Proposal::Map => armed.window.send(Action::Key(self.keys.map.trim()))?,
            Proposal::Journal => armed.window.send(Action::Key(self.keys.journal.trim()))?,
            Proposal::Point { x, y } => {
                self.status = "正在移向场景目标，点击前将复核画面".into();
                let aim = Aim::Scene {
                    original: video,
                    size,
                    point: (*x, *y),
                };
                run.click = Some(Click {
                    decision,
                    aim,
                    path: None,
                    arrived: None,
                });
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
                run.click = Some(Click {
                    decision,
                    aim,
                    path: None,
                    arrived: None,
                });
                return Ok(false);
            }
            Proposal::Wait => delay = Duration::from_millis(700),
            Proposal::Done { reason } => {
                armed.previous = ai.completion(&decision.progress, reason);
                self.status = format!("AI 判断已完成 · {reason}");
                armed.running = None;
                return Ok(true);
            }
            Proposal::Stop { reason } => {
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
                let run = Running::new(order, text, "", vision, true);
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
        let run = Running::new(orders::parse(text).unwrap(), text, "", true, false);
        assert!(run.ai.is_some() && run.after.is_none());
        assert!(move_once(Direction::Forward, |_, _| anyhow::bail!("已急停")).is_err());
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
    fn game_orders_while_disarmed_are_not_queued_or_sent_to_chat() {
        let context = egui::Context::default();
        let mut app = App::new();
        app.speech = false;
        assert!(app.control.armed.is_none() && !app.control.use_ai);
        for text in [
            "帮我护送走在前面的商人过桥",
            "回去交任务",
            "向左转",
            "施放火球术",
            "停止操作",
        ] {
            app.ask(&context, text.into(), None);
            assert!(app.control.armed.is_none());
            assert!(app.history.is_empty() && app.request_id == 0);
            assert!(app.captions.last().unwrap().1.contains("已关闭"));
        }
        assert!(!app.game_command(&context, "开启游戏操作"));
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
