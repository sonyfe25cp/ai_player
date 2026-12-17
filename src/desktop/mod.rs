mod audio;
mod avatar;
mod capture;
mod doubao;
mod edge;
mod fixture;
mod listening;
mod microphone;
mod narration;
mod providers;
mod qwen;
mod system_voice;
mod vitals;
mod voice;
mod watch;

use anyhow::Result;
use avatar::{Mood, Skin};
use azeroth_companion::{
    assistant::{self, Settings, Turn},
    model::{Kind, StoryGate},
};
use capture::{Choice, Options, Session, Snapshot};
use eframe::egui::{self, Color32, RichText, pos2, vec2};
use fixture::{fixture, probe};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const ACCENT: Color32 = Color32::from_rgb(224, 186, 110);
const TEXT: Color32 = Color32::from_rgb(233, 235, 232);
const MUTED: Color32 = Color32::from_rgb(161, 175, 174);
const APP_NAME: &str = "溪灯 · 游戏陪玩";

fn versioned(label: &str) -> String {
    match crate::packaged_version() {
        Some(version) => format!("{label} {version}"),
        None => label.to_owned(),
    }
}

pub fn run() -> eframe::Result {
    if let Some(mode @ ("--microphones" | "--microphone-test")) = std::env::args().nth(1).as_deref()
    {
        if let Err(error) =
            listening::diagnose(mode == "--microphone-test", std::env::args().nth(2))
        {
            eprintln!("{error:#}");
            std::process::exit(1);
        }
        return Ok(());
    }
    if std::env::args().nth(1).as_deref() == Some("--cc-switch-probe") {
        if let Err(error) = providers::probe() {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return Ok(());
    }
    if std::env::args().nth(1).as_deref() == Some("--game-probe") {
        if let Err(error) = fixture::game_probe() {
            eprintln!("{error:#}");
            std::process::exit(1);
        }
        return Ok(());
    }
    if std::env::args().nth(1).as_deref() == Some("--fixture") {
        return fixture();
    }
    if std::env::args().nth(1).as_deref() == Some("--capture-probe") {
        if let Err(error) = probe() {
            eprintln!("{error:#}");
            std::process::exit(1);
        }
        return Ok(());
    }
    if std::env::args().nth(1).as_deref() == Some("--voice-probe") {
        match listening::probe() {
            Ok(text) => println!("Windows speech round trip: {text}"),
            Err(error) => {
                eprintln!("{error:#}");
                std::process::exit(1);
            }
        }
        return Ok(());
    }
    eframe::run_native(
        APP_NAME,
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_title(versioned(APP_NAME))
                .with_inner_size([1060.0, 760.0])
                .with_min_inner_size([820.0, 600.0]),
            ..Default::default()
        },
        Box::new(|creation| {
            theme(&creation.egui_ctx);
            Ok(Box::new(App::new()))
        }),
    )
}

fn theme(context: &egui::Context) {
    let font_dir =
        PathBuf::from(std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into()))
            .join("Fonts");
    if let Ok(font) = std::fs::read(font_dir.join("msyh.ttc")) {
        let mut fonts = egui::FontDefinitions::default();
        fonts
            .font_data
            .insert("yahei".into(), Arc::new(egui::FontData::from_owned(font)));
        for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
            fonts
                .families
                .entry(family)
                .or_default()
                .push("yahei".into());
        }
        context.set_fonts(fonts);
    }
    context.set_theme(egui::Theme::Dark);
    let mut style = (*context.style_of(egui::Theme::Dark)).clone();
    style.visuals = egui::Visuals::dark();
    style.visuals.panel_fill = Color32::from_rgb(20, 26, 30);
    style.visuals.window_fill = Color32::from_rgb(25, 33, 37);
    style.visuals.extreme_bg_color = Color32::from_rgb(17, 22, 26);
    style.visuals.override_text_color = Some(TEXT);
    style.visuals.selection.bg_fill = Color32::from_rgb(82, 69, 45);
    style.spacing.item_spacing = vec2(8.0, 8.0);
    style.spacing.button_padding = vec2(10.0, 6.0);
    context.set_style_of(egui::Theme::Dark, style);
}

enum Event {
    Input(listening::InputEvent),
    Voices(Result<Vec<system_voice::Voice>>),
    VoicePack(Result<()>),
    VoiceProgress(String),
    Tested(u64, Result<()>),
    Answer(u64, Turn, Result<String>),
    Spoken(u64, Result<()>),
}

struct App {
    windows: Vec<Choice>,
    selection: Option<Choice>,
    options: Options,
    settings: Settings,
    models: providers::Models,
    watch: watch::Watch,
    request_id: u64,
    session: Option<Session>,
    snapshot: Option<Arc<Snapshot>>,
    frozen: Option<Arc<Snapshot>>,
    texture: Option<egui::TextureHandle>,
    gate: StoryGate,
    mood: Mood,
    skin: Skin,
    overlay: bool,
    overlay_position: [f32; 2],
    speech: bool,
    narrator: narration::Narrator,
    proactive: bool,
    input: listening::Input,
    listening_cancel: Option<Arc<AtomicBool>>,
    listening_worker: Option<thread::JoinHandle<()>>,
    speaking_cancel: Option<Arc<AtomicBool>>,
    speaking_worker: Option<thread::JoinHandle<()>>,
    speech_id: u64,
    hotkey: Option<voice::Hotkey>,
    hot_tx: mpsc::SyncSender<()>,
    hot_rx: mpsc::Receiver<()>,
    tx: mpsc::Sender<Event>,
    rx: mpsc::Receiver<Event>,
    draft: String,
    history: Vec<Turn>,
    captions: Vec<(String, String)>,
    notice: String,
    capture_error: Option<String>,
    capture_started: Option<Instant>,
}

impl App {
    fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        let (hot_tx, hot_rx) = mpsc::sync_channel(1);
        let settings = load_settings();
        let mut app = Self {
            windows: Vec::new(),
            selection: None,
            options: Options::game_layout(),
            models: providers::Models::new(!settings.endpoint.trim().is_empty()),
            settings,
            watch: watch::Watch::default(),
            request_id: 0,
            session: None,
            snapshot: None,
            frozen: None,
            texture: None,
            gate: StoryGate::default(),
            mood: Mood::Idle,
            skin: Skin::Lantern,
            overlay: false,
            overlay_position: [80.0, 220.0],
            speech: true,
            narrator: narration::Narrator::new(),
            proactive: false,
            input: listening::Input::default(),
            listening_cancel: None,
            listening_worker: None,
            speaking_cancel: None,
            speaking_worker: None,
            speech_id: 0,
            hotkey: None,
            hot_tx,
            hot_rx,
            tx,
            rx,
            draft: String::new(),
            history: Vec::new(),
            captions: Vec::new(),
            notice: "选好游戏窗口并开始捕捉，溪灯就会解说任务和目标的变化。".into(),
            capture_error: None,
            capture_started: None,
        };
        app.refresh();
        app
    }

    fn refresh(&mut self) {
        match capture::windows() {
            Ok(choices) => {
                if self
                    .selection
                    .as_ref()
                    .is_some_and(|current| !choices.contains(current))
                {
                    self.selection = None;
                }
                self.windows = choices;
            }
            Err(error) => self.notice = format!("无法列出窗口：{error}"),
        }
    }

    fn stop_capture(&mut self) {
        self.stop_live();
        self.request_id += 1;
        self.stop_speech();
        if self.mood == Mood::Thinking {
            self.mood = Mood::Idle;
        }
        if let Some(cancel) = &self.listening_cancel {
            cancel.store(true, Ordering::Relaxed);
        }
        self.session = None;
        self.capture_started = None;
        self.snapshot = None;
        self.frozen = None;
        self.texture = None;
        self.capture_error = None;
        self.gate.reset_candidate();
        self.watch.reset_picture();
        self.notice = "已停止捕捉和解说。".into();
    }

    fn poll(&mut self, context: &egui::Context) {
        if self.hot_rx.try_recv().is_ok() && self.hotkey.is_some() {
            self.start_input(context, false);
        }
        while let Ok(event) = self.rx.try_recv() {
            match event {
                Event::Input(event) => self.input_event(context, event),
                Event::Voices(result) => self.narrator.set_voices(result),
                Event::VoicePack(result) => self.finish_voice_pack(result),
                Event::VoiceProgress(message) => self.narrator.progress = message,
                Event::Answer(id, ..) if id != self.request_id => continue,
                Event::Tested(id, result) => {
                    if id == self.request_id {
                        self.mood = Mood::Idle;
                        self.notice = match result {
                            Ok(()) => "文字测试成功。是否支持看图和 Realtime 需分别验证。".into(),
                            Err(error) => format!("连接测试失败。{error}"),
                        };
                    }
                }
                Event::Answer(_, mut turn, result) => {
                    self.mood = Mood::Idle;
                    match result {
                        Ok(answer) => {
                            self.notice = "回答已完成；你可以继续追问。".into();
                            turn.answer = answer.clone();
                            self.history.push(turn);
                            if self.history.len() > 3 {
                                self.history.remove(0);
                            }
                            self.caption("溪灯", answer.clone());
                            self.say(context, answer);
                        }
                        Err(error) => self.notice = error.to_string(),
                    }
                }
                Event::Spoken(id, result) if id == self.speech_id => {
                    self.speaking_cancel = None;
                    join_voice(&mut self.speaking_worker);
                    self.mood = Mood::Idle;
                    self.narrator.previewing = false;
                    if let Err(error) = result {
                        self.notice = error.to_string();
                    }
                }
                Event::Spoken(_, _) => {}
            }
        }
        let Some(session) = &self.session else {
            return;
        };
        if session.ended() {
            self.stop_capture();
            self.capture_error = Some("捕捉会话已结束，请还原或重新选择游戏窗口。".into());
            return;
        }
        let minimized = session.minimized();
        let next = session.latest.lock().unwrap().take();
        let video = session
            .video()
            .filter(|f| f.time.elapsed() < Duration::from_secs(3));
        if minimized || (video.is_none() && self.watch.has_picture()) {
            if self.watch.live.is_some() {
                self.stop_live();
                self.notice =
                    "游戏窗口不可见或画面已过期，已停止在线解说。恢复后可重新连接。".into();
            }
            if self.watch.has_picture() {
                self.stop_speech();
            }
            self.watch.reset_picture();
            self.snapshot = None;
            self.frozen = None;
            self.texture = None;
            self.gate.reset_candidate();
        }
        if self.snapshot.as_ref().is_some_and(|frame| !fresh(frame)) {
            self.snapshot = None;
            self.gate.reset_candidate();
        }
        self.watch.update_picture(context, video.as_deref());
        if let Some(video) = &video {
            self.watch_vitals(context, video);
        }
        self.poll_live(context);
        if let Some(next) = next {
            match next {
                Ok(frame) if video.is_some() && fresh(&frame) => {
                    self.capture_error = None;
                    self.local_commentary(context, &frame);
                    if self.proactive && self.watch.live.is_none() && self.mood == Mood::Idle {
                        if let Some(place) = self.gate.observe(&frame.result, frame.time) {
                            let story = place.hint.clone();
                            self.caption("旅途见闻", story.clone());
                            self.say(context, story);
                        }
                    } else {
                        self.gate.reset_candidate();
                    }
                    self.snapshot = Some(Arc::new(frame));
                }
                Err(error) => {
                    self.capture_error = Some(error);
                    self.snapshot = None;
                    self.gate.reset_candidate();
                }
                Ok(_) => {}
            }
        }
        if minimized
            || (video.is_none()
                && self
                    .capture_started
                    .is_some_and(|started| started.elapsed() > Duration::from_secs(6)))
        {
            self.capture_error
                .get_or_insert_with(|| "没有新画面；请还原窗口或试用窗口化/无边框模式。".into());
        }
    }

    fn caption(&mut self, who: &str, text: String) {
        self.captions.push((who.into(), text));
        if self.captions.len() > 32 {
            self.captions.remove(0);
        }
    }

    fn busy(&self) -> bool {
        matches!(self.mood, Mood::Listening | Mood::Thinking)
    }

    fn stop_speech(&mut self) {
        if let Some(cancel) = self.speaking_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
            join_voice(&mut self.speaking_worker);
            self.speech_id += 1;
            self.narrator.previewing = false;
            self.mood = Mood::Idle;
        }
    }

    fn say(&mut self, context: &egui::Context, text: String) {
        self.start_speech(context, Some(text));
    }

    fn start_speech(&mut self, context: &egui::Context, text: Option<String>) {
        if !self.speech {
            return;
        }
        self.stop_speech();
        self.narrator.previewing = text.is_none();
        let (speaker, text) = self.narrator.utterance(self.input.language, text);
        self.speech_id += 1;
        let id = self.speech_id;
        self.mood = Mood::Speaking;
        let cancel = Arc::new(AtomicBool::new(false));
        self.speaking_cancel = Some(cancel.clone());
        let tx = self.tx.clone();
        let context = context.clone();
        self.speaking_worker = Some(thread::spawn(move || {
            let result = speaker.speak(&text, &cancel);
            let _ = tx.send(Event::Spoken(id, result));
            context.request_repaint();
        }));
    }

    fn ask(
        &mut self,
        context: &egui::Context,
        question: String,
        attachment: Option<Arc<Snapshot>>,
    ) {
        if self.busy() || question.trim().is_empty() {
            return;
        }
        self.stop_speech();
        let question: String = question.trim().chars().take(500).collect();
        if self.watch.live.is_some() {
            self.ask_live(question);
            return;
        }
        let state = attachment
            .as_ref()
            .or(self.snapshot.as_ref())
            .filter(|frame| fresh(frame));
        let result = state.map(|state| state.result.clone());
        self.caption("你", question.clone());
        if !self.has_model() {
            self.notice = "本地线索不会发送给模型。".into();
            let clues: Vec<_> = result
                .iter()
                .flat_map(|result| &result.matches)
                .take(3)
                .map(|item| format!("{}：{}", item.name, item.hint))
                .collect();
            let answer = if let Some(recent) = self.watch.subtitle() {
                format!("刚才的本地观察\n{recent}")
            } else if clues.is_empty() {
                "目前没有可核对的画面线索。打开任务追踪或选中目标，再在模型设置里配置你的模型即可自由问答。".into()
            } else {
                format!("未配置模型，先给你本地线索。{}", clues.join("\n"))
            };
            self.caption("溪灯 · 本地", answer.clone());
            self.say(context, answer);
            return;
        }
        let (settings, allow_http) = match self.model_settings() {
            Ok(model) => model,
            Err(error) => {
                self.notice = error.to_string();
                return;
            }
        };
        self.mood = Mood::Thinking;
        self.request_id += 1;
        let request_id = self.request_id;
        self.notice = "正在向你配置的模型请求建议。".into();
        let history = self.history.clone();
        let context = context.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let response = (|| -> Result<String> {
                let bytes = attachment
                    .map(|frame| -> Result<Vec<u8>> {
                        let mut bytes = Vec::new();
                        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 80)
                            .encode_image(&frame.preview)?;
                        Ok(bytes)
                    })
                    .transpose()?;
                assistant::ask_with_transport(
                    &settings,
                    &question,
                    result.as_ref(),
                    &history,
                    bytes.as_deref(),
                    allow_http,
                )
            })();
            let _ = tx.send(Event::Answer(
                request_id,
                Turn {
                    question,
                    answer: String::new(),
                },
                response,
            ));
            context.request_repaint();
        });
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.watch.live = None;
        self.session = None;
        self.stop_speech();
        if let Some(cancel) = &self.listening_cancel {
            cancel.store(true, Ordering::Relaxed);
        }
        join_voice(&mut self.listening_worker);
    }
}

fn join_voice(task: &mut Option<thread::JoinHandle<()>>) {
    if let Some(task) = task.take() {
        let _ = task.join();
    }
}

fn fresh(snapshot: &Snapshot) -> bool {
    snapshot.time.elapsed() < Duration::from_secs(6)
}

fn settings_path() -> Option<PathBuf> {
    Some(
        PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
            .join("Xideng")
            .join("settings.json"),
    )
}
fn load_settings() -> Settings {
    settings_path()
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save_settings(settings: &Settings) -> Result<()> {
    if !settings.endpoint.trim().is_empty() {
        assistant::endpoint(&settings.endpoint)?;
    }
    let path = settings_path().ok_or_else(|| anyhow::anyhow!("找不到本地设置目录"))?;
    std::fs::create_dir_all(path.parent().expect("settings parent"))?;
    std::fs::write(path, serde_json::to_vec_pretty(settings)?)?;
    Ok(())
}

impl eframe::App for App {
    fn update(&mut self, context: &egui::Context, _frame: &mut eframe::Frame) {
        if !self.input.scanned {
            self.refresh_inputs(context);
        }
        self.poll(context);
        self.render(context);
    }
}

impl App {
    fn render(&mut self, context: &egui::Context) {
        if self.session.is_some() {
            context.request_repaint_after(Duration::from_millis(if self.watch.live.is_some() {
                60
            } else {
                150
            }));
        }
        egui::TopBottomPanel::top("hero").show(context, |ui| {
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                avatar::draw(ui, 86.0, self.skin, self.mood);
                ui.vertical(|ui| {
                    ui.label(RichText::new("溪灯  /  XIDENG").size(29.0).strong());
                    ui.label(
                        RichText::new(versioned(
                            "魔兽世界：无限     ·     只读 PvE 旅伴     ·     预览版",
                        ))
                        .color(ACCENT),
                    );
                    ui.label(
                        RichText::new(match self.mood {
                            Mood::Idle => "待命",
                            Mood::Listening => self.input.status(),
                            Mood::Thinking => "正在思考",
                            Mood::Speaking if self.narrator.previewing => "正在试听",
                            Mood::Speaking => "正在说话",
                        })
                        .color(MUTED),
                    );
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    self.voice_shortcut(ui);
                });
            });
            ui.add_space(8.0);
        });
        egui::SidePanel::left("operations")
            .exact_width(332.0)
            .resizable(false)
            .show(context, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| self.controls(ui));
            });
        egui::CentralPanel::default().show(context, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.heading("实况与对话");
                if self.watch.live.is_some() {
                    ui.colored_label(ACCENT, self.watch.status());
                    if ui.button("停止在线解说").clicked() {
                        self.stop_live();
                    }
                } else {
                    if self.session.is_some() {
                        ui.colored_label(MUTED, "本地观察");
                    }
                    self.model_status(ui);
                }
            });
            ui.label(RichText::new(&self.notice).color(MUTED));
            egui::TopBottomPanel::bottom("composer")
                .frame(egui::Frame::new().inner_margin(egui::Margin::symmetric(0, 8)))
                .show_inside(ui, |ui| self.composer(ui));
            ui.separator();
            egui::ScrollArea::vertical()
                .stick_to_bottom(true)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if self.captions.is_empty() && self.watch.partial.is_empty() {
                        ui.add_space(9.0);
                        ui.label(
                            RichText::new("试试打开任务日志或选中目标，再问「接下来先做什么？」")
                                .color(MUTED),
                        );
                    }
                    for (who, text) in &self.captions {
                        egui::Frame::new()
                            .fill(Color32::from_rgb(30, 39, 43))
                            .corner_radius(9)
                            .inner_margin(12)
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(RichText::new(who).strong().color(ACCENT));
                                ui.label(text);
                            });
                    }
                    if !self.watch.partial.is_empty() {
                        ui.colored_label(ACCENT, "溪灯  /  实时生成");
                        ui.label(&self.watch.partial);
                    }
                });
        });
        self.voice_window(context);
        if self.overlay {
            self.show_overlay(context);
        }
    }
    fn controls(&mut self, ui: &mut egui::Ui) {
        ui.heading("01  ·  游戏视野");
        let stopped = self.session.is_none();
        ui.add_enabled_ui(stopped, |ui| {
            egui::ComboBox::from_id_salt("target-window")
                .width(275.0)
                .selected_text(
                    self.selection
                        .as_ref()
                        .map_or("请选择 WoW: Forever 窗口", |choice| &choice.title),
                )
                .show_ui(ui, |ui| {
                    for choice in &self.windows {
                        ui.selectable_value(
                            &mut self.selection,
                            Some(choice.clone()),
                            &choice.title,
                        );
                    }
                });
        });
        ui.add_enabled_ui(stopped, |ui| {
            ui.horizontal(|ui| {
                ui.label("目标框");
                for (label, preset) in [
                    ("右下方", Options::game_layout()),
                    ("左上方", Options::default()),
                ] {
                    if ui
                        .selectable_label(self.options.target == preset.target, label)
                        .clicked()
                    {
                        self.options = Options {
                            language: self.options.language,
                            server: self.options.server,
                            ..preset
                        };
                    }
                }
            });
        });
        ui.horizontal(|ui| {
            if ui
                .add_enabled(stopped, egui::Button::new("刷新窗口"))
                .clicked()
            {
                self.refresh();
            }
            if stopped {
                if ui
                    .add_enabled(self.selection.is_some(), egui::Button::new("开始捕捉"))
                    .clicked()
                {
                    match Session::start(
                        self.selection.as_ref().expect("selected window"),
                        self.options.clone(),
                    ) {
                        Ok(session) => {
                            self.capture_error = None;
                            self.capture_started = Some(Instant::now());
                            self.session = Some(session);
                            self.notice =
                                "正在本地观察。稳定识别后会显示发生了什么和下一步建议。".into();
                        }
                        Err(error) => self.capture_error = Some(error.to_string()),
                    }
                }
            } else if ui.button("停止捕捉").clicked() {
                self.stop_capture();
            }
        });
        self.watch_controls(ui);
        if let Some(error) = &self.capture_error {
            ui.colored_label(Color32::from_rgb(255, 180, 127), error);
        } else if let Some(snapshot) = &self.snapshot {
            ui.colored_label(
                ACCENT,
                if snapshot.server {
                    "正在观察 · 识别服务"
                } else {
                    "正在观察 · 本地识别"
                },
            );
            if snapshot.result.matches.is_empty() {
                ui.label("暂无可验证候选");
            }
            for item in &snapshot.result.matches {
                let kind = match item.kind {
                    Kind::Zone => "地点",
                    Kind::Quest => "任务",
                    Kind::Npc => "人物",
                    Kind::Monster => "怪物",
                    Kind::Instance => "副本",
                };
                ui.hyperlink_to(format!("{kind}  /  {}", item.name), &item.source)
                    .on_hover_text(&item.hint);
            }
            if !snapshot.result.matches.is_empty() {
                ui.colored_label(MUTED, "资料参考 · 无限图鉴 wuxianwow.com");
            }
            ui.collapsing("检查本机 OCR 文本", |ui| {
                for (label, text) in [
                    ("小地图", &snapshot.observation.minimap),
                    ("任务追踪", &snapshot.observation.tracker),
                    ("目标", &snapshot.observation.target),
                ] {
                    ui.label(RichText::new(label).color(ACCENT));
                    ui.label(if text.is_empty() {
                        "未读到文字"
                    } else {
                        text
                    });
                }
            });
        } else {
            ui.label(if stopped {
                "未捕捉"
            } else {
                "等待窗口画面…"
            });
        }
        ui.collapsing("采集语言与区域校准", |ui| {
            ui.add_enabled_ui(stopped, |ui| {
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.options.language, "zh-Hans", "简体中文");
                    ui.selectable_value(&mut self.options.language, "en-US", "English");
                });
                ui.checkbox(
                    &mut self.options.server,
                    "使用本机识别服务（发送 OCR 文本）",
                );
                ui.label(
                    RichText::new("X / Y / 宽 / 高，窗口比例。应用改动前请停止采集。").color(MUTED),
                );
                for (label, region) in [
                    ("小地图", &mut self.options.minimap),
                    ("任务追踪", &mut self.options.tracker),
                    ("地图任务日志", &mut self.options.journal),
                    ("目标", &mut self.options.target),
                ] {
                    ui.label(label);
                    ui.horizontal(|ui| {
                        for value in region {
                            ui.add(
                                egui::DragValue::new(value)
                                    .range(0.0..=1.0)
                                    .speed(0.001)
                                    .max_decimals(3),
                            );
                        }
                    });
                }
                if ui.button("恢复右下方布局").clicked() {
                    let defaults = Options::game_layout();
                    self.options.minimap = defaults.minimap;
                    self.options.tracker = defaults.tracker;
                    self.options.journal = defaults.journal;
                    self.options.target = defaults.target;
                }
            });
        });
        ui.separator();
        ui.heading("03  ·  陪玩设定");
        ui.horizontal(|ui| {
            for skin in [Skin::Lantern, Skin::Glacier] {
                ui.selectable_value(&mut self.skin, skin, skin.name());
            }
        });
        ui.checkbox(&mut self.overlay, "显示桌面浮窗（鼠标穿透）");
        if self.overlay {
            ui.horizontal(|ui| {
                ui.label("浮窗位置");
                ui.add(
                    egui::DragValue::new(&mut self.overlay_position[0])
                        .speed(5)
                        .prefix("X "),
                );
                ui.add(
                    egui::DragValue::new(&mut self.overlay_position[1])
                        .speed(5)
                        .prefix("Y "),
                );
            });
        }
        self.voice_controls(ui);
        ui.checkbox(&mut self.proactive, "主动聊地点故事（不播战斗指令）");
        let mut enabled = self.hotkey.is_some();
        if ui
            .checkbox(&mut enabled, "全局语音唤起   Ctrl+Alt+F8")
            .changed()
        {
            if enabled {
                self.hotkey = match voice::Hotkey::start(self.hot_tx.clone(), ui.ctx().clone()) {
                    Ok(hotkey) => Some(hotkey),
                    Err(_) => {
                        self.notice = "无法注册快捷键，可能被其他程序占用。".into();
                        None
                    }
                };
            } else {
                self.hotkey = None;
                let _ = self.hot_rx.try_recv();
            }
        }
        ui.separator();
        if ui
            .add_enabled(
                !self.busy() && self.watch.live.is_none(),
                egui::Button::new("清空对话"),
            )
            .clicked()
        {
            self.history.clear();
            self.captions.clear();
            self.watch.last = None;
        }
    }

    fn composer(&mut self, ui: &mut egui::Ui) {
        let context = ui.ctx().clone();
        let live = self.watch.live.is_some();
        self.input_controls(ui);
        let input = ui.add_enabled(
            !self.busy(),
            egui::TextEdit::singleline(&mut self.draft)
                .desired_width(f32::INFINITY)
                .char_limit(500)
                .hint_text(if live {
                    "随时插话，问当前游戏画面…"
                } else {
                    "问任务、怪物、副本或配装…"
                }),
        );
        let enter = input.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        ui.horizontal_wrapped(|ui| {
            let typed = !self.draft.trim().is_empty() && !self.busy();
            let send = if live { "看图提问" } else { "发送文字" };
            if ui.add_enabled(typed, egui::Button::new(send)).clicked()
                || (typed && enter && self.frozen.is_none())
            {
                let question = std::mem::take(&mut self.draft);
                self.frozen = None;
                self.texture = None;
                self.ask(&context, question, None);
            }
            if self.mood == Mood::Listening {
                self.finish_button(ui);
                if ui.button("取消聆听").clicked()
                    && let Some(cancel) = &self.listening_cancel
                {
                    cancel.store(true, Ordering::Relaxed);
                    self.notice = "已取消聆听，未发送问题。".into();
                }
            } else if ui
                .add_enabled(!self.busy(), egui::Button::new("按一下说话"))
                .clicked()
            {
                self.start_input(&context, false);
            }
            if self.mood == Mood::Speaking && ui.button("停止播报").clicked() {
                self.stop_speech();
            }
            if live {
                if ui.button("打断解说").clicked() {
                    self.watch.interrupt();
                    self.stop_speech();
                    self.notice = "已打断，仍在观察游戏画面。".into();
                }
            } else if ui
                .add_enabled(
                    self.snapshot.is_some() && !self.busy(),
                    egui::Button::new("预览附图"),
                )
                .clicked()
            {
                self.frozen = self.snapshot.clone();
                if let Some(snapshot) = &self.frozen {
                    let rgba = snapshot.preview.to_rgba8();
                    let image = egui::ColorImage::from_rgba_unmultiplied(
                        [rgba.width() as usize, rgba.height() as usize],
                        rgba.as_raw(),
                    );
                    self.texture = Some(context.load_texture(
                        "frozen-game-preview",
                        image,
                        egui::TextureOptions::LINEAR,
                    ));
                }
            }
        });
        if let Some(texture) = &self.texture {
            let size = texture.size_vec2();
            ui.image((
                texture.id(),
                size * (172.0 / size.y).min(ui.available_width() / size.x),
            ));
            ui.label(
                RichText::new("附图将发送上方冻结的完整窗口，可能含聊天或角色名，仅本次发送。")
                    .color(MUTED),
            );
            ui.horizontal(|ui| {
                let can_attach = !self.draft.trim().is_empty() && !self.busy() && self.has_model();
                if ui
                    .add_enabled(can_attach, egui::Button::new("同意并发送此画面"))
                    .clicked()
                {
                    let question = std::mem::take(&mut self.draft);
                    let attachment = self.frozen.take();
                    self.texture = None;
                    self.ask(&context, question, attachment);
                }
                if ui.button("丢弃画面").clicked() {
                    self.frozen = None;
                    self.texture = None;
                }
            });
        } else {
            let hint = if live {
                "在线解说会持续发送游戏窗口帧和你的问题。语音在本机转写，随时可停止。"
            } else if !self.has_model() {
                "当前仅本地观察。可在左侧「模型接入」选择 CC Switch。"
            } else {
                "默认不上传画面。单次问答会发送问题、候选线索和最近三轮问答。"
            };
            ui.label(RichText::new(hint).size(12.0).color(MUTED));
        }
    }

    fn show_overlay(&self, context: &egui::Context) {
        let skin = self.skin;
        let mood = self.mood;
        let subtitle = self.watch.subtitle();
        context.show_viewport_immediate(
            egui::ViewportId::from_hash_of("xideng-avatar"),
            egui::ViewportBuilder::default()
                .with_title("溪灯 · 旅伴")
                .with_inner_size(if subtitle.is_some() {
                    [386.0, 152.0]
                } else {
                    [150.0, 150.0]
                })
                .with_position(pos2(self.overlay_position[0], self.overlay_position[1]))
                .with_decorations(false)
                .with_always_on_top()
                .with_taskbar(false)
                .with_active(false)
                .with_resizable(false)
                .with_mouse_passthrough(true),
            |context, class| {
                if class != egui::ViewportClass::Embedded {
                    egui::CentralPanel::default()
                        .frame(egui::Frame::new().fill(Color32::from_rgb(20, 26, 30)))
                        .show(context, |ui| {
                            if let Some(text) = subtitle {
                                ui.horizontal(|ui| {
                                    avatar::draw(ui, 68.0, skin, mood);
                                    ui.vertical(|ui| {
                                        ui.set_width(296.0);
                                        ui.colored_label(ACCENT, "溪灯  /  实况");
                                        ui.label(egui::RichText::new(text).size(14.0));
                                    });
                                });
                            } else {
                                avatar::draw(ui, 148.0, skin, mood);
                            }
                        });
                }
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use azeroth_companion::realtime::VideoFrame;

    #[test]
    fn preview_and_captions_render_offline_then_clear_on_stop() {
        let context = egui::Context::default();
        theme(&context);
        let mut app = App::new();
        let video = VideoFrame {
            time: Instant::now(),
            seq: 1,
            preview: image::RgbaImage::new(320, 180),
        };
        let sample = "看到  目标框显示「黑石猎人」。\n建议  先核对任务需要哪种怪。";
        app.caption("溪灯", sample.into());
        app.watch.last = Some((Instant::now(), sample.into()));
        app.watch.partial = "看到  目标框".into();
        for size in [vec2(820., 600.), vec2(1060., 760.)] {
            let output = context.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                    ..Default::default()
                },
                |ctx| {
                    app.watch.update_picture(ctx, Some(&video));
                    app.render(ctx);
                },
            );
            assert!(!output.shapes.is_empty());
            assert!(app.watch.has_picture());
            assert!(app.watch.live.is_none());
            assert!(!app.options.server);
        }
        assert_eq!(app.watch.subtitle(), Some("看到  目标框"));
        app.stop_capture();
        assert!(!app.watch.has_picture());
        assert!(app.watch.subtitle().is_none());
        assert!(app.snapshot.is_none() && app.texture.is_none() && app.frozen.is_none());
        assert_eq!(app.captions.len(), 1);
    }
}
