mod audio;
mod avatar;
mod capture;
mod control;
mod doubao;
mod edge;
mod fixture;
mod game_input;
mod hybrid;
mod listening;
mod microphone;
mod motion;
mod narration;
mod pilot;
mod player_ocr;
mod pointer;
mod providers;
mod quest;
mod question_images;
mod qwen;
mod review_voice;
mod selection_ocr;
mod sensevoice;
mod system_voice;
mod vitals;
mod voice;
mod watch;

use anyhow::Result;
use avatar::{Mood, Skin};
use azeroth_companion::{
    assistant::{self, QuestionEvent, Settings, Turn},
    model::{Kind, StoryGate},
};
use capture::{Choice, Options, Session, Snapshot};
use eframe::egui::{self, Color32, RichText, pos2, vec2};
use fixture::{fixture, probe};
use review_voice::{DraftVoice, Review};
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
const FRAME_MAX_AGE: Duration = Duration::from_secs(3);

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
            Ok(text) => println!("SenseVoice 本地转写自检通过 · {text}"),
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
    Retry(u64, u8),
    Network(u64, String),
    Preliminary(u64, String),
    LocalPreview(u64, String),
    LocalAnswer(u64, String),
    Fallback(u64),
    Partial(u64, String),
    Answer(u64, Turn, Result<String>),
    FirstAudio(u64, Duration),
    Spoken(u64, Result<()>),
}

struct PendingAnswer {
    started: Instant,
    local: Option<String>,
    preliminary: Option<(Duration, String)>,
    draft_voice: DraftVoice,
    voice_end: Option<Instant>,
    first: Option<Duration>,
    partial: String,
}

impl PendingAnswer {
    fn new() -> Self {
        Self {
            started: Instant::now(),
            local: None,
            preliminary: None,
            draft_voice: DraftVoice::Silent,
            voice_end: None,
            first: None,
            partial: String::new(),
        }
    }
}

struct App {
    windows: Vec<Choice>,
    selection: Option<Choice>,
    options: Options,
    settings: Settings,
    models: providers::Models,
    hybrid: hybrid::Hybrid,
    auto_attach: bool,
    watch: watch::Watch,
    control: control::Control,
    request_id: u64,
    request_scope: Arc<()>,
    session: Option<Session>,
    snapshot: Option<Arc<Snapshot>>,
    frozen: Option<Arc<Snapshot>>,
    texture: Option<[egui::TextureHandle; 2]>,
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
    queued_review: Option<Review>,
    first_audio: Option<Duration>,
    hotkey: Option<voice::Hotkey>,
    hot_tx: mpsc::SyncSender<()>,
    hot_rx: mpsc::Receiver<()>,
    tx: mpsc::Sender<Event>,
    rx: mpsc::Receiver<Event>,
    draft: String,
    history: Vec<Turn>,
    captions: Vec<(String, String)>,
    pending_caption: Option<usize>,
    pending_answer: Option<PendingAnswer>,
    network: Vec<String>,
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
            hybrid: hybrid::Hybrid::default(),
            auto_attach: true,
            settings,
            watch: watch::Watch::default(),
            control: control::Control::default(),
            request_id: 0,
            request_scope: Arc::new(()),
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
            queued_review: None,
            first_audio: None,
            hotkey: None,
            hot_tx,
            hot_rx,
            tx,
            rx,
            draft: String::new(),
            history: Vec::new(),
            captions: Vec::new(),
            pending_caption: None,
            pending_answer: None,
            network: Vec::new(),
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
        self.disable_control("捕捉已停止，游戏操作已关闭。");
        self.stop_live();
        self.request_id += 1;
        self.request_scope = Arc::new(());
        self.pending_answer = None;
        self.first_audio = None;
        self.finish_question(false);
        self.stop_speech();
        if self.mood == Mood::Thinking {
            self.mood = Mood::Idle;
        }
        self.cancel_input();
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
                Event::Network(id, info) => {
                    if id == self.request_id && self.pending_answer.is_some() {
                        self.network.push(info);
                    }
                }
                Event::Preliminary(id, answer) => {
                    if id == self.request_id
                        && let Some(pending) = &mut self.pending_answer
                        && pending.first.is_none()
                        && pending.preliminary.is_none()
                    {
                        let elapsed = pending.started.elapsed();
                        let ended = pending.voice_end;
                        pending.preliminary = Some((elapsed, answer.clone()));
                        self.notice = format!(
                            "本机初答 {:.2} 秒 · 等待问答模型复核…",
                            elapsed.as_secs_f32()
                        );
                        if let Some(id) = self.say_answer(context, answer, ended)
                            && let Some(pending) = &mut self.pending_answer
                        {
                            pending.draft_voice = DraftVoice::Playing(id);
                        }
                    }
                }
                Event::LocalAnswer(id, answer) => {
                    if id != self.request_id {
                        continue;
                    }
                    let Some(pending) = self.pending_answer.take() else {
                        continue;
                    };
                    self.end_request();
                    self.finish_question(true);
                    self.notice = format!(
                        "LM Studio 本机回答 · {:.2} 秒 · 未发送给问答模型",
                        pending.started.elapsed().as_secs_f32()
                    );
                    // A local turn stays out of the history attached to later remote requests.
                    self.caption("溪灯 · 本机 Qwen3-VL", answer.clone());
                    self.say_answer(context, answer, pending.voice_end);
                }
                Event::Fallback(id) => {
                    if id == self.request_id && self.pending_answer.is_some() {
                        self.notice = "本机未能确认，正在用已接入模型复核同一帧…".into();
                        if let Some(i) = self.pending_caption
                            && let Some((label, _)) = self.captions.get_mut(i)
                        {
                            label.push_str(" · 转交问答模型");
                        }
                    }
                }
                Event::LocalPreview(id, text) => {
                    if id == self.request_id
                        && let Some(pending) = &mut self.pending_answer
                    {
                        pending.local = Some(text);
                    }
                }
                Event::Partial(id, text) => {
                    if id == self.request_id
                        && let Some(pending) = &mut self.pending_answer
                    {
                        if pending.first.is_none() && !text.trim().is_empty() {
                            let elapsed = pending.started.elapsed();
                            pending.first = Some(elapsed);
                            self.notice =
                                format!("正在回答 · 首字 {:.2} 秒", elapsed.as_secs_f32());
                        }
                        pending.partial = text;
                    }
                }
                Event::Retry(id, attempt) => {
                    if id == self.request_id {
                        self.notice = format!("网络连接中断，正在重试（{attempt}/2）…");
                    }
                }
                Event::Tested(id, result) => {
                    if id == self.request_id {
                        self.end_request();
                        self.notice = match result {
                            Ok(()) => "文字连接成功。图片和视频流的检测结果见「模型接入」。".into(),
                            Err(error) => format!("连接测试失败。{error}"),
                        };
                    }
                }
                Event::Answer(_, mut turn, result) => {
                    let pending = self.pending_answer.take();
                    let preliminary = pending.as_ref().and_then(|p| p.preliminary.as_ref());
                    let reviewed = preliminary.is_some();
                    self.end_request();
                    self.finish_question(result.is_ok() || reviewed);
                    if let Some((latency, answer)) = preliminary {
                        let state = if result.is_ok() {
                            "供参考"
                        } else {
                            "复核未完成"
                        };
                        self.caption(
                            &format!("本机初答 · {:.2} 秒 · {state}", latency.as_secs_f32()),
                            answer.clone(),
                        );
                    }
                    match result {
                        Ok(answer) => {
                            self.notice = if reviewed {
                                "问答模型复核完成"
                            } else {
                                "回答已完成"
                            }
                            .into();
                            if let Some(pending) = &pending {
                                if let Some(first) = pending.first {
                                    self.notice.push_str(&format!(
                                        " · 首字 {:.2} 秒",
                                        first.as_secs_f32()
                                    ));
                                }
                                self.notice.push_str(&format!(
                                    " · 共 {:.2} 秒",
                                    pending.started.elapsed().as_secs_f32()
                                ));
                            }
                            turn.answer = answer.clone();
                            self.speak_review(context, &turn, pending.as_ref());
                            self.history.push(turn);
                            if self.history.len() > 3 {
                                self.history.remove(0);
                            }
                            let label = if reviewed {
                                "溪灯 · 问答模型复核"
                            } else if self.hybrid.ready() {
                                "溪灯 · 问答模型"
                            } else {
                                "溪灯"
                            };
                            self.caption(label, answer);
                        }
                        Err(error) => {
                            if assistant::vision_probe::is_unsupported(&error) {
                                self.image_rejected(&error);
                                self.notice = "模型拒绝图片，本次未获回复。后续自动改用文字，可切换模型或重新检测。".into();
                            } else {
                                self.notice = error.to_string();
                            }
                        }
                    }
                }
                Event::FirstAudio(id, elapsed) => {
                    if id == self.speech_id && self.first_audio.is_none() {
                        self.first_audio = Some(elapsed);
                    }
                }
                Event::Spoken(id, result) if id == self.speech_id => {
                    self.finish_speech(context, id, result)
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
        let video = session.video().filter(|f| f.time.elapsed() < FRAME_MAX_AGE);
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
            self.pending_caption = self.pending_caption.and_then(|i| i.checked_sub(1));
        }
    }

    // Other local captions can arrive during a slow request. Attach the
    // failure to its actual question, without modifying the transcript.
    fn finish_question(&mut self, answered: bool) {
        if let Some(i) = self.pending_caption.take()
            && !answered
            && let Some((label, _)) = self.captions.get_mut(i)
        {
            label.push_str(" · 未获回复");
        }
    }

    fn busy(&self) -> bool {
        self.pending_answer.is_some() || matches!(self.mood, Mood::Listening | Mood::Thinking)
    }

    fn stop_speech(&mut self) {
        self.queued_review = None;
        if let Some(cancel) = self.speaking_cancel.take() {
            if let Some(pending) = &mut self.pending_answer
                && pending.draft_voice == DraftVoice::Playing(self.speech_id)
            {
                pending.draft_voice = DraftVoice::Stopped;
            }
            cancel.store(true, Ordering::Relaxed);
            join_voice(&mut self.speaking_worker);
            self.speech_id += 1;
            self.narrator.previewing = false;
            self.mood = if self.pending_answer.is_some() {
                Mood::Thinking
            } else {
                Mood::Idle
            };
        }
    }

    fn say(&mut self, context: &egui::Context, text: String) {
        self.say_answer(context, text, None);
    }

    fn say_answer(
        &mut self,
        context: &egui::Context,
        text: String,
        ended: Option<Instant>,
    ) -> Option<u64> {
        // An answer can arrive while the next question is being transcribed.
        // Keep the answer in the chat and let the player finish speaking.
        if self.speech && !self.input.has_speech() && !self.manual_input_active() {
            self.start_speech(context, Some(text), ended);
            return Some(self.speech_id);
        }
        None
    }

    fn start_speech(
        &mut self,
        context: &egui::Context,
        text: Option<String>,
        ended: Option<Instant>,
    ) {
        if !self.speech {
            return;
        }
        self.cancel_input();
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
            let play = || speaker.speak(&text, &cancel);
            let result = if let Some(end) = ended {
                let notify = tx.clone();
                let ui = context.clone();
                audio::with_onset(
                    move |at| {
                        let _ =
                            notify.send(Event::FirstAudio(id, at.saturating_duration_since(end)));
                        ui.request_repaint();
                    },
                    play,
                )
            } else {
                play()
            };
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
        self.caption("你", question.clone());
        if !self.game_command(context, &question) {
            self.send_question(context, question, attachment, None);
        }
    }

    // Both input paths have already committed the user's text locally. Only
    // completed Q&A pairs go into the model's conversation history.
    fn send_question(
        &mut self,
        context: &egui::Context,
        question: String,
        attachment: Option<Arc<Snapshot>>,
        early: Option<hybrid::Early>,
    ) {
        self.pending_caption = self.captions.len().checked_sub(1);
        self.first_audio = None;
        self.network.clear();
        if self.watch.live.is_some() {
            self.ask_live(question);
            return;
        }
        let state = attachment
            .as_ref()
            .or(self.snapshot.as_ref())
            .filter(|frame| fresh(frame));
        let result = state.map(|state| state.result.clone());
        // Only the user's ordinary auto-attachment can be routed locally. A
        // manually approved preview and real-time sessions keep their destination.
        let remote = self.has_model();
        let layout = self.options.clone();
        let mut automatic = if attachment.is_none()
            && self.auto_attach
            && (self.hybrid.ready() || (remote && !self.image_unsupported()))
        {
            self.session.as_ref().and_then(|session| {
                session
                    .question_frame()
                    .filter(|f| f.video.time.elapsed() < FRAME_MAX_AGE)
            })
        } else {
            None
        };
        let mut focus = automatic
            .as_ref()
            .filter(|_| {
                assistant::focus::eligible(&question)
                    || assistant::preview::player_analysis(&question)
            })
            .and_then(|frame| question_images::locate(&frame.original, &layout));
        // The independent Windows OCR checks are calibrated for this layout.
        // Other sizes go directly to the configured model without a wasted pass.
        let local = automatic
            .as_ref()
            .filter(|frame| frame.original.dimensions() == (1922, 1112))
            .and_then(|_| self.hybrid.for_question(focus, &question));
        if self.image_unsupported() && local.is_none() {
            automatic = None;
            focus = None;
        }
        if !remote && local.is_none() {
            self.pending_caption = None;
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
                if self.hybrid.ready() {
                    "本机快读需要清晰的角色框或选角页。任务、配装和分析问题请先在「模型接入」连接问答模型。".into()
                } else {
                    "目前没有可核对的画面线索。打开任务追踪或选中目标，再在模型设置里配置你的模型即可自由问答。".into()
                }
            } else {
                format!("未配置模型，先给你本地线索。{}", clues.join("\n"))
            };
            self.caption("溪灯 · 本地", answer.clone());
            self.say(context, answer);
            return;
        }
        let destination = remote.then(|| self.model_settings());
        let may_fallback = remote && !self.image_unsupported();
        let previewer = if local.is_none()
            && automatic.is_some()
            && may_fallback
            && matches!(destination, Some(Ok(_)))
        {
            self.hybrid.for_preview(&question)
        } else {
            None
        };
        let prepared = early.and_then(|e| {
            e.confirm(
                self,
                &question,
                &mut automatic,
                focus,
                local.as_ref().or(previewer.as_ref()),
                previewer.is_some(),
            )
        });
        #[cfg(test)]
        if std::env::var_os("XIDENG_LIVE_PAIR").is_some(){println!("prepared={}",prepared.is_some());}
        let (prepared, cached_ocr) = prepared.unzip();
        let energy = previewer.is_some()
            && question.contains("职业")
            && automatic
                .as_ref()
                .is_some_and(|frame| question_images::energy_bar(&frame.original, &layout));
        let frame_time = attachment
            .as_ref()
            .map(|s| s.time)
            .or_else(|| automatic.as_ref().map(|frame| frame.video.time));
        let capture =
            frame_time.and_then(|time| self.session.as_ref().map(|s| (s.question_guard(), time)));
        let mode = if attachment.is_some() {
            "预览附图 · 全景＋原图局部".to_owned()
        } else if let Some(frame) = &automatic {
            let detail = match focus {
                Some(question_images::Focus::Selection { .. }) => "选中角色",
                Some(question_images::Focus::Player) => "玩家框与地名",
                None => "原图局部",
            };
            format!("附图 #{} · 全景＋{detail}", frame.video.seq)
        } else if !self.auto_attach {
            "仅文字".into()
        } else if self.image_unsupported() {
            "仅文字 · 模型不支持图片".into()
        } else {
            "仅文字 · 无新画面".into()
        };
        if let Some((label, _)) = self.captions.last_mut() {
            label.push_str(" · ");
            label.push_str(&mode);
        }
        self.begin_request();
        self.pending_answer = Some(PendingAnswer::new());
        self.request_id += 1;
        let request_id = self.request_id;
        let scope = Arc::downgrade(&self.request_scope);
        self.notice = if local.is_some() {
            format!("LM Studio 本机识别 · {mode}")
        } else {
            format!("正在提问 · {mode}")
        };
        let history = if focus.is_some() {
            Vec::new()
        } else {
            self.history.clone()
        };
        let context = context.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let mut answered_locally = false;
            let response = (|| -> Result<String> {
                let (ocr_tx, ocr_rx) = mpsc::sync_channel(1);
                let bytes = if let Some(frame) = attachment {
                    let preview = frame
                        .preview
                        .as_rgba8()
                        .ok_or_else(|| anyhow::anyhow!("预览画面格式无效"))?;
                    question_images::encode(preview, &frame.original, &layout)?
                } else if let Some(frame) = automatic {
                    // OCR and inference use the exact same sample independently.
                    // Neither model receives the proposed local transcription.
                    let ocr_area = focus.or_else(|| {
                        previewer
                            .as_ref()
                            .and_then(|_| question_images::locate(&frame.original, &layout))
                    });
                    if let Some(area) = ocr_area
                        && (local.is_some()
                            || previewer.is_some()
                            || matches!(area, question_images::Focus::Selection { .. }))
                    {
                        let image = frame.original.clone();
                        let tx = tx.clone();
                        let ctx = context.clone();
                        thread::spawn(move || {
                            let read = match cached_ocr {
                                Some(rx) => rx.recv_timeout(Duration::from_millis(350)).ok().flatten(),
                                None => hybrid::read_hud(area, &image),
                            };
                            if let Some(text) = read.clone() {
                                let _ = tx.send(Event::LocalPreview(request_id, text));
                                ctx.request_repaint();
                            }
                            let _ = ocr_tx.send(read);
                        });
                    }
                    let pair = match focus {
                        Some(area) => question_images::encode_focused(
                            &frame.video.preview,
                            &frame.original,
                            &layout,
                            area,
                        )?,
                        None => {
                            question_images::encode(&frame.video.preview, &frame.original, &layout)?
                        }
                    };
                    anyhow::ensure!(
                        frame.video.time.elapsed() < FRAME_MAX_AGE,
                        "编码后画面已过期，本次未发送，请重新提问。"
                    );
                    pair
                } else {
                    Vec::new()
                };
                let valid = || -> Result<()> {
                    anyhow::ensure!(scope.upgrade().is_some(), "提问已取消。");
                    if frame_time.is_some() {
                        anyhow::ensure!(
                            capture
                                .as_ref()
                                .is_some_and(|(visible, time)| visible(*time)),
                            "捕捉已停止或窗口已隐藏，不再发送本次画面。"
                        );
                    }
                    Ok(())
                };
                valid()?;
                let bytes = Arc::new(bytes);
                let images = bytes.iter().map(Vec::as_slice).collect::<Vec<_>>();
                if let Some(reader) = local {
                    if let Some(answer) = reader.answer(&question, &images, ocr_rx, prepared) {
                        answered_locally = true;
                        return Ok(answer);
                    }
                    // Check cancellation and visibility again before switching
                    // from a loopback request to the external destination.
                    valid()?;
                    anyhow::ensure!(
                        may_fallback,
                        "本机无法确认，未接入可复核图片的模型。本次画面仅在本机处理。"
                    );
                    let _ = tx.send(Event::Fallback(request_id));
                    context.request_repaint();
                } else if let Some(reader) = previewer {
                    // Both workers borrow the same encoded pair. Never wait for
                    // or forward a speculative local response to the main model.
                    let images = bytes.clone();
                    let question = question.clone();
                    let tx = tx.clone();
                    let ctx = context.clone();
                    let active = scope.clone();
                    thread::spawn(move || {
                        if active.upgrade().is_some()
                            && let Some(answer) =
                                reader.preliminary(&question, &images, energy, ocr_rx, prepared)
                            && active.upgrade().is_some()
                        {
                            let _ = tx.send(Event::Preliminary(request_id, answer));
                            ctx.request_repaint();
                        }
                    });
                }
                let (settings, allow_http) =
                    destination.ok_or_else(|| anyhow::anyhow!("尚未接入问答模型"))??;
                let prepare = || -> Result<Option<Instant>> {
                    valid()?;
                    if let Some(report) = assistant::gateway::prepare(&settings, allow_http) {
                        let _ = tx.send(Event::Network(request_id, report));
                        context.request_repaint();
                        valid()?;
                        return Ok(Some(Instant::now()));
                    }
                    Ok(None)
                };
                let mut sent = None;
                let ask = if focus.is_some() {
                    assistant::ask_focused_streaming
                } else {
                    assistant::ask_streaming
                };
                ask(
                    &settings,
                    &question,
                    result.as_ref(),
                    &history,
                    &images,
                    allow_http,
                    &mut |event| {
                        let event = match event {
                            QuestionEvent::Ready => {
                                sent = prepare()?;
                                return Ok(());
                            }
                            QuestionEvent::Headers => {
                                let Some(start) = sent else { return Ok(()) };
                                Event::Network(
                                    request_id,
                                    format!(
                                        "正式问答 · 收到响应头 · {} ms",
                                        start.elapsed().as_millis()
                                    ),
                                )
                            }
                            QuestionEvent::Failure(detail) => Event::Network(request_id, detail),
                            QuestionEvent::Retry(attempt) => {
                                sent = prepare()?;
                                Event::Retry(request_id, attempt)
                            }
                            QuestionEvent::Partial(text) => {
                                anyhow::ensure!(scope.upgrade().is_some(), "提问已取消。");
                                Event::Partial(request_id, text)
                            }
                        };
                        let _ = tx.send(event);
                        context.request_repaint();
                        Ok(())
                    },
                )
            })();
            let event = match response {
                Ok(text) if answered_locally => Event::LocalAnswer(request_id, text),
                other => Event::Answer(
                    request_id,
                    Turn {
                        question,
                        answer: String::new(),
                    },
                    other,
                ),
            };
            let _ = tx.send(event);
            context.request_repaint();
        });
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.disable_control("");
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
        self.narrator.prepare(context, self.speech);
        if !self.input.scanned {
            self.refresh_inputs(context);
        }
        self.poll(context);
        self.hybrid.poll(context);
        self.poll_voice(context);
        self.render(context);
        self.poll_capabilities(context);
        // Process a stop click before considering any input for this frame.
        self.poll_control(context);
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
                            "魔兽世界：无限     ·     PvE 旅伴     ·     预览版",
                        ))
                        .color(ACCENT),
                    );
                    ui.label(
                        RichText::new(match self.mood {
                            Mood::Idle if self.voice_active() => self.input.status(),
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
                        ui.colored_label(
                            MUTED,
                            if self.has_model() || self.hybrid.ready() {
                                "捕捉中"
                            } else {
                                "本地观察"
                            },
                        );
                    }
                    if self.hybrid.ready() {
                        ui.colored_label(ACCENT, "本机 · Qwen3-VL");
                    }
                    self.model_status(ui);
                }
            });
            self.game_controls(ui);
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(&self.notice).color(MUTED));
                if let Some(elapsed) = self.first_audio {
                    ui.colored_label(ACCENT,format!("说完到首音 {:.2} 秒",elapsed.as_secs_f32()))
                        .on_hover_text("从最后一个有声片段结束，到 Windows 播放设备开始消耗首段有效语音。包含停顿检测、转写、推理和合成，不含耳机自身延迟。");
                }
                if !self.network.is_empty() {
                    ui.menu_button("连接详情", |ui| {
                        for line in &self.network {
                            ui.label(line);
                        }
                    });
                }
            });
            egui::TopBottomPanel::bottom("composer")
                .frame(egui::Frame::new().inner_margin(egui::Margin::symmetric(0, 8)))
                .show_inside(ui, |ui| self.composer(ui));
            ui.separator();
            egui::ScrollArea::vertical()
                .stick_to_bottom(true)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if self.captions.is_empty()
                        && self.watch.partial.is_empty()
                        && self.pending_answer.is_none()
                    {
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
                    if let Some(pending) = &self.pending_answer {
                        if let Some((elapsed, text)) = &pending.preliminary {
                            ui.colored_label(
                                ACCENT,
                                format!("本机初答 · {:.2} 秒 · 待复核", elapsed.as_secs_f32()),
                            );
                            ui.label(text);
                        }
                        if let Some(text) = &pending.local {
                            ui.colored_label(MUTED, format!("本机预读 · {text}"));
                        }
                        if !pending.partial.is_empty() {
                            ui.colored_label(
                                ACCENT,
                                if pending.preliminary.is_some() {
                                    "溪灯  /  正在复核"
                                } else {
                                    "溪灯  /  正在回答"
                                },
                            );
                            ui.label(&pending.partial);
                        }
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
                            self.notice = if self.auto_attach
                                && (self.hybrid.ready()
                                    || (self.has_model() && !self.image_unsupported()))
                            {
                                "已开始捕捉。发送语音或文字问题时会附上当前窗口画面。"
                            } else {
                                "正在本地观察。稳定识别后会显示发生了什么和下一步建议。"
                            }
                            .into();
                        }
                        Err(error) => self.capture_error = Some(error.to_string()),
                    }
                }
            } else if ui.button("停止捕捉").clicked() {
                self.stop_capture();
            }
        });
        self.key_controls(ui);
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
                    ("玩家头像与姓名", &mut self.options.player),
                    ("底部技能栏", &mut self.options.action_bar),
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
                    self.options.player = defaults.player;
                    self.options.action_bar = defaults.action_bar;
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
            self.first_audio = None;
            self.captions.clear();
            self.network.clear();
            self.pending_caption = None;
            self.clear_transcript();
            self.watch.last = None;
        }
    }

    fn composer(&mut self, ui: &mut egui::Ui) {
        let context = ui.ctx().clone();
        let live = self.watch.live.is_some();
        if !live && (self.has_model() || self.hybrid.ready()) {
            ui.horizontal_wrapped(|ui| {
                ui.checkbox(&mut self.auto_attach, "提问时自动附带当前画面")
                    .on_hover_text("每次提问发送同一帧的全景和原图局部，含玩家框、目标、技能栏和右侧信息。可能包含聊天和角色名，无需开启定时看图或游戏操作。");
                let hint = if !self.auto_attach {
                    "仅文字 · 仍可手动附图"
                } else if self.hybrid.ready() && !self.has_model() {
                    "角色和地名仅在本机读取"
                } else if self.hybrid.ready() && self.image_unsupported() {
                    "本机看图 · 问答模型仅文字"
                } else if self.image_unsupported() {
                    "仅文字 · 模型不支持图片"
                } else if !self.watch.has_picture() {
                    "暂无画面 · 仅发文字"
                } else {
                    "语音和文字 · 全景＋原图局部"
                };
                ui.colored_label(MUTED, hint);
            });
        }
        self.input_controls(ui);
        let input = ui.add_enabled(
            !self.busy(),
            egui::TextEdit::singleline(&mut self.draft)
                .desired_width(f32::INFINITY)
                .char_limit(500)
                .hint_text(if self.control.enabled() {
                    "输入游戏指令或提问，如「帮我完成当前追踪的任务」"
                } else if live {
                    "随时插话，问当前游戏画面…"
                } else {
                    "问任务、怪物、副本或配装…"
                }),
        );
        let enter = input.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        ui.horizontal_wrapped(|ui| {
            let typed = !self.draft.trim().is_empty() && !self.busy();
            let send = if live
                || ((self.hybrid.ready() || (self.has_model() && !self.image_unsupported()))
                    && self.auto_attach
                    && self.watch.has_picture())
            {
                "看图提问"
            } else {
                "发送文字"
            };
            if ui
                .add_enabled(typed && self.frozen.is_none(), egui::Button::new(send))
                .clicked()
                || (typed && enter && self.frozen.is_none())
            {
                let question = std::mem::take(&mut self.draft);
                self.frozen = None;
                self.texture = None;
                self.ask(&context, question, None);
            }
            if self.manual_input_active() {
                self.finish_button(ui);
                if ui.button("取消聆听").clicked() {
                    self.cancel_input();
                    self.notice = "已取消聆听，未发送问题。".into();
                }
            } else if ui
                .add_enabled(
                    self.input.can_transcribe(),
                    egui::Button::new(
                        if self.mood == Mood::Thinking || self.pending_answer.is_some() {
                            "单次转写（仅本机）"
                        } else {
                            "按一下说话"
                        },
                    ),
                )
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
                    let load = |name, rgba: &image::RgbaImage| {
                        let image = egui::ColorImage::from_rgba_unmultiplied(
                            [rgba.width() as usize, rgba.height() as usize],
                            rgba.as_raw(),
                        );
                        context.load_texture(name, image, egui::TextureOptions::LINEAR)
                    };
                    self.texture = Some([
                        load("frozen-game-preview", &snapshot.preview.to_rgba8()),
                        load(
                            "frozen-game-details",
                            &question_images::details(&snapshot.original, &self.options),
                        ),
                    ]);
                }
            }
        });
        if let Some(textures) = &self.texture {
            ui.horizontal(|ui| {
                let ratios = textures.each_ref().map(|tex| tex.aspect_ratio());
                let height = ((ui.available_width() - ui.spacing().item_spacing.x)
                    / (ratios[0] + ratios[1]))
                    .min(152.0);
                for (texture, ratio) in textures.iter().zip(ratios) {
                    ui.image((texture.id(), vec2(height * ratio, height)));
                }
            });
            ui.label(
                RichText::new("仅本次发送上方冻结画面的全景和原图局部，可能含聊天和角色名。")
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
            let hint = if self.control.uses_model() {
                "AI 看图执行已授权。指令会随游戏窗口画面发送给所选模型。Ctrl+Alt+F9 急停。"
            } else if live {
                "在线解说会持续发送游戏窗口帧和你的问题。语音在本机转写，随时可停止。"
            } else if self.control.enabled() {
                "本地游戏操作已开启。说「停止操作」或按 Ctrl+Alt+F9 急停。"
            } else if self.hybrid.ready() && !self.has_model() {
                "本机可读角色、等级和地名。接入问答模型后可处理复杂问题。"
            } else if self.hybrid.ready() {
                "简单看图优先在本机处理。结果存疑或问题复杂时交给问答模型，图片可能含聊天和角色名。"
            } else if !self.has_model() {
                "当前仅本地观察。可在左侧「模型接入」选择 CC Switch。"
            } else {
                "普通问答可带线索和最近三轮对话。角色快读只发问题和两张图。附图可能含聊天和角色名。"
            };
            ui.label(RichText::new(hint).size(12.0).color(MUTED));
        }
    }

    fn show_overlay(&self, context: &egui::Context) {
        let skin = self.skin;
        let mood = self.mood;
        let draft = self
            .pending_answer
            .as_ref()
            .and_then(|p| p.preliminary.as_ref())
            .map(|(_, text)| text.as_str());
        let (heading, subtitle) = if let Some(control) = self.control.subtitle() {
            ("溪灯  /  实况", Some(control))
        } else if draft.is_some() {
            ("本机初答  /  待复核", draft)
        } else {
            ("溪灯  /  实况", self.watch.subtitle())
        };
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
                                        ui.colored_label(ACCENT, heading);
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
    fn provisional_reads_never_commit_or_survive_a_finished_or_cancelled_question() {
        let ctx = egui::Context::default();
        let mut app = App::new();
        app.speech = false;
        for id in 1..=3 {
            app.request_id = id;
            app.begin_request();
            app.pending_answer = Some(PendingAnswer::new());
            app.tx
                .send(Event::Partial(id - 1, "旧回答".into()))
                .unwrap();
            app.tx
                .send(Event::LocalPreview(id, "本机候选".into()))
                .unwrap();
            app.poll(&ctx);
            let pending = app.pending_answer.as_ref().unwrap();
            assert!(pending.partial.is_empty() && pending.first.is_none());
            assert_eq!(pending.local.as_deref(), Some("本机候选"));
            for text in ["高", "高亮行"] {
                app.tx.send(Event::Partial(id, text.into())).unwrap();
            }
            app.poll(&ctx);
            let pending = app.pending_answer.as_ref().unwrap();
            assert_eq!(pending.partial, "高亮行");
            assert!(pending.first.is_some());
            assert!(app.history.is_empty() && app.captions.is_empty());
            if id == 1 {
                app.stop_capture();
            }
            let turn = Turn {
                question: "哪个角色".into(),
                answer: String::new(),
            };
            let result = if id == 2 {
                Err(anyhow::anyhow!("断流"))
            } else {
                Ok("最终回答".into())
            };
            app.tx.send(Event::Answer(id, turn, result)).unwrap();
            app.tx
                .send(Event::LocalPreview(id, "迟到的预读".into()))
                .unwrap();
            app.poll(&ctx);
            assert!(app.pending_answer.is_none());
        }
        assert_eq!(app.history.len(), 1);
        assert_eq!(app.history[0].answer, "最终回答");
        assert_eq!(app.captions, [("溪灯".into(), "最终回答".into())]);
        assert!(app.notice.contains("首字") && app.notice.contains("共"));
    }

    #[test]
    fn automatic_picture_toggle_is_visible_and_independent_of_online_commentary() {
        for size in [vec2(820., 600.), vec2(1060., 760.)] {
            let ctx = egui::Context::default();
            theme(&ctx);
            let mut app = App::new();
            app.settings = Settings {
                endpoint: "http://127.0.0.1:12345/v1".into(),
                model: "local-model".into(),
                key: String::new(),
            };
            app.models = providers::Models::new(true);
            app.session = Some(Session::synthetic_video(Duration::ZERO));
            app.watch
                .update_picture(&ctx, app.session.as_ref().unwrap().video().as_deref());
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
            let draw = |app: &mut App, events| {
                ctx.run(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        events,
                        ..Default::default()
                    },
                    |ctx| app.render(ctx),
                )
            };
            let locate = |output: &egui::FullOutput, name: &str| {
                output
                    .shapes
                    .iter()
                    .find_map(|shape| {
                        let egui::Shape::Text(text) = &shape.shape else {
                            return None;
                        };
                        let bounds = text.galley.rect.translate(text.pos.to_vec2());
                        (text.galley.text() == name
                            && screen.contains_rect(bounds)
                            && shape.clip_rect.contains_rect(bounds))
                        .then_some(bounds.center())
                    })
                    .unwrap_or_else(|| panic!("找不到 {name} @ {size:?}"))
            };
            let _ = draw(&mut app, vec![]);
            let output = draw(&mut app, vec![]);
            let pos = locate(&output, "提问时自动附带当前画面");
            locate(&output, "看图提问");
            assert!(app.auto_attach && app.watch.live.is_none());
            for pressed in [true, false] {
                let _ = draw(
                    &mut app,
                    vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                );
            }
            assert!(!app.auto_attach && app.watch.live.is_none());
            locate(&draw(&mut app, vec![]), "发送文字");
        }
    }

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
