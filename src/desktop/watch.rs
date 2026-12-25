use super::providers::{Capability, Success};
use super::{ACCENT, App, Mood, Options, Settings, Snapshot, egui, vitals::Vitals};
use azeroth_companion::{
    coach::Coach,
    realtime::{Event, Live, Provider, VideoFrame},
    vision::{Vision, VoiceSample},
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

pub(super) enum Connection {
    Realtime(Live),
    Timed(Vision),
}

impl Connection {
    fn poll(&self) -> Option<(Event, Vec<azeroth_companion::knowledge::Citation>)> {
        match self {
            Self::Realtime(s) => s.poll_with_sources(),
            Self::Timed(s) => s.poll_with_sources(),
        }
    }

    fn ask(&self, question: String, sample: Option<VoiceSample>) -> anyhow::Result<()> {
        match self {
            Self::Realtime(s) => s.ask_with_sample(question, sample),
            Self::Timed(s) => s.ask_with_sample(question, sample),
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
    pending: Option<Arc<VideoFrame>>,
    texture: Option<egui::TextureHandle>,
    displayed: Option<Arc<egui::ColorImage>>,
}

enum ReplyKind {
    Visual,
    Dialogue,
}

struct PendingReply {
    kind: ReplyKind,
    voice_end: Option<Instant>,
}

impl PendingReply {
    fn new(kind: ReplyKind, voice_end: Option<Instant>) -> Self {
        Self { kind, voice_end }
    }
}

pub(super) struct Watch {
    coach: Coach,
    vitals: Vitals,
    bars: bool,
    local: bool,
    read_aloud: bool,
    pub(super) settings: Settings,
    picture: Option<Picture>,
    pub live: Option<Connection>,
    provider: Provider,
    destination: String,
    ready: bool,
    sent: u64,
    pending_reply: Option<PendingReply>,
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
            provider: Provider::OpenAi,
            destination: String::new(),
            ready: false,
            sent: 0,
            pending_reply: None,
            partial: String::new(),
            last: None,
        }
    }
}

impl Watch {
    pub(super) fn needs_attention(&self, now: Instant) -> bool {
        self.bars && self.vitals.needs_attention(now)
    }

    pub(super) fn route(&self) -> (&str, &str) {
        (
            self.destination.lines().next().unwrap_or_default(),
            &self.destination,
        )
    }

    fn take_player_reply(&mut self, automatic_moment: bool) -> Option<PendingReply> {
        self.pending_reply.take().filter(|_| !automatic_moment)
    }

    pub(super) fn responding(&self) -> bool {
        self.pending_reply.is_some()
    }

    fn visual_reply(&self, text: &str) -> bool {
        // Uploads are counted across the session, including interrupted turns.
        // Both transports omit the images for private dialogue.
        self.sent > 0
            && !matches!(
                self.pending_reply.as_ref().map(|p| &p.kind),
                Some(ReplyKind::Dialogue)
            )
            && !text.trim().is_empty()
    }

    pub(super) fn bailian(&self) -> bool {
        matches!(self.live, Some(Connection::Realtime(_))) && self.provider.is_bailian()
    }

    pub fn status(&self) -> String {
        if !self.timed()
            && matches!(
                self.pending_reply.as_ref().map(|p| &p.kind),
                Some(ReplyKind::Dialogue)
            )
        {
            "纯文字问答 · 暂停发送新画面".into()
        } else if self.timed() {
            format!("定时看图  ·  已提交 {} 帧", self.sent)
        } else if !self.ready {
            "正在连接实时模型…".into()
        } else if self.bailian() {
            format!("{}  ·  已发送 {} 帧", self.provider.label(), self.sent)
        } else {
            format!("实时推流中  ·  已发送 {} 帧", self.sent)
        }
    }

    pub(super) fn timed(&self) -> bool {
        matches!(self.live, Some(Connection::Timed(_)))
    }

    pub(super) fn ready(&self) -> bool {
        self.ready
    }

    pub fn reset_picture(&mut self) {
        self.picture = None;
        self.partial.clear();
        self.pending_reply = None;
        self.last = None;
        self.coach = Coach::default();
        self.vitals = Vitals::default();
    }

    pub(super) fn hide_preview(&mut self) {
        if let Some(picture) = &mut self.picture {
            picture.pending = None;
            picture.texture = None;
            picture.displayed = None;
        }
    }

    pub(super) fn preview(
        &mut self,
        context: &egui::Context,
        size: egui::Vec2,
    ) -> Option<&egui::TextureHandle> {
        let picture = self.picture.as_mut()?;
        if let Some(frame) = picture.pending.take() {
            let image = super::ui::display_image(&frame.preview, size * context.pixels_per_point());
            if picture.displayed.as_deref() == Some(&image) {
                return picture.texture.as_ref();
            }
            // Share the renderer's upload buffer for small sidebar previews.
            // Never retain a full-sized frame just to detect duplicate uploads.
            let image = Arc::new(image);
            picture.displayed = (image.pixels.len() <= 128 * 1024).then(|| image.clone());
            let options = egui::TextureOptions::LINEAR;
            match &mut picture.texture {
                // egui-wgpu can reuse both the texture and its bind group for a
                // partial update, even when the region covers the whole image.
                Some(tex) if tex.size() == image.size => tex.set_partial([0, 0], image, options),
                Some(tex) => tex.set(image, options),
                None => picture.texture = Some(context.load_texture("live-view", image, options)),
            }
        }
        picture.texture.as_ref()
    }

    pub(super) fn frame_info(&self) -> Option<String> {
        self.picture.as_ref().map(|p| {
            format!(
                "窗口帧 #{}  ·  距采集 {} ms",
                p.seq,
                p.time.elapsed().as_millis()
            )
        })
    }

    pub(super) fn vitals_status(&self) -> Option<String> {
        self.vitals.status()
    }

    pub fn has_picture(&self) -> bool {
        self.picture.is_some()
    }

    pub fn update_picture(&mut self, frame: Option<&Arc<VideoFrame>>) {
        let Some(frame) = frame else { return };
        // Capture status, hotkeys and model input stay live without a visible
        // preview. Only hold this reference until the UI draws or hides it.
        let picture = self.picture.get_or_insert_with(|| Picture {
            seq: frame.seq,
            time: frame.time,
            pending: None,
            texture: None,
            displayed: None,
        });
        if picture.seq != frame.seq || picture.texture.is_none() {
            picture.seq = frame.seq;
            picture.time = frame.time;
            picture.pending = Some(Arc::clone(frame));
        }
    }

    pub fn interrupt(&mut self) {
        if let Some(live) = &self.live {
            live.interrupt();
        }
        self.partial.clear();
        self.pending_reply = None;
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
        self.watch.destination = format!("{}\n{}", settings.model, settings.endpoint);
        let shared = azeroth_companion::pi::SharedContext::new(self.live_context("", false).1);
        shared.manage_automatic();
        let result = if timed {
            Vision::start_with_agent(&settings, allow_http, source, shared.clone())
                .map(Connection::Timed)
        } else {
            Live::start_with_provider(self.models.provider, &settings, source, shared.clone())
                .map(Connection::Realtime)
        };
        match result {
            Ok(live) => {
                self.reset_initiative();
                self.companion.discard_reflection();
                self.stop_voice_input();
                self.stop_speech();
                self.frozen = None;
                self.texture = None;
                self.watch.last = None;
                self.companion.live = Some(shared);
                self.watch.provider = self.models.provider;
                self.watch.live = Some(live);
                self.notice = if timed {
                    "已开始观察，等场景稳定且有新变化再解说。"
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
            && self.options.game == azeroth_companion::model::GAME
            && self.options.target == Options::game_layout().target
            && let Some(text) = self.watch.vitals.observe(frame)
            && !self.watch.responding()
            && self.watch.partial.is_empty()
        {
            self.pause_for_warning(frame.time);
            self.commentary(context, "溪灯  /  血蓝提醒", text, false);
        }
    }

    pub(super) fn stop_live(&mut self) {
        if self.watch.live.take().is_none() {
            return;
        }
        self.stop_initiative();
        self.companion.discard_reflection();
        self.companion.live = None;
        self.companion.live_question = None;
        self.companion.event = None;
        self.finish_voice_locally();
        if self.watch.responding() {
            self.finish_question(false);
        }
        self.watch.ready = false;
        self.watch.sent = 0;
        self.watch.interrupt();
        self.watch.coach = Coach::default();
        self.watch.last = None;
        self.stop_speech();
        self.watch.destination.clear();
        self.notice = "已停止在线解说。主动观察已切回本地。".into();
    }

    pub(super) fn ask_live(
        &mut self,
        question: String,
        voice: bool,
        voice_end: Option<Instant>,
        anchor: Option<super::QuestionFrame>,
    ) {
        let Some(live) = &self.watch.live else { return };
        let event = self.companion.event.is_some();
        let sample = if voice && !event && !self.watch.bailian() {
            self.session.as_ref().and_then(|session| {
                let frame = anchor?;
                let stamp = frame.stamp();
                let guard = session.question_guard();
                VoiceSample::new(frame.video, voice_end?, move || guard(stamp))
            })
        } else {
            None
        };
        let (binding, turn) = self.live_context_for_sample(&question, voice, sample.is_some());
        if self.watch.bailian() && turn.dialogue.is_some() {
            // Omni commits all buffered images. A private, text-only turn
            // must not inherit them or be added to the visual conversation.
            if self.watch.responding() {
                self.interrupt_agent();
            }
            self.finish_question(false);
            self.notice = "百炼推流期间仅支持画面问答。纯文字闲聊请先停止推流。".into();
            return;
        }
        let kind = if turn.dialogue.is_some() && !event {
            ReplyKind::Dialogue
        } else {
            ReplyKind::Visual
        };
        // Timing belongs to the accepted player question, not an automatic moment.
        let pending_reply = PendingReply::new(kind, if event || !voice { None } else { voice_end });
        self.watch.pending_reply = None;
        if let Some(shared) = &self.companion.live {
            shared.set_automatic(false);
            shared.replace(turn);
        }
        self.companion.live_question = (!event).then(|| (question.clone(), binding));
        match live.ask(question, sample) {
            Ok(()) => {
                self.watch.partial.clear();
                self.watch.pending_reply = Some(pending_reply);
                self.notice = "正在结合最近画面回答，随时可以继续提问。".into();
            }
            Err(error) => {
                self.companion.live_question = None;
                self.companion.event = None;
                self.refresh_live_context();
                self.finish_question(false);
                self.notice = error.to_string();
            }
        }
    }

    pub(super) fn commentary(
        &mut self,
        context: &egui::Context,
        who: &str,
        text: String,
        answer: bool,
    ) {
        self.commentary_with_timing(context, who, text, answer, None);
    }

    fn commentary_with_timing(
        &mut self,
        context: &egui::Context,
        who: &str,
        text: String,
        answer: bool,
        voice_end: Option<Instant>,
    ) {
        self.caption(who, text.clone());
        self.watch.last = Some((Instant::now(), text.clone()));
        if answer && self.narrator.previewing {
            self.stop_speech();
        }
        if (answer || self.watch.read_aloud) && self.mood == Mood::Idle {
            self.say_answer(context, text, voice_end.filter(|_| answer));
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
            let text = if cue.advice.trim().is_empty() {
                cue.happened
            } else {
                format!("看到  {}\n建议  {}", cue.happened, cue.advice)
            };
            if self.allow_comment(&text) {
                self.remember_comment(&text, None);
                self.commentary(context, "溪灯  /  本地观察", text, false);
            }
        }
    }

    pub(super) fn poll_live(&mut self, context: &egui::Context) {
        while let Some((event, sources)) = self.watch.live.as_ref().and_then(Connection::poll) {
            match event {
                Event::Ready => {
                    self.watch.ready = true;
                    if !self.watch.timed() {
                        // A real WebSocket session proves connectivity only.
                        // Timed mode reports Ready before any network request.
                        self.remember_model(Capability::Stream, Success::Connected);
                        self.notice =
                            "已连接，正在对比画面。没有值得提醒的变化时会保持安静。".into();
                    }
                }
                Event::Uploaded(count) => self.watch.sent = count,
                Event::Partial(text) => {
                    // Unsolicited text must pass the full semantic check before display.
                    if self.watch.responding() && self.companion.event.is_none() {
                        self.watch.partial = text;
                    }
                }
                Event::Final(mut text) => {
                    if self.watch.visual_reply(&text) {
                        self.note_model_use(if self.watch.timed() {
                            Capability::Timed
                        } else {
                            Capability::Stream
                        });
                    }
                    self.watch.partial.clear();
                    let moment = self.companion.event.take();
                    let reply = self.watch.take_player_reply(moment.is_some());
                    let answer = reply.is_some();
                    let voice_end = reply.and_then(|p| p.voice_end);
                    if answer {
                        self.finish_question(true);
                        if let Some((question, binding)) = self.companion.live_question.take() {
                            self.companion.split_dialogue(
                                &binding,
                                &question,
                                &mut text,
                                Instant::now(),
                            );
                            self.companion.record_online(&binding, &question, &text);
                        }
                        if text.is_empty() {
                            self.refresh_live_context();
                            self.notice = "溪灯暂时保持安静。".into();
                            continue;
                        }
                    } else if moment
                        .as_ref()
                        .is_some_and(|m| !self.moment_still_welcome(m))
                        || (moment.is_some() && !self.allow_moment_text(&text))
                        || (moment.is_none() && !self.allow_comment(&text))
                    {
                        self.refresh_live_context();
                        continue;
                    }
                    self.remember_comment(&text, moment.map(|m| m.key()).as_deref());
                    self.notice = "继续观察中，随时可以插话。".into();
                    let who = if self.watch.timed() {
                        "溪灯  /  定时看图"
                    } else {
                        "溪灯  /  实时视觉"
                    };
                    self.commentary_with_timing(context, who, text, answer, voice_end);
                    if answer {
                        self.caption_sources(&sources);
                    }
                }
                Event::Quiet => {
                    self.watch.partial.clear();
                    self.companion.live_question = None;
                    self.refresh_live_context();
                    if let Some(moment) = self.companion.event.take() {
                        self.watch.pending_reply = None;
                        if matches!(
                            moment,
                            azeroth_companion::companion_state::Moment::MapChanged { .. }
                        ) || !self.moment_still_welcome(&moment)
                        {
                            self.refresh_live_context();
                            continue;
                        }
                        let text = self.moment_line(&moment);
                        self.remember_comment(&text, Some(&moment.key()));
                        self.commentary(context, "溪灯  /  旅途", text, false);
                    } else if self.watch.pending_reply.take().is_some() {
                        self.finish_question(false);
                        self.notice = "没有得到明确回答。试试打开对应面板再问。".into();
                    }
                }
                Event::Failed(message) => {
                    self.online_check_failed(self.watch.timed(), &message);
                    self.stop_live();
                    self.notice = format!("{message}。已停止上传，保留本地观察。");
                }
            }
        }
    }

    pub(super) fn capture_preferences(&mut self, ui: &mut egui::Ui) {
        if self.options.game == azeroth_companion::model::GAME
            && self.options.target == Options::game_layout().target
        {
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
    }

    pub(super) fn model_preferences(&mut self, ui: &mut egui::Ui) {
        if let Some(live) = &self.watch.live {
            ui.colored_label(ACCENT, &self.watch.destination);
            let (reports, tokens) = match live {
                Connection::Realtime(session) => session.reported_usage(),
                Connection::Timed(session) => session.reported_usage(),
            };
            let usage = if reports > 0 {
                format!("服务已报告 {reports} 次用量，合计 {tokens} Token")
            } else {
                "服务尚未报告用量".into()
            };
            ui.label(format!("本次在线解说 · {usage}")).on_hover_text(
                "仅统计本次连接中服务返回的用量，包含在线提问。未报告的请求和上传也可能计费。",
            );
            if self.watch.timed() {
                ui.label("新场景自动对比每小时最多 12 次，提问和升级换图另计。");
            } else if self.watch.bailian() {
                ui.label(format!(
                    "{} · 正在发送窗口帧和合成静音，视频历史可能重复计费。",
                    self.watch.provider.label()
                ));
            } else {
                ui.label("后台跳过相似画面，每轮最多引用 2 帧。纯文字问答期间暂停发送新画面，结束后按原许可恢复。");
            }
        } else {
            self.model_controls(ui);
        }
    }

    pub(super) fn read_aloud_preference(&mut self, ui: &mut egui::Ui) {
        ui.add_enabled(
            self.speech,
            egui::Checkbox::new(&mut self.watch.read_aloud, "自动朗读解说和建议"),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_uploads_only_visible_new_frames_and_reuses_same_size_texture() {
        let context = egui::Context::default();
        let mut watch = Watch::default();
        let frame = |seq| {
            Arc::new(VideoFrame {
                seq,
                time: Instant::now(),
                preview: image::RgbaImage::new(640, 360),
            })
        };
        let size = egui::vec2(160., 120.);
        let first = frame(1);
        watch.update_picture(Some(&first));
        watch.hide_preview();
        assert!(watch.has_picture());
        assert_eq!(Arc::strong_count(&first), 1);
        assert!(watch.picture.as_ref().unwrap().texture.is_none());
        watch.update_picture(Some(&first));
        let texture = watch.preview(&context, size).unwrap();
        assert_eq!(texture.size(), [160, 90]);
        let id = texture.id();
        let delta = || context.tex_manager().write().take_delta();
        assert!(
            delta()
                .set
                .iter()
                .any(|(key, d)| *key == id && d.pos.is_none())
        );
        assert_eq!(Arc::strong_count(&first), 1);
        watch.update_picture(Some(&first));
        watch.preview(&context, size);
        assert!(delta().set.is_empty());
        watch.update_picture(Some(&frame(2)));
        assert_eq!(watch.preview(&context, size).unwrap().id(), id);
        assert!(delta().set.is_empty());
        let mut changed = frame(3);
        Arc::get_mut(&mut changed).unwrap().preview.fill(255);
        watch.update_picture(Some(&changed));
        assert_eq!(watch.preview(&context, size).unwrap().id(), id);
        assert_eq!(delta().set[0].1.pos, Some([0, 0]));
        watch.update_picture(Some(&frame(4)));
        assert_eq!(
            watch.preview(&context, size * 2.).unwrap().size(),
            [320, 180]
        );
        assert_eq!(delta().set[0].1.pos, None);
        watch.hide_preview();
        assert!(delta().free.contains(&id));
        assert!(watch.picture.as_ref().unwrap().displayed.is_none());
        assert!(watch.has_picture());
        watch.reset_picture();
        assert!(!watch.has_picture());
    }

    #[test]
    fn voice_end_is_consumed_only_by_its_player_reply() {
        let mut watch = Watch::default();
        let ended = Instant::now();
        watch.pending_reply = Some(PendingReply::new(ReplyKind::Visual, Some(ended)));
        assert_eq!(
            watch.take_player_reply(false).unwrap().voice_end,
            Some(ended)
        );
        assert!(watch.take_player_reply(false).is_none());
        watch.pending_reply = Some(PendingReply::new(ReplyKind::Dialogue, Some(ended)));
        watch.interrupt();
        assert!(watch.take_player_reply(false).is_none());
        watch.pending_reply = Some(PendingReply::new(ReplyKind::Visual, Some(ended)));
        watch.reset_picture();
        assert!(watch.take_player_reply(false).is_none());
        watch.pending_reply = Some(PendingReply::new(ReplyKind::Visual, Some(ended)));
        assert!(watch.take_player_reply(true).is_none());
        assert!(watch.take_player_reply(false).is_none());
        watch.pending_reply = Some(PendingReply::new(ReplyKind::Dialogue, None));
        assert_eq!(watch.take_player_reply(false).unwrap().voice_end, None);
    }

    #[test]
    fn text_only_replies_cannot_verify_visual_capabilities_after_an_upload() {
        let mut watch = Watch::default();
        assert!(!watch.visual_reply("还没有画面"));
        watch.sent = 1;
        watch.pending_reply = Some(PendingReply::new(ReplyKind::Visual, None));
        watch.interrupt();
        watch.pending_reply = Some(PendingReply::new(ReplyKind::Dialogue, None));
        assert!(watch.responding());
        assert!(!watch.visual_reply("聊天回复"));
        watch.sent += 1;
        assert!(!watch.visual_reply("推流仍在继续，但这次只发了文字"));

        watch.interrupt();
        assert!(!watch.responding());
        assert!(watch.visual_reply("主动解说"));
        watch.pending_reply = Some(PendingReply::new(ReplyKind::Visual, None));
        assert!(!watch.visual_reply("  "));
        assert!(watch.visual_reply("画面问答"));
    }
}
