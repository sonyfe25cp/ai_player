//! Low-frequency, explicitly enabled frame comparisons for HTTP vision models.
//! Each session has two request slots so a question can bypass a slow automatic
//! observation. A subsequent interruption replaces the one pending question.
use crate::{
    assistant::{self, Settings},
    knowledge::Citation,
    pi::{AutomaticPermit, Scene, SharedContext, Turn, TurnContext},
    realtime::{COMPARISON_WINDOW, Event, VideoFrame, media, question_context, skip_completion},
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::VecDeque,
    sync::{Arc, Condvar, Mutex},
    thread,
    time::{Duration, Instant},
};

const PERIOD: Duration = Duration::from_secs(10);
const MAX_FRAME_AGE: Duration = Duration::from_secs(3);
const MAX_REPLY_AGE: Duration = Duration::from_secs(20);
const NO_VIDEO: &str = "窗口无新画面，已停止图文解说";

type Source = Box<dyn Fn() -> Option<Arc<VideoFrame>> + Send>;

pub use crate::realtime::VoiceSample;

struct Question {
    prompt: String,
    context: Option<TurnContext>,
    sample: Option<VoiceSample>,
}

struct Frame {
    seq: u64,
    time: Instant,
    jpeg: Vec<u8>,
    detail: bool,
    scene: Arc<Scene>,
}

struct Queued {
    event: Event,
    permit: AutomaticPermit,
    dialogue: bool,
    automatic: bool,
    sources: Vec<Citation>,
}

struct State {
    stopped: bool,
    generation: u64,
    active: bool,
    pending: Option<Question>,
    next_auto: Instant,
    quiet: u8,
    last_frame: Option<Arc<Frame>>,
    last_scene: Option<Arc<Scene>>,
    last_text: String,
    uploaded: u64,
    events: VecDeque<Queued>,
}

impl State {
    fn emit(&mut self, event: Event) {
        self.enqueue(event, AutomaticPermit::default(), false, false);
    }

    fn enqueue(&mut self, event: Event, permit: AutomaticPermit, dialogue: bool, automatic: bool) {
        self.enqueue_with_sources(event, permit, dialogue, automatic, Vec::new());
    }

    fn enqueue_with_sources(
        &mut self,
        event: Event,
        permit: AutomaticPermit,
        dialogue: bool,
        automatic: bool,
        sources: Vec<Citation>,
    ) {
        if matches!(event, Event::Final(_) | Event::Quiet) {
            self.next_auto = Instant::now() + PERIOD;
        }
        if self.events.len() >= 16 {
            self.events.pop_front();
        }
        let sources = if !dialogue
            && !automatic
            && matches!(&event, Event::Final(text) if !text.is_empty())
        {
            sources
        } else {
            Vec::new()
        };
        self.events.push_back(Queued {
            event,
            permit,
            dialogue,
            automatic,
            sources,
        });
    }

    #[cfg(test)]
    fn poll(&mut self) -> Option<Event> {
        self.poll_with_sources().map(|(event, _)| event)
    }

    fn poll_with_sources(&mut self) -> Option<(Event, Vec<Citation>)> {
        let Queued {
            event,
            permit,
            dialogue,
            automatic,
            sources,
        } = loop {
            let entry = self.events.pop_front()?;
            if entry.permit.valid() {
                break entry;
            }
        };
        // A new question can discard queued answers. Never use those as the
        // previous answer. Let the desktop restore its observation context
        // before another automatic comparison snapshots it.
        if !dialogue && let Event::Final(text) = &event {
            self.last_text.clone_from(text);
        }
        if matches!(event, Event::Final(_) | Event::Quiet) {
            let quiet = matches!(event, Event::Quiet);
            permit.delivered(quiet);
            // Back off only after a delivered automatic skip. A cancelled
            // observation cannot delay the next turn or a player question.
            self.quiet = if automatic && quiet {
                (self.quiet + 1).min(2)
            } else {
                0
            };
            self.next_auto = Instant::now() + PERIOD * (1 << self.quiet);
        }
        Some((event, sources))
    }

    fn auto_due(&self) -> bool {
        Instant::now() >= self.next_auto
            && !self
                .events
                .iter()
                .any(|q| matches!(q.event, Event::Final(_) | Event::Quiet) && q.permit.valid())
    }

    fn steer(&mut self, prompt: Option<String>) {
        self.generation += 1;
        self.active = false;
        self.pending = prompt.map(|prompt| Question {
            prompt,
            context: None,
            sample: None,
        });
        self.quiet = 0;
        self.next_auto = Instant::now() + PERIOD;
        self.events
            .retain(|q| matches!(q.event, Event::Ready | Event::Uploaded(_)));
    }

    fn stop(&mut self) {
        self.stopped = true;
        self.last_frame = None;
        self.pending = None;
        self.events.clear();
    }
}

struct Session {
    settings: Settings,
    agent: Option<SharedContext>,
    allow_remote_http: bool,
    source: Mutex<Source>,
    state: Mutex<State>,
    usage: assistant::Usage,
    wake: Condvar,
}

pub struct Vision(Arc<Session>);

impl Vision {
    pub fn start(
        settings: &Settings,
        allow_remote_http: bool,
        source: impl Fn() -> Option<Arc<VideoFrame>> + Send + 'static,
    ) -> Result<Self> {
        Self::open(settings, allow_remote_http, source, None)
    }

    pub fn start_with_agent(
        settings: &Settings,
        allow_remote_http: bool,
        source: impl Fn() -> Option<Arc<VideoFrame>> + Send + 'static,
        context: SharedContext,
    ) -> Result<Self> {
        Self::open(settings, allow_remote_http, source, Some(context))
    }

    fn open(
        settings: &Settings,
        allow_remote_http: bool,
        source: impl Fn() -> Option<Arc<VideoFrame>> + Send + 'static,
        agent: Option<SharedContext>,
    ) -> Result<Self> {
        assistant::endpoint_for(&settings.endpoint, allow_remote_http)?;
        ensure!(!settings.model.trim().is_empty(), "请填写视觉模型名");
        let handle = Self(Arc::new(Session {
            settings: settings.clone(),
            agent,
            allow_remote_http,
            source: Mutex::new(Box::new(source)),
            usage: assistant::Usage::default(),
            state: Mutex::new(State {
                stopped: false,
                generation: 0,
                active: false,
                pending: None,
                next_auto: Instant::now(),
                quiet: 0,
                last_frame: None,
                last_scene: None,
                last_text: String::new(),
                uploaded: 0,
                events: VecDeque::from([Queued {
                    event: Event::Ready,
                    permit: AutomaticPermit::default(),
                    dialogue: false,
                    automatic: false,
                    sources: Vec::new(),
                }]),
            }),
            wake: Condvar::new(),
        }));
        for _ in 0..2 {
            let session = handle.0.clone();
            thread::Builder::new()
                .name("vision".into())
                .spawn(move || session.run())?;
        }
        Ok(handle)
    }

    pub fn poll(&self) -> Option<Event> {
        self.poll_with_sources().map(|(event, _)| event)
    }

    pub fn poll_with_sources(&self) -> Option<(Event, Vec<Citation>)> {
        self.0.state.lock().unwrap().poll_with_sources()
    }

    /// Number of service reports and total tokens reported in this session.
    pub fn reported_usage(&self) -> (u64, u64) {
        self.0.usage.totals()
    }

    pub fn ask(&self, question: String) -> Result<()> {
        self.ask_with_sample(question, None)
    }

    pub fn ask_with_sample(&self, question: String, sample: Option<VoiceSample>) -> Result<()> {
        ensure!(!question.trim().is_empty(), "请输入问题");
        let mut state = self.0.state.lock().unwrap();
        ensure!(!state.stopped, "图文解说已停止");
        state.steer(Some(question.trim().chars().take(500).collect()));
        if let Some(pending) = state.pending.as_mut() {
            pending.context = self
                .0
                .agent
                .as_ref()
                .map(|agent| question_context(agent, &pending.prompt));
            if !pending.prompt.starts_with("【溪灯事件】")
                && pending
                    .context
                    .as_ref()
                    .is_none_or(|c| c.dialogue.is_none())
            {
                pending.sample = sample.filter(VoiceSample::valid);
                if pending.sample.is_some() {
                    // Current local OCR may describe a different frame.
                    if let Some(context) = &mut pending.context {
                        context.observed = serde_json::Value::Null;
                    }
                }
            }
        }
        self.0.wake.notify_all();
        Ok(())
    }

    pub fn interrupt(&self) {
        let mut state = self.0.state.lock().unwrap();
        if !state.stopped {
            state.steer(None);
            self.0.wake.notify_all();
        }
    }
}

impl Drop for Vision {
    fn drop(&mut self) {
        self.0.state.lock().unwrap().stop();
        self.0.wake.notify_all();
    }
}

impl Session {
    fn frame(&self) -> Result<Arc<VideoFrame>> {
        (self.source.lock().unwrap())()
            .filter(|frame| frame.time.elapsed() <= MAX_FRAME_AGE)
            .context(NO_VIDEO)
    }

    fn next(&self) -> Option<(u64, Question, AutomaticPermit)> {
        let mut state = self.state.lock().unwrap();
        loop {
            if state.stopped {
                return None;
            }
            // After the comparison window keep only the tiny scene sample,
            // even during a long pause or when the hourly budget is spent.
            if state
                .last_frame
                .as_ref()
                .is_some_and(|f| f.time.elapsed() > COMPARISON_WINDOW)
            {
                state.last_frame = None;
            }
            if !state.active {
                if let Some(prompt) = state.pending.take() {
                    state.active = true;
                    return Some((state.generation, prompt, AutomaticPermit::default()));
                }
                if state.auto_due()
                    && let Some(permit) = AutomaticPermit::prepare(self.agent.as_ref())
                {
                    state.active = true;
                    state.next_auto = Instant::now() + PERIOD;
                    return Some((
                        state.generation,
                        Question {
                            prompt: String::new(),
                            context: None,
                            sample: None,
                        },
                        permit,
                    ));
                }
            }
            // Check visibility even while the other worker is in blocking HTTP.
            let (guard, waited) = self
                .wake
                .wait_timeout(state, Duration::from_millis(250))
                .unwrap();
            state = guard;
            if waited.timed_out() && !state.stopped {
                drop(state);
                let hidden = self.frame().is_err();
                state = self.state.lock().unwrap();
                if hidden && !state.stopped {
                    state.stop();
                    state.emit(Event::Failed(NO_VIDEO.into()));
                    self.wake.notify_all();
                }
            }
        }
    }

    fn run(&self) {
        while let Some((generation, question, permit)) = self.next() {
            let Question {
                prompt,
                context,
                sample,
            } = question;
            let context = context.or_else(|| {
                self.agent
                    .as_ref()
                    .map(|agent| question_context(agent, &prompt))
            });
            let dialogue = context.as_ref().is_some_and(|c| c.dialogue.is_some());
            let result = match context {
                Some(context) if dialogue => self.chat(generation, &prompt, &permit, context),
                context => self.observe(generation, &prompt, &permit, context, sample),
            };
            let mut state = self.state.lock().unwrap();
            if state.stopped || state.generation != generation {
                continue;
            }
            state.active = false;
            if !permit.valid() {
                self.wake.notify_all();
                continue;
            }
            match result {
                Err(error) => {
                    state.stop();
                    state.emit(Event::Failed(error.to_string()));
                }
                Ok(None) => {}
                Ok(Some((Event::Final(text), _)))
                    if skip_completion(&text, dialogue)
                        || (prompt.is_empty() && state.last_text == text) =>
                {
                    state.enqueue(Event::Quiet, permit, false, prompt.is_empty())
                }
                Ok(Some((event, sources))) => {
                    state.enqueue_with_sources(event, permit, dialogue, prompt.is_empty(), sources)
                }
            }
            self.wake.notify_all();
        }
    }

    // A player replying to a conversation still requires the authorized
    // window to be visible. No JPEG, prior frame or last visual cue is needed.
    fn chat(
        &self,
        generation: u64,
        prompt: &str,
        permit: &AutomaticPermit,
        context: TurnContext,
    ) -> Result<Option<(Event, Vec<Citation>)>> {
        self.frame()?;
        let started = Instant::now();
        let turn = Turn::begin(context, "timed", prompt, 0)?;
        ensure!(turn.plan().dialogue.is_some(), "定时接话模式已变更");
        self.frame()?;
        if started.elapsed() >= MAX_REPLY_AGE {
            return Ok(Some((Event::Quiet, Vec::new())));
        }
        {
            let state = self.state.lock().unwrap();
            if state.stopped || state.generation != generation || !permit.valid() {
                return Ok(None);
            }
        }
        let text = assistant::ask_frames_metered(
            &self.settings,
            prompt,
            &[],
            "",
            self.allow_remote_http,
            turn.plan(),
            &self.usage,
        )?;
        self.finish(generation, permit, started, Some(turn), text)
    }

    fn observe(
        &self,
        generation: u64,
        prompt: &str,
        permit: &AutomaticPermit,
        context: Option<TurnContext>,
        sample: Option<VoiceSample>,
    ) -> Result<Option<(Event, Vec<Citation>)>> {
        let latest = self.frame()?;
        let sample = sample.filter(VoiceSample::valid);
        let frame = sample.as_ref().map(|s| s.frame.clone()).unwrap_or(latest);
        let scene = Scene::sample(&frame.preview);
        let automatic = prompt.is_empty();
        let milestone = prompt.starts_with("【溪灯事件】");
        if automatic && !permit.changed(Some(&scene)) {
            return Ok(None);
        }
        let detail = media::compact_detail(&frame.preview, !automatic && !milestone);
        let cached = {
            let state = self.state.lock().unwrap();
            if state.stopped || state.generation != generation || !permit.valid() {
                return Ok(None);
            }
            if automatic
                && state
                    .last_scene
                    .as_ref()
                    .is_some_and(|old| !scene.differs(old))
            {
                return Ok(None);
            }
            state
                .last_frame
                .as_ref()
                .filter(|old| {
                    old.seq == frame.seq && old.time == frame.time && old.detail == detail
                })
                .cloned()
        };
        let current = match cached {
            Some(cached) => cached,
            None => Arc::new(Frame {
                seq: frame.seq,
                time: frame.time,
                jpeg: media::timed_jpeg(&frame.preview, detail)?,
                detail,
                scene,
            }),
        };
        drop(frame);
        // No locks are held during JPEG compression or network I/O. Recheck
        // consent, visibility and freshness immediately before dispatch.
        self.frame()?;
        if sample.as_ref().is_some_and(|s| !s.valid()) {
            return Ok(Some((Event::Quiet, Vec::new())));
        }
        ensure!(current.time.elapsed() <= MAX_FRAME_AGE, NO_VIDEO);
        let (prior, previous) = {
            let mut state = self.state.lock().unwrap();
            if state.stopped || state.generation != generation || !permit.valid() {
                return Ok(None);
            }
            state.next_auto = Instant::now() + PERIOD;
            let same = state
                .last_frame
                .as_ref()
                .is_some_and(|f| f.jpeg == current.jpeg);
            if automatic && same {
                return Ok(None);
            }
            let prior = state.last_frame.clone().filter(|old| {
                sample.is_none()
                    && !milestone
                    && !same
                    && old.time < current.time
                    && current.time.duration_since(old.time) <= COMPARISON_WINDOW
                    && current.scene.differs(&old.scene)
                    && if automatic {
                        current.scene.overlaps(&old.scene)
                    } else {
                        media::asks_for_change(prompt)
                    }
            });
            (prior, state.last_text.clone())
        };
        let mut frames = Vec::with_capacity(2);
        let mut offset = 0;
        if let Some(old) = &prior {
            frames.push((old.jpeg.as_slice(), 0));
            offset = current.time.duration_since(old.time).as_millis() as u64;
        }
        frames.push((current.jpeg.as_slice(), offset));
        // Agent planning may outlive an interruption. It runs on this worker
        // without any session lock. Do not count or reuse an unsent sample.
        let turn = context
            .map(|context| Turn::begin(context, "timed", prompt, frames.len()))
            .transpose()?;
        self.frame()?;
        if current.time.elapsed() > MAX_FRAME_AGE || sample.as_ref().is_some_and(|s| !s.valid()) {
            return Ok(Some((Event::Quiet, Vec::new())));
        }
        {
            let mut state = self.state.lock().unwrap();
            if state.stopped
                || state.generation != generation
                || !permit.start(Some(&current.scene))
            {
                return Ok(None);
            }
            if sample.as_ref().is_some_and(|s| !s.valid()) {
                return Ok(Some((Event::Quiet, Vec::new())));
            }
            // A historical speech sample is not the newest automatic scene.
            if state
                .last_frame
                .as_ref()
                .is_none_or(|old| old.time <= current.time)
            {
                state.last_scene = Some(current.scene.clone());
                state.last_frame = Some(current.clone());
            }
            state.uploaded += frames.len() as u64;
            let count = state.uploaded;
            state.emit(Event::Uploaded(count));
        }
        // Only the encoded request needs to survive blocking model I/O.
        drop(sample);
        let text = assistant::ask_frames_metered(
            &self.settings,
            prompt,
            &frames,
            &previous,
            self.allow_remote_http,
            turn.as_ref().map(Turn::plan).unwrap_or(&Default::default()),
            &self.usage,
        )?;
        self.finish(generation, permit, current.time, turn, text)
    }

    fn finish(
        &self,
        generation: u64,
        permit: &AutomaticPermit,
        started: Instant,
        turn: Option<Turn>,
        text: String,
    ) -> Result<Option<(Event, Vec<Citation>)>> {
        self.frame()?;
        if started.elapsed() >= MAX_REPLY_AGE {
            return Ok(Some((Event::Quiet, Vec::new())));
        }
        if let Some(turn) = turn {
            {
                let state = self.state.lock().unwrap();
                if state.stopped || state.generation != generation || !permit.valid() {
                    return Ok(None);
                }
            }
            let completed = turn.finish_with_sources(&text)?;
            self.frame()?;
            if started.elapsed() >= MAX_REPLY_AGE {
                return Ok(Some((Event::Quiet, Vec::new())));
            }
            return Ok(Some((Event::Final(completed.text), completed.sources)));
        }
        Ok(Some((Event::Final(text), Vec::new())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pi::{Action, Decision, Dialogue, Interest};
    use axum::{Json, Router, routing::post};
    use image::{Rgba, RgbaImage};
    use serde_json::{Value, json};
    use tokio::{
        sync::{mpsc, oneshot},
        time::{sleep, timeout},
    };

    type Request = (Value, oneshot::Sender<String>);
    const WAIT: Duration = Duration::from_secs(3);

    async fn gateway() -> (Settings, mpsc::Receiver<Request>) {
        let (tx, rx) = mpsc::channel(4);
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move |Json(body): Json<Value>| {
                let tx = tx.clone();
                async move {
                    let (answer, result) = oneshot::channel();
                    let _ = tx.send((body, answer)).await;
                    let text = result.await.unwrap_or_default();
                    Json(json!({"choices":[{"message":{"content":text}}], "usage":{"prompt_tokens":30,"completion_tokens":5}}))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let settings = Settings {
            endpoint: format!("http://{}", listener.local_addr().unwrap()),
            model: "offline-test".into(),
            ..Settings::default()
        };
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (settings, rx)
    }

    fn frame(time: Instant, value: u8) -> Arc<VideoFrame> {
        Arc::new(VideoFrame {
            time,
            seq: u64::from(value),
            preview: RgbaImage::from_pixel(16, 16, Rgba([value, 0, 0, 255])),
        })
    }

    async fn event(vision: &Vision) -> Event {
        timeout(WAIT, async {
            loop {
                if let Some(event) = vision.poll() {
                    return event;
                }
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn timed_sources_are_delivered_with_the_only_completed_generation() {
        let (settings, mut requests) = gateway().await;
        let context = SharedContext::new(TurnContext {
            model: settings.model.clone(),
            ..Default::default()
        });
        context.manage_automatic();
        let vision = Vision::start_with_agent(
            &settings,
            false,
            || Some(frame(Instant::now(), 42)),
            context,
        )
        .unwrap();
        assert!(matches!(event(&vision).await, Event::Ready));
        vision.ask("悬赏黑石氏族任务怎么做？".into()).unwrap();
        let (_, old) = timeout(WAIT, requests.recv()).await.unwrap().unwrap();
        assert!(matches!(event(&vision).await, Event::Uploaded(_)));
        vision.ask("湖畔镇地图在哪里？".into()).unwrap();
        let (_, answer) = timeout(WAIT, requests.recv()).await.unwrap().unwrap();
        assert!(matches!(event(&vision).await, Event::Uploaded(_)));
        let _ = old.send("取消的问题".into());
        answer.send("当前回答".into()).unwrap();
        let (reply, sources) = timeout(WAIT, async {
            loop {
                if let Some(value) = vision.poll_with_sources() {
                    break value;
                }
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert!(matches!(reply, Event::Final(text) if text == "当前回答"));
        assert!(sources.iter().any(|s| s.id == "zone:lakeshire"));
        assert!(!sources.iter().any(|s| s.id == "quest:128"));
    }

    #[tokio::test]
    async fn speech_sample_uses_the_end_frame_or_falls_back_when_invalid() {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let (settings, mut requests) = gateway().await;
        let ended = Instant::now();
        let earlier = frame(ended, 12);
        let latest = frame(ended + Duration::from_millis(1), 230);
        let expected = |f: &Arc<VideoFrame>| {
            STANDARD.encode(
                media::timed_jpeg(&f.preview, media::compact_detail(&f.preview, true)).unwrap(),
            )
        };
        let normal = TurnContext {
            model: settings.model.clone(),
            observed: json!({"ocr":"newer-scene-ocr"}),
            ..Default::default()
        };
        let shared = SharedContext::new(normal.clone());
        shared.manage_automatic();
        let feed = latest.clone();
        let vision =
            Vision::start_with_agent(&settings, false, move || Some(feed.clone()), shared.clone())
                .unwrap();
        assert!(matches!(event(&vision).await, Event::Ready));
        assert!(
            VoiceSample::new(earlier.clone(), ended + Duration::from_secs(1), || true).is_none()
        );
        assert!(
            VoiceSample::new(
                frame(ended - Duration::from_secs(4), 1),
                ended - Duration::from_secs(4),
                || true
            )
            .is_none()
        );
        let allowed = Arc::new(std::sync::atomic::AtomicBool::new(true));
        for keep in [true, false] {
            allowed.store(true, std::sync::atomic::Ordering::SeqCst);
            let guard = allowed.clone();
            let sample = VoiceSample::new(earlier.clone(), ended, move || {
                guard.load(std::sync::atomic::Ordering::SeqCst)
            })
            .unwrap();
            allowed.store(keep, std::sync::atomic::Ordering::SeqCst);
            vision
                .ask_with_sample("现在是什么？".into(), Some(sample))
                .unwrap();
            let (body, answer) = timeout(WAIT, requests.recv()).await.unwrap().unwrap();
            let wire = body.to_string();
            assert!(wire.contains(&expected(if keep { &earlier } else { &latest })));
            assert!(!wire.contains(&expected(if keep { &latest } else { &earlier })));
            if keep {
                assert!(!wire.contains("newer-scene-ocr"));
            }
            answer.send("本轮回答".into()).unwrap();
            assert!(matches!(event(&vision).await, Event::Uploaded(_)));
            assert!(matches!(event(&vision).await, Event::Final(_)));
        }
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let guard = calls.clone();
        let recent = frame(Instant::now(), 12);
        let sample = VoiceSample::new(recent.clone(), recent.time, move || {
            guard.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 3
        })
        .unwrap();
        vision
            .ask_with_sample("已经切换窗口？".into(), Some(sample))
            .unwrap();
        assert!(matches!(event(&vision).await, Event::Quiet));
        assert!(requests.try_recv().is_err());
        shared.replace(TurnContext {
            dialogue: Some(Dialogue {
                ask: false,
                close: false,
            }),
            ..normal
        });
        let recent = frame(Instant::now(), 12);
        let sample = VoiceSample::new(recent.clone(), recent.time, || true).unwrap();
        vision
            .ask_with_sample("我觉得挺好".into(), Some(sample))
            .unwrap();
        let (body, answer) = timeout(WAIT, requests.recv()).await.unwrap().unwrap();
        assert!(!body.to_string().contains("image_url"));
        answer.send("[=说]不错。".into()).unwrap();
        assert!(matches!(event(&vision).await, Event::Final(_)));
    }

    #[tokio::test]
    async fn slow_answers_wait_for_delivery_and_cancelled_text_is_not_recalled() {
        let (settings, mut requests) = gateway().await;
        let vision = Vision::start(&settings, false, || Some(frame(Instant::now(), 1))).unwrap();
        let (_, reply) = timeout(WAIT, requests.recv()).await.unwrap().unwrap();
        let mut state = vision.0.state.lock().unwrap();
        state.events.clear();
        state.last_text = "已显示".into();
        state.next_auto = Instant::now();
        state.emit(Event::Final("未显示".into()));
        assert!(state.next_auto > Instant::now());
        state.next_auto = Instant::now();
        assert!(!state.auto_due());
        state.steer(Some("插话".into()));
        assert_eq!(state.last_text, "已显示");
        state.emit(Event::Final("最新回答".into()));
        state.next_auto = Instant::now();
        assert!(matches!(state.poll(), Some(Event::Final(_))));
        assert_eq!(state.last_text, "最新回答");
        assert!(!state.auto_due());
        state.stop();
        drop(state);
        let _ = reply.send("略".into());
    }

    #[tokio::test]
    async fn managed_checks_pause_and_revocation_even_after_a_result_is_queued() {
        let (settings, mut requests) = gateway().await;
        let context = SharedContext::new(crate::pi::TurnContext {
            model: settings.model.clone(),
            ..Default::default()
        });
        context.manage_automatic();
        let vision = Vision::start_with_agent(
            &settings,
            false,
            || Some(frame(Instant::now(), 50)),
            context.clone(),
        )
        .unwrap();
        assert!(matches!(event(&vision).await, Event::Ready));
        assert!(
            timeout(Duration::from_millis(400), requests.recv())
                .await
                .is_err()
        );
        assert_eq!(context.automatic_requests(), 0);
        context.set_automatic(true);
        let (_, answer) = timeout(WAIT, requests.recv()).await.unwrap().unwrap();
        assert!(matches!(event(&vision).await, Event::Uploaded(1)));
        assert_eq!(context.automatic_requests(), 1);
        answer.send("不可显示的自动解说".into()).unwrap();
        timeout(WAIT, async {
            while vision.0.state.lock().unwrap().events.is_empty() {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        context.set_automatic(false);
        context.set_automatic(true);
        assert!(vision.poll().is_none());
        assert!(vision.0.state.lock().unwrap().last_text.is_empty());
        context.set_automatic(false);
        for prompt in ["背包还剩几格？", "【溪灯事件】升级"] {
            vision.ask(prompt.into()).unwrap();
            let (body, answer) = timeout(WAIT, requests.recv()).await.unwrap().unwrap();
            assert!(!body.to_string().contains("不可显示的自动解说"));
            answer.send("本次已确认。".into()).unwrap();
            assert!(matches!(event(&vision).await, Event::Uploaded(_)));
            assert!(matches!(event(&vision).await, Event::Final(text) if text == "本次已确认。"));
        }
        assert_eq!(context.automatic_requests(), 1);
    }

    #[tokio::test]
    async fn dialogue_skips_frame_upload_and_leaves_only_visual_history_for_the_next_event() {
        let (settings, mut requests) = gateway().await;
        let normal = TurnContext {
            model: settings.model.clone(),
            ..Default::default()
        };
        let context = SharedContext::new(normal.clone());
        context.manage_automatic();
        let vision = Vision::start_with_agent(
            &settings,
            false,
            || Some(frame(Instant::now(), 42)),
            context.clone(),
        )
        .unwrap();
        assert!(matches!(event(&vision).await, Event::Ready));
        vision.ask("看看这条路".into()).unwrap();
        let (_, reply) = timeout(WAIT, requests.recv()).await.unwrap().unwrap();
        assert!(matches!(event(&vision).await, Event::Uploaded(1)));
        reply.send("旧画面提示".into()).unwrap();
        assert!(matches!(event(&vision).await, Event::Final(_)));
        let dialogue = Dialogue {
            ask: false,
            close: false,
        };
        let choice = Decision::default();
        context.replace(TurnContext {
            dialogue: Some(dialogue),
            decision: Some(choice.clone()),
            memory: json!({"对话":{"自主":true,"主题":"低音","轮次":2}}).to_string(),
            observed: json!({"marker":"无关的识别结果"}),
            voice: true,
            ..normal.clone()
        });
        vision.ask("我喜欢这一段".into()).unwrap();
        let (body, reply) = timeout(WAIT, requests.recv()).await.unwrap().unwrap();
        assert_eq!(body["max_tokens"], dialogue.max_tokens());
        assert!(body.get("tools").is_none());
        let text = body["messages"][1]["content"].as_str().unwrap();
        assert!(text.contains("我喜欢这一段") && text.contains("低音"));
        for marker in [
            "旧画面提示",
            "无关的识别结果",
            "image_url",
            "上次解说",
            "各图相对时间",
        ] {
            assert!(!body.to_string().contains(marker));
        }
        reply.send("[=说]低音托住了旋律。你呢？".into()).unwrap();
        assert!(matches!(event(&vision).await, Event::Final(t) if t == "低音托住了旋律。"));
        let choice = choice.get().unwrap();
        assert_eq!(choice.action, Action::Share);
        assert_eq!(choice.interest, Interest::Neutral);
        assert_eq!(vision.0.state.lock().unwrap().last_text, "旧画面提示");

        let quiet = Decision::default();
        context.replace(TurnContext {
            dialogue: Some(dialogue),
            decision: Some(quiet.clone()),
            memory: json!({"对话":{"自主":true,"主题":"低音","轮次":3}}).to_string(),
            ..normal
        });
        vision.ask("嗯，先歇一下".into()).unwrap();
        let (body, reply) = timeout(WAIT, requests.recv()).await.unwrap().unwrap();
        assert!(body["messages"][1]["content"].is_string());
        assert!(!body.to_string().contains("旧画面提示"));
        reply.send("[-静]".into()).unwrap();
        assert!(matches!(event(&vision).await, Event::Final(t) if t.is_empty()));
        let choice = quiet.get().unwrap();
        assert_eq!(choice.action, Action::Quiet);
        assert_eq!(choice.interest, Interest::Low);
        assert!(vision.poll().is_none());
        assert_eq!(vision.0.state.lock().unwrap().last_text, "旧画面提示");
        // Even a stale snapshot must not turn a milestone into personal chat.
        vision.ask("【溪灯事件】升级了".into()).unwrap();
        let (body, reply) = timeout(WAIT, requests.recv()).await.unwrap().unwrap();
        assert!(matches!(event(&vision).await, Event::Uploaded(2)));
        assert!(body.to_string().contains("旧画面提示") && !body.to_string().contains("低音"));
        assert!(body["messages"][1]["content"].is_array());
        reply.send("恭喜升级！".into()).unwrap();
        assert!(matches!(event(&vision).await, Event::Final(t) if t == "恭喜升级！"));
        assert_eq!(context.automatic_requests(), 0);
    }

    #[tokio::test]
    async fn interrupted_dialogue_cannot_leak_a_late_reply_or_survive_loss_of_visibility() {
        let (settings, mut requests) = gateway().await;
        let dialogue = Dialogue {
            ask: false,
            close: false,
        };
        let cancelled = Decision::default();
        let context = SharedContext::new(TurnContext {
            model: settings.model.clone(),
            dialogue: Some(dialogue),
            decision: Some(cancelled.clone()),
            memory: json!({"对话":{"自主":true,"主题":"音乐","轮次":2}}).to_string(),
            ..Default::default()
        });
        context.manage_automatic();
        let visible = Arc::new(Mutex::new(true));
        let source = visible.clone();
        let vision = Vision::start_with_agent(
            &settings,
            false,
            move || (*source.lock().unwrap()).then(|| frame(Instant::now(), 12)),
            context.clone(),
        )
        .unwrap();
        assert!(matches!(event(&vision).await, Event::Ready));
        vision.ask("今天先这样吧".into()).unwrap();
        let (body, late) = timeout(WAIT, requests.recv()).await.unwrap().unwrap();
        assert_eq!(body["max_tokens"], dialogue.max_tokens());
        vision.interrupt();
        let hidden = Decision::default();
        context.replace(TurnContext {
            decision: Some(hidden.clone()),
            ..context.snapshot()
        });
        vision.ask("先不聊了".into()).unwrap();
        let (body, answer) = timeout(WAIT, requests.recv()).await.unwrap().unwrap();
        assert!(!body.to_string().contains("今天先这样吧"));
        late.send("[-静]".into()).unwrap();
        *visible.lock().unwrap() = false;
        answer.send("[=说]现在不应展示".into()).unwrap();
        assert!(matches!(event(&vision).await, Event::Failed(_)));
        assert!(vision.poll().is_none());
        assert!(cancelled.get().is_none() && hidden.get().is_none());
        assert_eq!(vision.0.state.lock().unwrap().uploaded, 0);
    }

    #[tokio::test]
    async fn timed_agent_refreshes_its_scope_and_never_offers_tools() {
        use crate::pi::TurnContext;
        let (settings, mut requests) = gateway().await;
        let context = SharedContext::new(TurnContext {
            model: settings.model.clone(),
            memory: "今天只想钓鱼".into(),
            observed: json!({"目标":"任务甲"}),
            ..TurnContext::default()
        });
        let vision = Vision::start_with_agent(
            &settings,
            false,
            || Some(frame(Instant::now(), 15)),
            context.clone(),
        )
        .unwrap();
        let (first, answer) = timeout(WAIT, requests.recv()).await.unwrap().unwrap();
        assert!(first.get("tools").is_none());
        assert!(
            first["messages"][0]["content"]
                .as_str()
                .unwrap()
                .contains("只答玩家所问")
        );
        let prompt = first["messages"][1]["content"][0]["text"].as_str().unwrap();
        assert!(prompt.contains("今天只想钓鱼") && prompt.contains("任务甲"));
        answer.send("河边到了。".into()).unwrap();
        assert!(matches!(event(&vision).await, Event::Ready));
        assert!(matches!(event(&vision).await, Event::Uploaded(1)));
        assert!(matches!(event(&vision).await, Event::Final(text) if text == "河边到了。"));

        context.replace(TurnContext {
            model: settings.model.clone(),
            memory: "新计划是采矿".into(),
            reply_locale: Some("fr-FR"),
            ..TurnContext::default()
        });
        vision.ask("还记得我要做什么吗？".into()).unwrap();
        let (next, answer) = timeout(WAIT, requests.recv()).await.unwrap().unwrap();
        let prompt = next["messages"][1]["content"][0]["text"].as_str().unwrap();
        assert!(prompt.contains("新计划是采矿") && !prompt.contains("任务甲"));
        let policy = next["messages"][0]["content"].as_str().unwrap();
        assert!(policy.contains("法语") && policy.contains("「略」"));
        assert!(!policy.contains("自然的中文"));
        assert!(next.get("tools").is_none());
        answer.send("你说要采矿。".into()).unwrap();
        assert!(matches!(event(&vision).await, Event::Uploaded(2)));
        assert!(matches!(event(&vision).await, Event::Final(text) if text == "你说要采矿。"));
    }

    #[tokio::test]
    async fn questions_preempt_slow_observations_and_compare_only_two_frames() {
        let (settings, mut requests) = gateway().await;
        let now = Instant::now();
        let feed = Arc::new(Mutex::new(Some(frame(now - Duration::from_millis(250), 0))));
        let video = feed.clone();
        let vision =
            Vision::start(&settings, false, move || video.lock().unwrap().clone()).unwrap();
        assert!(matches!(event(&vision).await, Event::Ready));
        let (body, old) = timeout(WAIT, requests.recv()).await.unwrap().unwrap();
        assert_eq!(body["messages"][1]["content"].as_array().unwrap().len(), 2);
        assert!(matches!(event(&vision).await, Event::Uploaded(1)));
        *feed.lock().unwrap() = Some(frame(now, 255));
        vision.ask("下一步？".into()).unwrap();
        let (body, answer) = timeout(WAIT, requests.recv()).await.unwrap().unwrap();
        let parts = body["messages"][1]["content"].as_array().unwrap();
        assert_eq!(parts.len(), 3);
        assert_ne!(parts[1], parts[2]);
        let prompt = parts[0]["text"].as_str().unwrap();
        assert!(prompt.contains("下一步？") && prompt.contains("[0, 250]"));
        assert!(matches!(event(&vision).await, Event::Uploaded(3)));
        old.send("过期内容".into()).unwrap();
        answer.send("新问题的回答".into()).unwrap();
        assert!(matches!(event(&vision).await, Event::Final(text) if text == "新问题的回答"));
        // Force an automatic comparison without waiting for the normal cooldown.
        assert!(
            vision
                .0
                .observe(1, "", &AutomaticPermit::default(), None, None)
                .unwrap()
                .is_none()
        );
        assert!(requests.try_recv().is_err());
        vision.ask("再说一次".into()).unwrap();
        let (body, answer) = timeout(WAIT, requests.recv()).await.unwrap().unwrap();
        let parts = body["messages"][1]["content"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert!(parts[0]["text"].as_str().unwrap().contains("新问题的回答"));
        assert!(matches!(event(&vision).await, Event::Uploaded(4)));
        answer.send("「略」".into()).unwrap();
        assert!(matches!(event(&vision).await, Event::Quiet));
        *feed.lock().unwrap() = None;
        assert!(matches!(event(&vision).await, Event::Failed(_)));
        assert!(vision.ask("窗口已隐藏".into()).is_err());
        assert!(requests.try_recv().is_err());
    }

    #[tokio::test]
    async fn jitter_skips_automatic_turns_but_never_suppresses_explicit_questions() {
        let (settings, mut requests) = gateway().await;
        let feed = Arc::new(Mutex::new(frame(Instant::now(), 20)));
        let video = feed.clone();
        let vision = Vision::start(&settings, false, move || {
            Some(video.lock().unwrap().clone())
        })
        .unwrap();
        assert!(matches!(event(&vision).await, Event::Ready));
        let (_, answer) = timeout(WAIT, requests.recv()).await.unwrap().unwrap();
        answer.send("第一次".into()).unwrap();
        assert!(matches!(event(&vision).await, Event::Uploaded(1)));
        assert!(matches!(event(&vision).await, Event::Final(_)));
        assert_eq!(vision.reported_usage(), (1, 35));
        *feed.lock().unwrap() = frame(Instant::now(), 30);
        assert!(
            vision
                .0
                .observe(0, "", &AutomaticPermit::default(), None, None)
                .unwrap()
                .is_none()
        );
        assert!(requests.try_recv().is_err());
        vision.ask("左上角的读数呢？".into()).unwrap();
        let (body, answer) = timeout(WAIT, requests.recv()).await.unwrap().unwrap();
        assert_eq!(body["messages"][1]["content"].as_array().unwrap().len(), 2);
        assert!(matches!(event(&vision).await, Event::Uploaded(2)));
        answer.send("已看清".into()).unwrap();
        assert!(matches!(event(&vision).await, Event::Final(_)));
        let last = vision.0.state.lock().unwrap().last_frame.clone().unwrap();
        vision.ask("再读一次".into()).unwrap();
        let (_, answer) = timeout(WAIT, requests.recv()).await.unwrap().unwrap();
        assert!(Arc::ptr_eq(
            &last,
            vision.0.state.lock().unwrap().last_frame.as_ref().unwrap()
        ));
        assert!(matches!(event(&vision).await, Event::Uploaded(3)));
        answer.send("确认".into()).unwrap();
        assert!(matches!(event(&vision).await, Event::Final(_)));
        *feed.lock().unwrap() = frame(Instant::now(), 245);
        vision.ask("【溪灯事件】已升级".into()).unwrap();
        let (body, answer) = timeout(WAIT, requests.recv()).await.unwrap().unwrap();
        assert_eq!(body["messages"][1]["content"].as_array().unwrap().len(), 2);
        assert!(matches!(event(&vision).await, Event::Uploaded(4)));
        answer.send("恭喜".into()).unwrap();
        assert!(matches!(event(&vision).await, Event::Final(_)));
        assert_eq!(vision.reported_usage(), (4, 140));
    }

    #[tokio::test]
    async fn quiet_turns_back_off_and_only_use_recent_relevant_comparisons() {
        let (settings, mut requests) = gateway().await;
        let feed = Arc::new(Mutex::new(frame(Instant::now(), 0)));
        let video = feed.clone();
        let vision = Vision::start(&settings, false, move || {
            Some(video.lock().unwrap().clone())
        })
        .unwrap();
        let next = |image| {
            *feed.lock().unwrap() = image;
            vision.0.state.lock().unwrap().next_auto = Instant::now();
            vision.0.wake.notify_all();
        };
        assert!(matches!(event(&vision).await, Event::Ready));
        let (_, answer) = timeout(WAIT, requests.recv()).await.unwrap().unwrap();
        assert!(matches!(event(&vision).await, Event::Uploaded(1)));
        answer.send("略".into()).unwrap();
        assert!(matches!(event(&vision).await, Event::Quiet));
        assert!(
            vision.0.state.lock().unwrap().next_auto > Instant::now() + Duration::from_secs(19)
        );

        // Half the window changed. A prior view still helps interpretation.
        let mut panel = frame(Instant::now(), 230);
        for (_, y, pixel) in Arc::get_mut(&mut panel)
            .unwrap()
            .preview
            .enumerate_pixels_mut()
        {
            if y < 8 {
                pixel[0] = 0;
            }
        }
        next(panel);
        let (body, answer) = timeout(WAIT, requests.recv()).await.unwrap().unwrap();
        assert_eq!(body["messages"][1]["content"].as_array().unwrap().len(), 3);
        assert!(matches!(event(&vision).await, Event::Uploaded(3)));
        answer.send("略".into()).unwrap();
        assert!(matches!(event(&vision).await, Event::Quiet));
        assert!(
            vision.0.state.lock().unwrap().next_auto > Instant::now() + Duration::from_secs(39)
        );

        // A different scene should not resend the unrelated old panel.
        next(frame(Instant::now(), 120));
        let (body, answer) = timeout(WAIT, requests.recv()).await.unwrap().unwrap();
        assert_eq!(body["messages"][1]["content"].as_array().unwrap().len(), 2);
        assert!(matches!(event(&vision).await, Event::Uploaded(4)));
        answer.send("已换地图".into()).unwrap();
        assert!(matches!(event(&vision).await, Event::Final(_)));
        assert_eq!(vision.0.state.lock().unwrap().quiet, 0);

        *feed.lock().unwrap() = frame(Instant::now(), 255);
        vision.ask("我现在几级？".into()).unwrap();
        let (body, answer) = timeout(WAIT, requests.recv()).await.unwrap().unwrap();
        assert_eq!(body["messages"][1]["content"].as_array().unwrap().len(), 2);
        answer.send("等级不清楚".into()).unwrap();
        assert!(matches!(event(&vision).await, Event::Uploaded(5)));
        assert!(matches!(event(&vision).await, Event::Final(_)));
    }

    #[tokio::test]
    async fn no_post_when_the_source_disappears_during_encoding() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let (settings, mut requests) = gateway().await;
        let first = AtomicBool::new(true);
        let vision = Vision::start(&settings, false, move || {
            first
                .swap(false, Ordering::Relaxed)
                .then(|| frame(Instant::now(), 64))
        })
        .unwrap();
        let first_event = event(&vision).await;
        let failure = if matches!(first_event, Event::Ready) {
            event(&vision).await
        } else {
            first_event
        };
        assert!(matches!(failure, Event::Failed(_)));
        assert!(vision.ask("测试".into()).is_err());
        assert!(requests.try_recv().is_err());
    }

    #[tokio::test]
    async fn busy_workers_keep_only_the_last_question_and_drop_cancels_the_queue() {
        let (settings, mut requests) = gateway().await;
        let vision = Vision::start(&settings, false, || Some(frame(Instant::now(), 10))).unwrap();
        let (_, first) = timeout(WAIT, requests.recv()).await.unwrap().unwrap();
        vision.ask("第一问".into()).unwrap();
        let (_, second) = timeout(WAIT, requests.recv()).await.unwrap().unwrap();
        for number in 0..32 {
            vision.ask(format!("未发送的问题 {number}")).unwrap();
        }
        vision.interrupt();
        vision.ask("最后一问".into()).unwrap();
        first.send("已作废".into()).unwrap();
        let (body, third) = timeout(WAIT, requests.recv()).await.unwrap().unwrap();
        let prompt = body["messages"][1]["content"][0]["text"].as_str().unwrap();
        assert!(prompt.contains("最后一问") && !prompt.contains("已作废"));
        vision.ask("将在停止时取消".into()).unwrap();
        let session = Arc::downgrade(&vision.0);
        drop(vision);
        second.send("不应播报".into()).unwrap();
        third.send("不应播报".into()).unwrap();
        timeout(WAIT, async {
            while session.upgrade().is_some() {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert!(requests.try_recv().is_err());
    }
}
