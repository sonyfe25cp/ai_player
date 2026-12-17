//! Low-frequency, explicitly enabled frame comparisons for HTTP vision models.
//! Each session has two request slots so a question can bypass a slow automatic
//! observation. A subsequent interruption replaces the one pending question.
use crate::{
    assistant::{self, Settings},
    realtime::{Event, VideoFrame},
};
use anyhow::{Context, Result, ensure};
use image::codecs::jpeg::JpegEncoder;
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

struct Frame {
    time: Instant,
    jpeg: Vec<u8>,
}

struct State {
    stopped: bool,
    generation: u64,
    active: bool,
    pending: Option<String>,
    next_auto: Instant,
    last_frame: Option<Arc<Frame>>,
    last_text: String,
    uploaded: u64,
    events: VecDeque<Event>,
}

impl State {
    fn emit(&mut self, event: Event) {
        if self.events.len() >= 16 {
            self.events.pop_front();
        }
        self.events.push_back(event);
    }

    fn steer(&mut self, prompt: Option<String>) {
        self.generation += 1;
        self.active = false;
        self.pending = prompt;
        self.next_auto = Instant::now() + PERIOD;
        self.events
            .retain(|e| matches!(e, Event::Ready | Event::Uploaded(_)));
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
    allow_remote_http: bool,
    source: Mutex<Source>,
    state: Mutex<State>,
    wake: Condvar,
}

pub struct Vision(Arc<Session>);

impl Vision {
    pub fn start(
        settings: &Settings,
        allow_remote_http: bool,
        source: impl Fn() -> Option<Arc<VideoFrame>> + Send + 'static,
    ) -> Result<Self> {
        assistant::endpoint_for(&settings.endpoint, allow_remote_http)?;
        ensure!(!settings.model.trim().is_empty(), "请填写视觉模型名");
        let handle = Self(Arc::new(Session {
            settings: settings.clone(),
            allow_remote_http,
            source: Mutex::new(Box::new(source)),
            state: Mutex::new(State {
                stopped: false,
                generation: 0,
                active: false,
                pending: None,
                next_auto: Instant::now(),
                last_frame: None,
                last_text: String::new(),
                uploaded: 0,
                events: VecDeque::from([Event::Ready]),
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
        self.0.state.lock().unwrap().events.pop_front()
    }

    pub fn ask(&self, question: String) -> Result<()> {
        ensure!(!question.trim().is_empty(), "请输入问题");
        let mut state = self.0.state.lock().unwrap();
        ensure!(!state.stopped, "图文解说已停止");
        state.steer(Some(question.trim().chars().take(500).collect()));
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

    fn next(&self) -> Option<(u64, String)> {
        let mut state = self.state.lock().unwrap();
        loop {
            if state.stopped {
                return None;
            }
            if !state.active && (state.pending.is_some() || Instant::now() >= state.next_auto) {
                state.active = true;
                return Some((state.generation, state.pending.take().unwrap_or_default()));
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
        while let Some((generation, prompt)) = self.next() {
            let result = self.observe(generation, &prompt);
            let mut state = self.state.lock().unwrap();
            if state.stopped || state.generation != generation {
                continue;
            }
            state.active = false;
            match result {
                Err(error) => {
                    state.stop();
                    state.emit(Event::Failed(error.to_string()));
                }
                Ok(None) => {}
                Ok(Some(text)) => {
                    let silent = matches!(
                        text.trim_matches([' ', '\n', '「', '」', '。', '“', '”']),
                        "" | "略"
                    );
                    if silent || (prompt.is_empty() && state.last_text == text) {
                        state.emit(Event::Quiet);
                    } else {
                        state.last_text = text.clone();
                        state.emit(Event::Final(text));
                    }
                }
            }
            self.wake.notify_all();
        }
    }

    fn observe(&self, generation: u64, prompt: &str) -> Result<Option<String>> {
        let frame = self.frame()?;
        let mut jpeg = Vec::new();
        JpegEncoder::new_with_quality(&mut jpeg, 78)
            .encode_image(&frame.preview)
            .context("图文解说帧编码失败")?;
        let current = Arc::new(Frame {
            time: frame.time,
            jpeg,
        });
        drop(frame);
        // No locks are held during JPEG compression or network I/O. Recheck
        // consent, visibility and freshness immediately before dispatch.
        self.frame()?;
        ensure!(current.time.elapsed() <= MAX_FRAME_AGE, NO_VIDEO);
        let (prior, previous) = {
            let mut state = self.state.lock().unwrap();
            if state.stopped || state.generation != generation {
                return Ok(None);
            }
            state.next_auto = Instant::now() + PERIOD;
            let same = state
                .last_frame
                .as_ref()
                .is_some_and(|f| f.jpeg == current.jpeg);
            if prompt.is_empty() && same {
                return Ok(None);
            }
            let prior = state.last_frame.replace(current.clone()).filter(|old| {
                !same
                    && old.time < current.time
                    && current.time.duration_since(old.time) <= PERIOD * 2
            });
            state.uploaded += 1 + u64::from(prior.is_some());
            let count = state.uploaded;
            state.emit(Event::Uploaded(count));
            (prior, state.last_text.clone())
        };
        let mut frames = Vec::with_capacity(2);
        let mut offset = 0;
        if let Some(old) = &prior {
            frames.push((old.jpeg.as_slice(), 0));
            offset = current.time.duration_since(old.time).as_millis() as u64;
        }
        frames.push((current.jpeg.as_slice(), offset));
        let text = assistant::ask_frames(
            &self.settings,
            prompt,
            &frames,
            &previous,
            self.allow_remote_http,
        )?;
        self.frame()?;
        if current.time.elapsed() >= MAX_REPLY_AGE {
            return Ok(Some(String::new()));
        }
        Ok(Some(text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
                    Json(json!({"choices":[{"message":{"content":text}}]}))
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
        assert!(vision.0.observe(1, "").unwrap().is_none());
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
