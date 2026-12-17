use super::{ACCENT, App, MUTED, Mood, Options, Settings, Snapshot, egui, vitals::Vitals};
use azeroth_companion::{
    coach::Coach,
    realtime::{Event, Live, VideoFrame},
    vision::Vision,
};
use std::time::{Duration, Instant};

pub(super) enum Connection {
    Realtime(Live),
    Timed(Vision),
}

impl Connection {
    fn poll(&self) -> Option<Event> {
        match self {
            Self::Realtime(s) => s.poll(),
            Self::Timed(s) => s.poll(),
        }
    }

    fn ask(&self, question: String) -> anyhow::Result<()> {
        match self {
            Self::Realtime(s) => s.ask(question),
            Self::Timed(s) => s.ask(question),
        }
    }

    fn interrupt(&self) {
        match self {
            Self::Realtime(s) => s.interrupt(),
            Self::Timed(s) => s.interrupt(),
        }
    }
}

struct Picture {
    seq: u64,
    time: Instant,
    texture: egui::TextureHandle,
}

pub(super) struct Watch {
    coach: Coach,
    vitals: Vitals,
    bars: bool,
    local: bool,
    read_aloud: bool,
    settings: Settings,
    picture: Option<Picture>,
    pub live: Option<Connection>,
    destination: String,
    ready: bool,
    sent: u64,
    answering: bool,
    pub partial: String,
    pub last: Option<(Instant, String)>,
}

impl Default for Watch {
    fn default() -> Self {
        Self {
            coach: Coach::default(),
            vitals: Vitals::default(),
            bars: true,
            local: true,
            read_aloud: false,
            settings: Settings {
                endpoint: "wss://api.openai.com/v1/realtime".into(),
                model: "gpt-realtime".into(),
                key: String::new(),
            },
            picture: None,
            live: None,
            destination: String::new(),
            ready: false,
            sent: 0,
            answering: false,
            partial: String::new(),
            last: None,
        }
    }
}

impl Watch {
    pub fn status(&self) -> String {
        if self.timed() {
            format!("定时看图  ·  已提交 {} 帧", self.sent)
        } else if !self.ready {
            "正在连接实时模型…".into()
        } else {
            format!("实时推流中  ·  已发送 {} 帧", self.sent)
        }
    }

    fn timed(&self) -> bool {
        matches!(self.live, Some(Connection::Timed(_)))
    }

    pub fn reset_picture(&mut self) {
        self.picture = None;
        self.partial.clear();
        self.answering = false;
        self.last = None;
        self.coach = Coach::default();
        self.vitals = Vitals::default();
    }

    pub fn has_picture(&self) -> bool {
        self.picture.is_some()
    }

    pub fn update_picture(&mut self, context: &egui::Context, frame: Option<&VideoFrame>) {
        let Some(frame) = frame else { return };
        if self
            .picture
            .as_ref()
            .is_some_and(|picture| picture.seq == frame.seq)
        {
            return;
        }
        let pixels = &frame.preview;
        let image = egui::ColorImage::from_rgba_unmultiplied(
            [pixels.width() as usize, pixels.height() as usize],
            pixels.as_raw(),
        );
        if let Some(picture) = &mut self.picture {
            picture.texture.set(image, egui::TextureOptions::LINEAR);
            picture.seq = frame.seq;
            picture.time = frame.time;
        } else {
            self.picture = Some(Picture {
                texture: context.load_texture("live-view", image, egui::TextureOptions::LINEAR),
                seq: frame.seq,
                time: frame.time,
            });
        }
    }

    pub fn interrupt(&mut self) {
        if let Some(live) = &self.live {
            live.interrupt();
        }
        self.partial.clear();
        self.answering = false;
    }

    pub fn subtitle(&self) -> Option<&str> {
        if !self.partial.is_empty() {
            Some(&self.partial)
        } else {
            self.last
                .as_ref()
                .filter(|(time, _)| time.elapsed() < Duration::from_secs(15))
                .map(|(_, text)| text.as_str())
        }
    }
}

impl App {
    pub(super) fn start_online(&mut self, settings: Settings, timed: bool, allow_http: bool) {
        let Some(session) = &self.session else { return };
        if self.busy() || !self.watch.has_picture() || self.watch.live.is_some() {
            return;
        }
        let source = session.video_source();
        let result = if timed {
            Vision::start(&settings, allow_http, source).map(Connection::Timed)
        } else {
            Live::start(&settings, source).map(Connection::Realtime)
        };
        match result {
            Ok(live) => {
                self.stop_speech();
                self.frozen = None;
                self.texture = None;
                self.watch.last = None;
                self.watch.destination = format!("{}\n{}", settings.model, settings.endpoint);
                self.watch.live = Some(live);
                self.notice = if timed {
                    "已开始定时看图，正在请求第一条解说。"
                } else {
                    "正在建立实时会话，确认连接后开始发送画面。"
                }
                .into();
            }
            Err(error) => self.notice = error.to_string(),
        }
    }

    pub(super) fn watch_vitals(&mut self, context: &egui::Context, frame: &VideoFrame) {
        if self.watch.bars
            && self.options.target == Options::game_layout().target
            && let Some(text) = self.watch.vitals.observe(frame)
            && !self.watch.answering
            && self.watch.partial.is_empty()
        {
            self.commentary(context, "溪灯  /  血蓝提醒", text, false);
        }
    }

    pub(super) fn stop_live(&mut self) {
        if self.watch.live.take().is_none() {
            return;
        }
        self.watch.ready = false;
        self.watch.sent = 0;
        self.watch.interrupt();
        self.watch.coach = Coach::default();
        self.watch.last = None;
        self.stop_speech();
        // A transcript started on this connection must never cross over to
        // the separately configured one-shot provider.
        if let Some(cancel) = &self.listening_cancel {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.watch.destination.clear();
        self.notice = "已停止在线解说。主动观察已切回本地。".into();
    }

    pub(super) fn ask_live(&mut self, question: String) {
        let Some(live) = &self.watch.live else { return };
        match live.ask(question.clone()) {
            Ok(()) => {
                self.watch.partial.clear();
                self.watch.answering = true;
                self.caption("你", question);
                self.notice = "正在结合最近画面回答，随时可以继续提问。".into();
            }
            Err(error) => self.notice = error.to_string(),
        }
    }

    fn commentary(&mut self, context: &egui::Context, who: &str, text: String, answer: bool) {
        self.caption(who, text.clone());
        self.watch.last = Some((Instant::now(), text.clone()));
        if answer && self.narrator.previewing {
            self.stop_speech();
        }
        if (answer || self.watch.read_aloud) && self.mood == Mood::Idle {
            self.say(context, text);
        }
    }

    pub(super) fn local_commentary(&mut self, context: &egui::Context, frame: &Snapshot) {
        if self.watch.local
            && self.watch.live.is_none()
            && let Some(cue) =
                self.watch
                    .coach
                    .observe(frame.time, &frame.observation, &frame.result)
        {
            let text = format!("看到  {}\n建议  {}", cue.happened, cue.advice);
            self.commentary(context, "溪灯  /  本地观察", text, false);
        }
    }

    pub(super) fn poll_live(&mut self, context: &egui::Context) {
        while let Some(event) = self.watch.live.as_ref().and_then(Connection::poll) {
            match event {
                Event::Ready => {
                    self.watch.ready = true;
                    if !self.watch.timed() {
                        self.notice =
                            "已连接，正在对比画面。没有值得提醒的变化时会保持安静。".into();
                    }
                }
                Event::Uploaded(count) => self.watch.sent = count,
                Event::Partial(text) => self.watch.partial = text,
                Event::Final(text) => {
                    self.watch.partial.clear();
                    let answer = std::mem::take(&mut self.watch.answering);
                    self.notice = "继续观察中，随时可以插话。".into();
                    let who = if self.watch.timed() {
                        "溪灯  /  定时看图"
                    } else {
                        "溪灯  /  实时视觉"
                    };
                    self.commentary(context, who, text, answer);
                }
                Event::Quiet => {
                    self.watch.partial.clear();
                    if std::mem::take(&mut self.watch.answering) {
                        self.notice = "没有得到明确回答。试试打开对应面板再问。".into();
                    }
                }
                Event::Failed(message) => {
                    self.stop_live();
                    self.notice = format!("{message}。已停止上传，保留本地观察。");
                }
            }
        }
    }

    pub(super) fn watch_controls(&mut self, ui: &mut egui::Ui) {
        if let Some(picture) = &self.watch.picture {
            let size = picture.texture.size_vec2();
            ui.image((
                picture.texture.id(),
                size * (158.0 / size.y).min(ui.available_width() / size.x),
            ));
            ui.colored_label(
                MUTED,
                format!(
                    "窗口帧 #{}   ·   距采集 {} ms",
                    picture.seq,
                    picture.time.elapsed().as_millis()
                ),
            );
        }
        if self.options.target == Options::game_layout().target {
            if ui
                .checkbox(&mut self.watch.bars, "估算生命与法力（左下双条布局）")
                .changed()
            {
                self.watch.vitals = Vitals::default();
            }
            if let Some(status) = self.watch.vitals.status() {
                ui.colored_label(ACCENT, status);
            }
        }
        if self.watch.live.is_none()
            && ui
                .checkbox(&mut self.watch.local, "本地解说任务和目标变化")
                .changed()
        {
            self.watch.coach = Coach::default();
            self.watch.last = None;
        }
        ui.separator();
        ui.heading("02  ·  模型接入");
        if self.watch.live.is_none() {
            self.model_controls(ui);
            if self.manual_models() {
                ui.collapsing("全双工视频解说  /  Realtime", |ui| {
                    self.manual_realtime(ui)
                });
            }
        } else {
            ui.colored_label(ACCENT, &self.watch.destination);
            if self.watch.timed() {
                ui.label("画面有变化时约每 10 秒请求一次。提问会额外发送画面。");
            }
        }
        ui.add_enabled(
            self.speech,
            egui::Checkbox::new(&mut self.watch.read_aloud, "自动朗读解说和建议"),
        );
    }

    fn manual_realtime(&mut self, ui: &mut egui::Ui) {
        ui.label("填写支持图像输入的 Realtime WebSocket。地址和密钥仅本次使用。");
        let config = &mut self.watch.settings;
        if ui
            .add(
                egui::TextEdit::singleline(&mut config.endpoint)
                    .desired_width(270.0)
                    .hint_text("wss://主机/v1/realtime"),
            )
            .changed()
        {
            config.key.clear();
        }
        ui.add(
            egui::TextEdit::singleline(&mut config.model)
                .desired_width(270.0)
                .hint_text("实时模型名"),
        );
        ui.add(
            egui::TextEdit::singleline(&mut config.key)
                .password(true)
                .desired_width(270.0)
                .hint_text("实时 API Key"),
        );
        ui.colored_label(
            ACCENT,
            "将持续发送完整窗口，含聊天、角色名等。最多约每秒 1 帧，可能持续计费。",
        );
        let can_start = !self.busy() && self.watch.has_picture();
        if ui
            .add_enabled(can_start, egui::Button::new("同意并开始实时推流"))
            .clicked()
        {
            self.start_online(self.watch.settings.clone(), false, false);
        }
        if !self.watch.has_picture() {
            ui.colored_label(MUTED, "先开始捕捉，核对预览后再连接。");
        }
    }
}
