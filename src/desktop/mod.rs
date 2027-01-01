mod audio;
mod avatar;
mod capture;
mod companion;
mod control;
mod doubao;
mod echo;
mod edge;
mod fixture;
mod flight;
mod flight_master;
mod game_input;
mod game_observe;
mod hybrid;
mod listening;
mod master_query;
mod master_scan;
mod microphone;
mod motion;
mod narration;
mod pilot;
mod playback_reference;
mod player_ocr;
mod pointer;
mod providers;
mod quest;
mod question_images;
mod qwen;
mod review_voice;
mod selection_ocr;
mod sensevoice;
mod skill_library;
mod speaker_model;
mod system_voice;
mod thumbnail;
mod ui;
mod vitals;
mod voice;
mod watch;

use anyhow::Result;
use avatar::{Mood, Skin};
use azeroth_companion::{
    assistant::{self, QuestionEvent, Settings, Turn},
    model::StoryGate,
};
use capture::{Choice, Options, QuestionFrame, Session, Snapshot};
use eframe::egui::{self, Color32, pos2};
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
use ui::theme;

const ACCENT: Color32 = Color32::from_rgb(235, 194, 121);
const TEXT: Color32 = Color32::from_rgb(233, 235, 232);
const MUTED: Color32 = Color32::from_rgb(152, 170, 177);
const APP_NAME: &str = "溪灯 · 游戏陪玩";
const FRAME_MAX_AGE: Duration = Duration::from_secs(3);

fn versioned(label: &str) -> String {
    match crate::packaged_version() {
        Some(version) => format!("{label} {version}"),
        None => label.to_owned(),
    }
}

fn desktop_wgpu_options() -> eframe::egui_wgpu::WgpuConfiguration {
    let mut options = eframe::egui_wgpu::WgpuConfiguration::default();
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut options.wgpu_setup {
        // A small preview and the font atlas don't need DX12's large default
        // allocation blocks. Keep eframe's adapter selection and device limits.
        let descriptor = Arc::clone(&setup.device_descriptor);
        setup.device_descriptor = Arc::new(move |adapter| {
            let mut device = descriptor(adapter);
            if adapter.get_info().backend == wgpu::Backend::Dx12 {
                device.memory_hints = wgpu::MemoryHints::MemoryUsage;
            }
            device
        });
    }
    options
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
    if std::env::args().nth(1).as_deref() == Some("--pi-probe") {
        if let Err(error) = companion::probe() {
            eprintln!("Pi 自检失败 · {error:#}");
            std::process::exit(1);
        }
        println!(
            "Pi 工具调用、SQLite 记忆、后台归纳、长期话题联想、自主探索话题与反馈、接话学习、自主接话与静默、场景续聊和资料检索自检通过。"
        );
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
            wgpu_options: desktop_wgpu_options(),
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

const SOURCE_CAPTION: &str = "本轮检索资料（非结论核验）";

enum Event {
    Input(listening::InputEvent),
    Voices(Result<Vec<system_voice::Voice>>),
    VoicePack(Result<()>),
    VoiceProgress(String),
    Retry(u64, u8),
    Network(u64, String),
    Preliminary(u64, String),
    LocalPreview(u64, String),
    LocalAnswer(u64, String),
    Fallback(u64),
    Partial(u64, String),
    Answer(
        u64,
        Turn,
        Result<String>,
        Vec<azeroth_companion::knowledge::Citation>,
    ),
    FirstAudio(u64, Duration),
    Spoken(u64, Result<()>),
}

struct PendingAnswer {
    remote_capability: Option<providers::Capability>,
    master_query: Option<master_query::Query>,
    binding: Option<companion::Binding>,
    dialogue: bool,
    transient_review: bool,
    review_stamp: Option<azeroth_companion::session_state::FrameStamp>,
    started: Instant,
    local: Option<String>,
    preliminary: Option<(Duration, String)>,
    draft_voice: DraftVoice,
    reply_locale: Option<&'static str>,
    voice_end: Option<Instant>,
    first: Option<Duration>,
    partial: String,
}

impl PendingAnswer {
    fn new() -> Self {
        Self {
            remote_capability: None,
            master_query: None,
            binding: None,
            dialogue: false,
            transient_review: false,
            review_stamp: None,
            started: Instant::now(),
            local: None,
            preliminary: None,
            draft_voice: DraftVoice::Silent,
            reply_locale: None,
            voice_end: None,
            first: None,
            partial: String::new(),
        }
    }
}

struct App {
    settings_open: bool,
    settings_tab: ui::SettingsTab,
    windows: Vec<Choice>,
    selection: Option<Choice>,
    options: Options,
    settings: Settings,
    models: providers::Models,
    hybrid: hybrid::Hybrid,
    auto_attach: bool,
    watch: watch::Watch,
    control: control::Control,
    skill_library: skill_library::Library,
    skill_ui: ui::SkillPage,
    request_id: u64,
    request_scope: Arc<()>,
    session: Option<Session>,
    snapshot: Option<Arc<Snapshot>>,
    frozen: Option<question_images::Frozen>,
    texture: Option<[egui::TextureHandle; 2]>,
    gate: StoryGate,
    companion: companion::Companion,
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
    voice_timing: azeroth_companion::voice_timing::VoiceTiming,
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
            settings_open: false,
            settings_tab: ui::SettingsTab::default(),
            windows: Vec::new(),
            selection: None,
            options: Options::game_layout(),
            models: providers::Models::new(!settings.endpoint.trim().is_empty()),
            hybrid: hybrid::Hybrid::default(),
            auto_attach: true,
            settings,
            watch: watch::Watch::default(),
            control: control::Control::default(),
            skill_library: skill_library::Library::load(
                settings_path().map(|p| p.with_file_name("game-skills.json")),
            ),
            skill_ui: ui::SkillPage::default(),
            request_id: 0,
            request_scope: Arc::new(()),
            session: None,
            snapshot: None,
            frozen: None,
            texture: None,
            gate: StoryGate::default(),
            companion: companion::Companion::new(),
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
            voice_timing: Default::default(),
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
            notice: String::new(),
            capture_error: None,
            capture_started: None,
        };
        if !cfg!(test) {
            app.restore_personal_models();
        }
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
        self.companion.reset_capture();
        self.notice = "已停止捕捉和解说。".into();
    }

    fn review_delivery_valid(&self) -> bool {
        self.pending_answer
            .as_ref()
            .and_then(|p| p.review_stamp)
            .is_none_or(|stamp| {
                self.session
                    .as_ref()
                    .is_some_and(|session| session.question_guard()(stamp))
            })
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
                        // The fast local draft is always in Mandarin. Other
                        // voices wait for the full localized model response.
                        if self.speech_locale().unwrap_or("zh-CN") == "zh-CN"
                            && let Some(id) = self.say_answer(context, answer, ended)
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
                    self.companion.remember(&answer);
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
                    if id == self.request_id && !self.review_delivery_valid() {
                        self.cancel_agent_answer();
                        self.notice = "观测所属捕捉已失效，旧复盘已丢弃。".into();
                        continue;
                    }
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
                Event::Answer(_, mut turn, result, sources) => {
                    if !self.review_delivery_valid() {
                        self.cancel_agent_answer();
                        self.notice = "观测所属捕捉已失效，旧复盘已丢弃。".into();
                        continue;
                    }
                    let pending = self.pending_answer.take();
                    let transient = pending.as_ref().is_some_and(|p| p.transient_review);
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
                        Ok(mut answer) => {
                            if !answer.trim().is_empty()
                                && let Some(which) =
                                    pending.as_ref().and_then(|p| p.remote_capability)
                            {
                                self.note_model_use(which);
                            }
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
                            if !transient
                                && let Some(binding) =
                                    pending.as_ref().and_then(|p| p.binding.as_ref())
                            {
                                self.companion.split_dialogue(
                                    binding,
                                    &turn.question,
                                    &mut answer,
                                    Instant::now(),
                                );
                                self.companion
                                    .record_online(binding, &turn.question, &answer);
                            }
                            if answer.is_empty() && pending.as_ref().is_some_and(|p| p.dialogue) {
                                self.notice = "溪灯暂时保持安静。".into();
                                continue;
                            }
                            turn.answer = answer.clone();
                            if !transient {
                                self.companion.remember(&turn.answer);
                            }
                            if pending
                                .as_ref()
                                .and_then(|p| p.reply_locale)
                                .unwrap_or("zh-CN")
                                == self.speech_locale().unwrap_or("zh-CN")
                            {
                                self.speak_review(context, &turn, pending.as_ref());
                            }
                            // Keep casual exchanges out of unrelated game QA requests.
                            if !transient && !pending.as_ref().is_some_and(|p| p.dialogue) {
                                self.history.push(turn);
                                if self.history.len() > 3 {
                                    self.history.remove(0);
                                }
                            }
                            let label = if transient {
                                "溪灯 · 近期观测分析（提问时证据）"
                            } else if reviewed {
                                "溪灯 · 问答模型复核"
                            } else if self.hybrid.ready() {
                                "溪灯 · 问答模型"
                            } else {
                                "溪灯"
                            };
                            let completed = !answer.trim().is_empty();
                            self.caption(label, answer);
                            if completed && pending.is_some() {
                                self.caption_sources(&sources);
                            }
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
                        self.voice_timing.first_audio.record(elapsed);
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
        let snapshot_expired = self
            .snapshot
            .as_ref()
            .is_some_and(|frame| !fresh(frame) || !session.valid_snapshot(frame));
        if minimized || (video.is_none() && self.watch.has_picture()) {
            self.companion.timeline.reset();
            if self.watch.live.is_some() {
                self.stop_live();
                self.notice =
                    "游戏窗口不可见或画面已过期，已停止在线解说。恢复后可重新连接。".into();
            }
            if self.watch.has_picture() {
                self.stop_speech();
                self.companion.reset_capture();
            }
            self.watch.reset_picture();
            self.snapshot = None;
            self.frozen = None;
            self.texture = None;
            self.gate.reset_candidate();
        }
        if snapshot_expired {
            self.companion.timeline.reset();
            self.snapshot = None;
            self.refresh_live_context();
            self.gate.reset_candidate();
        }
        self.watch.update_picture(video.as_ref());
        if let Some(video) = &video {
            self.watch_vitals(context, video);
        }
        self.poll_live(context);
        self.poll_master_query(context);
        if let Some(next) = next {
            match next {
                Ok(frame)
                    if video.is_some()
                        && fresh(&frame)
                        && self
                            .session
                            .as_ref()
                            .is_some_and(|session| session.valid_snapshot(&frame)) =>
                {
                    self.capture_error = None;
                    let frame = Arc::new(frame);
                    self.snapshot = Some(frame.clone());
                    let moment = self.observe_game(context, &frame);
                    if !moment {
                        self.local_commentary(context, &frame);
                    }
                    if !moment
                        && self.proactive
                        && self.watch.live.is_none()
                        && self.mood == Mood::Idle
                    {
                        if let Some(place) = self.gate.observe(&frame.result, frame.time)
                            && self.allow_comment(&place.hint)
                        {
                            let story = place.hint.clone();
                            self.remember_comment(&story, None);
                            self.caption("旅途见闻", story.clone());
                            self.say(context, story);
                        }
                    } else {
                        self.gate.reset_candidate();
                    }

                    self.refresh_live_context();
                }
                Err(error) => {
                    self.capture_error = Some(error);
                    self.companion.timeline.reset();
                    self.snapshot = None;
                    self.refresh_live_context();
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

    /// Sources are a separate local display, not appended to the spoken
    /// answer or its model/memory history. They identify retrieved records
    /// without asserting that every statement in the answer is proven.
    fn caption_sources(&mut self, sources: &[azeroth_companion::knowledge::Citation]) {
        if sources.is_empty() {
            return;
        }
        let lines = sources
            .iter()
            .map(|item| {
                format!(
                    "{} · {}\n{} / {} / {}\n{}",
                    item.name, item.id, item.game, item.version, item.revision, item.source
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        self.caption(SOURCE_CAPTION, lines);
    }

    // Other local captions can arrive during a slow request. Attach the
    // failure to its actual question, without modifying the transcript.
    fn finish_question(&mut self, answered: bool) {
        if !answered {
            self.companion.abandon_chat_reply();
        }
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
        attachment: Option<question_images::Frozen>,
    ) {
        if question.trim().is_empty() {
            return;
        }
        let question: String = question.trim().chars().take(500).collect();
        let request = self.game_request(&question);
        if self.busy()
            && !(self.control.enabled() && request.is_some() && !self.manual_input_active())
        {
            return;
        }
        self.caption("你", question.clone());
        if let Some(request) = request {
            self.game_command(context, &question, request);
        } else {
            self.stop_speech();
            self.send_question(context, question, attachment, None, false, None, None);
        }
    }

    // Both input paths have already committed the user's text locally. Only
    // completed Q&A pairs go into the model's conversation history.
    fn send_question(
        &mut self,
        context: &egui::Context,
        question: String,
        attachment: Option<question_images::Frozen>,
        early: Option<hybrid::Early>,
        voice: bool,
        voice_end: Option<Instant>,
        voice_anchor: Option<QuestionFrame>,
    ) {
        self.control.forget_click();
        self.companion.prioritize_question();
        if self.try_local_spoiler_question(&question, attachment.is_some())
            || self.try_local_review_question(context, &question, attachment.is_some(), voice_end)
        {
            return;
        }
        // Explicit derived-history analysis uses only the configured ordinary
        // Q&A model. It does not join the live media session, upload screenshots,
        // route a game command, or inherit a frozen/voice-anchored screenshot.
        let review = azeroth_companion::timeline::model_review_request(&question);
        if let Some(prompt) = review {
            let unavailable = if prompt.is_empty() {
                Some("请使用“结合近期观测：具体问题”。")
            } else if attachment.is_some() {
                Some("近期观测分析只发送摘要，不混用冻结附图。请去掉附图后再问。")
            } else if self.watch.live.is_some() {
                Some("近期观测分析使用普通问答模型；请先停止在线解说。")
            } else if !self.has_model() {
                Some("请先接入问答模型，或使用“最近观测复盘”在本机查看。")
            } else {
                None
            };
            if let Some(message) = unavailable {
                self.caption("溪灯 · 近期观测", message.into());
                self.notice = "本次近期观测没有发送问答模型。".into();
                return;
            }
        }
        let review = review.is_some();
        // A manually attached preview always keeps its approved destination.
        let master = (attachment.is_none() && !review)
            .then(|| self.master_query(&question))
            .flatten();
        if master.is_some() && self.watch.live.is_some() {
            self.interrupt_agent();
        } else if self.watch.live.is_some() && self.companion.live_question.is_some() {
            self.finish_question(false);
        }
        if !review {
            self.player_talked(&question, attachment.is_some());
        }
        self.pending_caption = self.captions.len().checked_sub(1);
        self.first_audio = None;
        self.network.clear();
        if let Some(query) = master {
            self.start_master_query(context, query, voice_end);
            return;
        }
        if self.watch.live.is_some() {
            self.companion.event = None;
            self.ask_live(question, voice, voice_end, voice_anchor);
            return;
        }
        // A manual preview is independent of OCR. Only attach recognition
        // results if they describe the very same sample the user approved.
        let state =
            current_snapshot(self.session.as_ref(), self.snapshot.as_deref()).filter(|frame| {
                if review {
                    return false;
                }
                attachment.as_ref().is_none_or(|frozen| {
                    frame.capture_id == frozen.stamp.capture_id
                        && frame.seq == frozen.stamp.seq
                        && frame.time == frozen.stamp.observed_at
                        && frame.frame_size == frozen.stamp.size
                })
            });
        let mut result = state.map(|state| state.result.clone());
        // Only the user's ordinary auto-attachment can be routed locally. A
        // manually approved preview and real-time sessions keep their destination.
        let remote = self.has_model();
        let chat_reply =
            remote && !review && attachment.is_none() && self.companion.text_chat_reply(&question);
        let forever = self.options.game == azeroth_companion::model::GAME;
        let layout = self.options.clone();
        let mut automatic = if !review
            && attachment.is_none()
            && !chat_reply
            && self.auto_attach
            && ((forever && self.hybrid.ready()) || (remote && !self.image_unsupported()))
        {
            self.session.as_ref().and_then(|session| {
                voice_anchor
                    .filter(|frame| {
                        voice
                            && frame.video.time.elapsed() < FRAME_MAX_AGE
                            && session.question_guard()(frame.stamp())
                    })
                    .or_else(|| {
                        session
                            .question_frame()
                            .filter(|f| f.video.time.elapsed() < FRAME_MAX_AGE)
                    })
            })
        } else {
            None
        };
        let mut focus = automatic
            .as_ref()
            .filter(|_| {
                forever
                    && (assistant::focus::eligible(&question)
                        || assistant::preview::player_analysis(&question))
            })
            .and_then(|frame| question_images::locate(&frame.original, &layout));
        // The independent Windows OCR checks are calibrated for this layout.
        // Other sizes go directly to the configured model without a wasted pass.
        let local = automatic
            .as_ref()
            .filter(|frame| forever && frame.original.dimensions() == (1922, 1112))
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
            let report = azeroth_companion::knowledge::scope(&layout.game).search(&question, 2);
            let references = &report.matches;
            let binding = self.comment_binding();
            let notes = self.companion.notebook(&binding);
            let local = notes.local_reply(&question);
            let learn = local.is_some() || !references.is_empty();
            let cite_references = local.is_none() && !references.is_empty();
            let answer = if let Some(remembered) = local {
                remembered
            } else if !references.is_empty() {
                if report.status == azeroth_companion::knowledge::SearchStatus::Ambiguous {
                    format!(
                        "找到同名资料，请核对任务 ID 或详情。\n{}",
                        references
                            .iter()
                            .map(|r| format!("{} · {}", r.name, r.id))
                            .collect::<Vec<_>>()
                            .join("\n")
                    )
                } else {
                    references
                        .iter()
                        .map(|r| format!("{} · {}", r.name, r.hint))
                        .collect::<Vec<_>>()
                        .join("\n")
                }
            } else if let Some(recent) = self.watch.subtitle() {
                format!("刚才的本地观察\n{recent}")
            } else if clues.is_empty() {
                if self.session.is_none() {
                    "目前只能查本机资料。想自由聊天，请先在左侧「问答模型」里配置并测试文字连接。"
                        .into()
                } else if self.hybrid.ready() {
                    "本机快读需要清晰的角色框或选角页。任务、配装和分析问题请先在「模型接入」连接问答模型。".into()
                } else {
                    "目前没有可核对的画面线索。打开任务追踪或选中目标，再在模型设置里配置你的模型即可自由问答。".into()
                }
            } else {
                format!("未配置模型，先给你本地线索。{}", clues.join("\n"))
            };
            if learn {
                self.companion.record(&binding, &question, &answer);
                self.companion.remember(&answer);
            }
            let mut caption = answer.clone();
            if cite_references && let Some(info) = report.pack {
                caption.push_str(&format!(
                    "\n知识包声明：{} / {}",
                    info.version, info.revision
                ));
                for item in references {
                    caption.push_str(&format!("\n{}：{}", item.id, item.source));
                }
            }
            self.caption("溪灯 · 本地", caption);
            self.say_answer(context, answer, voice_end);
            return;
        }
        let destination = remote.then(|| self.model_settings());
        let may_fallback = remote && !self.image_unsupported();
        let previewer = if forever
            && local.is_none()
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
        let (prepared, cached_ocr) = prepared.unzip();
        let energy = previewer.is_some()
            && question.contains("职业")
            && automatic
                .as_ref()
                .is_some_and(|frame| question_images::energy_bar(&frame.original, &layout));
        let frame_stamp = attachment
            .as_ref()
            .map(|s| s.stamp)
            .or_else(|| automatic.as_ref().map(|frame| frame.stamp()));
        // Never mix OCR from a different frame with the final image, including
        // when voice anchoring or local prefetch kept an older sample.
        if let Some(stamp) = frame_stamp {
            result = state
                .filter(|f| {
                    f.capture_id == stamp.capture_id
                        && f.seq == stamp.seq
                        && f.time == stamp.observed_at
                        && f.frame_size == stamp.size
                })
                .map(|f| f.result.clone());
        }
        let capture = frame_stamp
            .and_then(|stamp| self.session.as_ref().map(|s| (s.question_guard(), stamp)));
        let mode = if review {
            "近期观测摘要 · 仅本轮 · 不附图".to_owned()
        } else if attachment.is_some() {
            "预览附图 · 全景＋原图局部".to_owned()
        } else if let Some(frame) = &automatic {
            let detail = match focus {
                Some(question_images::Focus::Selection { .. }) => "选中角色",
                Some(question_images::Focus::Player) => "玩家框与地名",
                None => "原图局部",
            };
            format!("附图 #{} · 全景＋{detail}", frame.video.seq)
        } else if chat_reply {
            "闲聊接话 · 仅文字".into()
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
        let (model, url) = self.vision_destination();
        let binding = self
            .companion
            .binding(&layout.game, &self.memory_route(&format!("{model}\n{url}")));
        let model = model.to_owned();
        if !review && self.companion.select_history(&binding) {
            self.history.clear();
        }
        let (mut agent_context, review_stamp) = if review {
            let (turn, stamp, quick) = self.one_turn_review_context(model, voice);
            self.caption("溪灯 · 本机事实（等待问答模型）", quick);
            (turn, stamp)
        } else {
            (
                self.companion.context(
                    &model,
                    &binding,
                    &question,
                    result.as_ref().filter(|_| focus.is_none() && !chat_reply),
                    voice,
                    &self.history,
                ),
                None,
            )
        };
        agent_context.reply_locale = self.speech_locale();
        let review_capture = review_stamp
            .and_then(|stamp| self.session.as_ref().map(|s| (s.question_guard(), stamp)));
        if chat_reply {
            agent_context.tools_enabled = false;
        }
        let mut pending = PendingAnswer::new();
        pending.voice_end = voice_end;
        pending.remote_capability = remote.then_some(if frame_stamp.is_some() {
            providers::Capability::Image
        } else {
            providers::Capability::Text
        });
        pending.binding = (!review).then_some(binding);
        pending.dialogue = agent_context.dialogue.is_some();
        pending.reply_locale = agent_context.reply_locale;
        pending.transient_review = review;
        pending.review_stamp = review_stamp;
        self.pending_answer = Some(pending);
        self.request_id += 1;
        let request_id = self.request_id;
        let scope = Arc::downgrade(&self.request_scope);
        self.notice = if local.is_some() {
            format!("LM Studio 本机识别 · {mode}")
        } else {
            format!("正在提问 · {mode}")
        };
        let history = if review || focus.is_some() || chat_reply {
            Vec::new()
        } else {
            self.history.clone()
        };
        let context = context.clone();
        let tx = self.tx.clone();
        let hud_reader = self.hybrid.hud_reader();
        thread::spawn(move || {
            let mut answered_locally = false;
            // The worker collects citations, delivering them atomically with
            // the final answer rather than adding a separate UI mailbox event.
            let mut answer_sources = Vec::new();
            let response = (|| -> Result<String> {
                let (ocr_tx, ocr_rx) = mpsc::sync_channel(1);
                let bytes = if let Some(frame) = attachment {
                    frame.encode()?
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
                                Some(rx) => {
                                    rx.recv_timeout(Duration::from_millis(350)).ok().flatten()
                                }
                                None => hud_reader(area, &image),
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
                    if review_stamp.is_some() {
                        anyhow::ensure!(
                            review_capture.as_ref().is_some_and(|(guard, stamp)| stamp
                                .observed_at
                                .elapsed()
                                <= Duration::from_secs(4)
                                && guard(*stamp)),
                            "近期观测已过期或捕捉范围变化，不再继续发送，请重新提问。"
                        );
                    }
                    if frame_stamp.is_some() {
                        anyhow::ensure!(
                            capture
                                .as_ref()
                                .is_some_and(|(visible, time)| visible(*time)),
                            "捕捉已停止、窗口状态变化或画面已失效，请重新附图。"
                        );
                    }
                    Ok(())
                };
                valid()?;
                let bytes = Arc::new(bytes);
                let images = bytes.iter().map(Vec::as_slice).collect::<Vec<_>>();
                let mut level_check = None;
                if let Some(reader) = local {
                    let (answer, check) = reader.answer(&question, &images, ocr_rx, prepared);
                    if let Some(answer) = answer {
                        answered_locally = true;
                        return Ok(answer);
                    }
                    level_check = check;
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
                let mode = if focus.is_some() { "focus" } else { "qa" };
                let agent = azeroth_companion::pi::Turn::begin(
                    agent_context,
                    mode,
                    &question,
                    images.len(),
                )?;
                valid()?;
                let answer = assistant::ask_agent(
                    &settings,
                    agent,
                    &question,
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
                            QuestionEvent::Sources(sources) => {
                                anyhow::ensure!(scope.upgrade().is_some(), "提问已取消。");
                                answer_sources = sources;
                                return Ok(());
                            }
                            QuestionEvent::Partial(text) => {
                                anyhow::ensure!(scope.upgrade().is_some(), "提问已取消。");
                                if level_check.is_some() {
                                    return Ok(());
                                }
                                Event::Partial(request_id, text)
                            }
                        };
                        let _ = tx.send(event);
                        context.request_repaint();
                        Ok(())
                    },
                )?;
                Ok(match level_check {
                    Some(check) => check.review(&answer),
                    None => answer,
                })
            })();
            let event = match response {
                Ok(text) if answered_locally => Event::LocalAnswer(request_id, text),
                other => {
                    let sources = if other.is_ok() {
                        answer_sources
                    } else {
                        Vec::new()
                    };
                    Event::Answer(
                        request_id,
                        Turn {
                            question,
                            answer: String::new(),
                        },
                        other,
                        sources,
                    )
                }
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

/// Query-time gate for UI and companion reads. A capture may invalidate
/// a sample between UI ticks; an old snapshot must not become fresh again.
fn current_snapshot<'a>(
    session: Option<&Session>,
    snapshot: Option<&'a Snapshot>,
) -> Option<&'a Snapshot> {
    snapshot.filter(|sample| fresh(sample) && session.is_some_and(|s| s.valid_snapshot(sample)))
}

fn fresh(snapshot: &Snapshot) -> bool {
    snapshot.time.elapsed() < Duration::from_secs(6)
}

fn settings_path() -> Option<PathBuf> {
    // Tests that exercise persistence inject an isolated temporary path.
    if cfg!(test) {
        return None;
    }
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
        self.poll_reflection(context);
        self.poll_initiative(context);
    }
}

impl App {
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
    use egui::vec2;

    #[test]
    fn retrieved_sources_are_local_captions_only_for_a_successful_current_answer() {
        let mut app = App::new();
        let ctx = egui::Context::default();
        app.speech = false;
        let citations = azeroth_companion::knowledge::scope(azeroth_companion::model::GAME)
            .search("悬赏黑石氏族", 1)
            .citations();
        let old = azeroth_companion::knowledge::scope(azeroth_companion::model::GAME)
            .search("湖畔镇", 1)
            .citations();
        app.request_id = 2;
        app.begin_request();
        app.pending_answer = Some(PendingAnswer::new());
        let turn = || Turn {
            question: "任务？".into(),
            answer: String::new(),
        };
        // Even well-formed sources are dropped with a stale or failed answer.
        app.tx
            .send(Event::Answer(1, turn(), Ok("旧回答".into()), old.clone()))
            .unwrap();
        app.poll(&ctx);
        assert!(app.captions.is_empty());
        app.tx
            .send(Event::Answer(
                2,
                turn(),
                Err(anyhow::anyhow!("取消")),
                citations.clone(),
            ))
            .unwrap();
        app.poll(&ctx);
        assert!(app.captions.is_empty() && app.history.is_empty());
        app.request_id = 3;
        app.begin_request();
        app.pending_answer = Some(PendingAnswer::new());
        app.tx
            .send(Event::Answer(2, turn(), Ok("迟到的回答".into()), old))
            .unwrap();
        app.tx
            .send(Event::Answer(3, turn(), Ok("真实回答".into()), citations))
            .unwrap();
        app.poll(&ctx);
        assert_eq!(app.history[0].answer, "真实回答");
        assert_eq!(app.captions.len(), 2);
        assert_eq!(app.captions[0].1, "真实回答");
        assert_eq!(app.captions[1].0, "本轮检索资料（非结论核验）");
        assert!(
            app.captions[1]
                .1
                .contains("https://wuxianwow.com/quest/128")
        );
        assert!(!app.captions[1].1.contains("湖畔镇 · zone:lakeshire"));
    }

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
            app.tx
                .send(Event::Answer(id, turn, result, Vec::new()))
                .unwrap();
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
    fn settings_navigation_preserves_the_session_draft_and_attachment_consent() {
        for size in [vec2(820., 600.), vec2(1060., 760.), vec2(1366., 1256.)] {
            let ctx = egui::Context::default();
            theme(&ctx);
            let mut app = App::new();
            app.settings = Settings {
                endpoint: "http://127.0.0.1:12345/v1".into(),
                model: "local-model".into(),
                key: String::new(),
            };
            app.models = providers::Models::new(true);
            app.session = Some(Session::synthetic_image(
                image::RgbaImage::new(320, 180),
                Duration::ZERO,
            ));
            app.watch
                .update_picture(app.session.as_ref().unwrap().video().as_ref());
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
            let pointer = |app: &mut App, pos, pressed| {
                let _ = draw(
                    app,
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
            };
            let click = |app: &mut App, name: &str| {
                let _ = draw(app, vec![]);
                let pos = locate(&draw(app, vec![]), name);
                for pressed in [true, false] {
                    pointer(app, pos, pressed);
                }
            };
            app.draft = "我正在输入的问题".into();
            app.caption("你", "上一个问题".into());
            let _ = draw(&mut app, vec![]);
            let output = draw(&mut app, vec![]);
            let switch = locate(&output, "授权操作");
            let settings = locate(&output, "设置");
            assert!((switch.y - settings.y).abs() < 2.);
            assert!((80.0..140.0).contains(&(settings.x - switch.x)));
            assert!(!app.control.enabled());
            for name in [
                "看图提问",
                "按一下说话",
                "连续语音",
                "预览附图",
                "停止捕捉",
                "上一个问题",
            ] {
                locate(&output, name);
            }
            for name in [
                "提问时自动附带当前画面",
                "输入设备",
                "AI 看图执行",
                "一键接入",
                "允许操作游戏",
                "播报音色",
            ] {
                assert!(
                    !output.shapes.iter().any(|s| matches!(&s.shape,
                    egui::Shape::Text(t) if t.galley.text() == name)),
                    "主界面仍显示 {name}"
                );
            }
            assert!(app.auto_attach && app.watch.live.is_none());
            click(&mut app, "设置");
            assert!(app.settings_open);
            let overview = draw(&mut app, vec![]);
            let mut previous = 0.;
            for label in [
                "文本问答",
                "截图问答",
                "定时看图",
                "游戏操作决策",
                "实时视频模型",
                "本地模型",
            ] {
                let position = locate(&overview, label);
                assert!(position.y > previous);
                previous = position.y;
            }
            locate(&overview, "测试结果");
            click(&mut app, "提问时自动附带当前画面");
            assert!(!app.auto_attach && app.watch.live.is_none());
            for (tab, label) in [
                ("语音输入", "输入设备"),
                ("语音播报", "播报音色"),
                ("游戏画面", "目标框位置"),
                ("游戏操作", "AI 看图执行"),
                ("Skill 管理", "导入 Skill"),
                ("知识与记忆", "重新加载知识包"),
                ("外观与浮窗", "显示桌面浮窗（鼠标穿透）"),
            ] {
                click(&mut app, tab);
                let output = draw(&mut app, vec![]);
                locate(&output, label);
                let switch = locate(&output, "授权操作");
                assert!((switch.y - locate(&output, "返回对话").y).abs() < 2.);
            }
            click(&mut app, "返回对话");
            assert!(!app.settings_open && app.session.is_some() && app.watch.has_picture());
            assert_eq!(app.draft, "我正在输入的问题");
            assert_eq!(app.captions.len(), 1);
            locate(&draw(&mut app, vec![]), "发送文字");

            // A manual attachment works without OCR and survives navigation,
            // but Enter must never bypass explicit confirmation.
            assert!(app.snapshot.is_none());
            app.session = Some(Session::synthetic_image(
                image::RgbaImage::new(320, 180),
                Duration::ZERO,
            ));
            let frame = app.session.as_ref().unwrap().question_frame().unwrap();
            click(&mut app, "预览附图");
            assert!(app.frozen.is_some() && app.texture.is_some());
            assert!(Arc::ptr_eq(
                &app.frozen.as_ref().unwrap().video,
                &frame.video
            ));
            assert_eq!(Arc::strong_count(&frame.original), 2);
            click(&mut app, "设置");
            let key = |key| egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            };
            let _ = draw(&mut app, vec![key(egui::Key::Escape)]);
            assert!(!app.settings_open);
            locate(&draw(&mut app, vec![]), "同意并发送此画面");
            ctx.memory_mut(|m| m.request_focus(egui::Id::new("chat-draft")));
            let _ = draw(&mut app, vec![key(egui::Key::Enter)]);
            assert!(app.frozen.is_some() && app.pending_answer.is_none());
            click(&mut app, "丢弃画面");
            assert!(app.texture.is_none() && app.frozen.is_none());
            assert_eq!(app.draft, "我正在输入的问题");

            // A synthetic capture cannot bind a game. A failed click must
            // stay off and explain why without navigating to settings.
            click(&mut app, "授权操作");
            assert!(!app.control.enabled() && !app.settings_open);
            assert!(app.captions.last().unwrap().1.contains("未能授权操作"));
            app.control.arm_inert_order();
            app.mood = Mood::Thinking;
            let active = draw(&mut app, vec![]);
            assert_eq!(switch, locate(&active, "授权操作"));
            locate(&active, "正在思考");
            locate(&active, "立即停止");
            click(&mut app, "授权操作");
            assert!(!app.control.enabled() && app.control.subtitle().is_none());
            assert!(app.session.is_some() && app.watch.has_picture());
            app.mood = Mood::Idle;
            // An emergency stop during a click on the track must not turn
            // the release into a new attempt to grant permission.
            let track = switch + vec2(53., 0.);
            let before = app.captions.len();
            app.control.arm_inert_order();
            let _ = draw(&mut app, vec![]);
            pointer(&mut app, track, true);
            app.disable_control("已急停。");
            pointer(&mut app, track, false);
            assert!(!app.control.enabled() && app.captions.len() == before);
            app.control.arm_inert_order();
            let _ = draw(&mut app, vec![]);
            pointer(&mut app, track, true);
            pointer(&mut app, track, false);
            assert!(!app.control.enabled());
            app.stop_capture();
            let before = app.captions.len();
            click(&mut app, "授权操作");
            assert_eq!(app.captions.len(), before);
            assert!(!app.control.enabled());
        }
    }

    #[test]
    fn preview_and_captions_render_offline_then_clear_on_stop() {
        let context = egui::Context::default();
        theme(&context);
        let mut app = App::new();
        let video = Arc::new(VideoFrame {
            time: Instant::now(),
            seq: 1,
            preview: image::RgbaImage::new(320, 180),
        });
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
                    app.watch.update_picture(Some(&video));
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
