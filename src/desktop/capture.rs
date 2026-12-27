mod activity;
#[path = "quest_dialog.rs"]
mod quest_dialog;
use activity::{Activity, Change};
pub use quest_dialog::{DialogAction, QuestDialog};

use anyhow::{Context as _, Result, ensure};
use azeroth_companion::{
    adapter::{LoopbackCooldown, LoopbackReply, ReadOnlyAdapter, RecognitionRoute},
    assistant,
    companion_state::PlayerReading,
    game::Observation as GameObservation,
    model::{GAME, Observation, Recognition, recognize},
    realtime::VideoFrame,
    session_state::{CaptureId, CaptureStats, EvidenceAge, FrameLedger, FrameStamp},
};
use image::{GenericImageView, RgbaImage, imageops};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, MutexGuard, mpsc},
    thread,
    time::{Duration, Instant},
};
use windows::{
    Globalization::Language,
    Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap},
    Media::Ocr::{OcrEngine, OcrResult},
    Storage::Streams::DataWriter,
    Win32::{
        Foundation::HWND,
        System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
        UI::WindowsAndMessaging::{IsIconic, IsWindowVisible},
    },
    core::HSTRING,
};
use windows_capture::{
    capture::{CaptureControl, Context, GraphicsCaptureApiHandler},
    frame::Frame,
    graphics_capture_api::{GraphicsCaptureApi, InternalCaptureControl},
    settings::{
        ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
        MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
    },
    window::Window,
};

type CaptureError = Box<dyn std::error::Error + Send + Sync>;
const VIDEO_INTERVAL: Duration = Duration::from_millis(166);
const STEERING_INTERVAL: Duration = Duration::from_millis(75);
const OCR_INTERVAL: Duration = Duration::from_millis(600);
const PLAYER_INTERVAL: Duration = Duration::from_secs(2);
const PARTY_TOOLTIP: [f32; 4] = [0.85, 0.79, 0.15, 0.14];

#[derive(Clone, PartialEq)]
pub struct Choice {
    pub id: usize,
    pub title: String,
}

pub fn windows() -> Result<Vec<Choice>> {
    let mut choices: Vec<_> = Window::enumerate()?
        .into_iter()
        .filter_map(|window| {
            let title = window.title().ok()?;
            (!title.trim().is_empty() && !title.starts_with("溪灯")).then_some(Choice {
                id: window.as_raw_hwnd() as usize,
                title,
            })
        })
        .collect();
    choices.sort_by_key(|choice| {
        (
            !choice.title.to_lowercase().contains("warcraft") && !choice.title.contains("魔兽"),
            choice.title.clone(),
        )
    });
    Ok(choices)
}

#[derive(Clone)]
pub struct Options {
    pub game: String,
    pub language: &'static str,
    pub server: bool,
    pub target: [f32; 4],
    pub minimap: [f32; 4],
    pub tracker: [f32; 4],
    pub journal: [f32; 4],
    pub player: [f32; 4],
    pub action_bar: [f32; 4],
}

impl Default for Options {
    fn default() -> Self {
        Self {
            game: GAME.to_owned(),
            language: "zh-Hans",
            server: false,
            target: [0.12, 0.0, 0.28, 0.14],
            minimap: [0.77, 0.0, 0.23, 0.17],
            tracker: [0.74, 0.16, 0.26, 0.46],
            journal: [0.372, 0.14, 0.165, 0.475],
            player: [0.0, 0.025, 0.12, 0.112],
            action_bar: [0.18, 0.88, 0.64, 0.12],
        }
    }
}

impl Options {
    pub fn game_layout() -> Self {
        // Coordinates include the window borders and title bar returned by
        // Frame::buffer(). Leave a little space around each line for OCR.
        let region =
            |x: f32, y: f32, w: f32, h: f32| [x / 1922.0, y / 1112.0, w / 1922.0, h / 1112.0];
        Self {
            target: region(1268.0, 776.0, 152.0, 48.0),
            player: region(444.0, 764.0, 220.0, 100.0),
            action_bar: region(344.0, 984.0, 1232.0, 128.0),
            minimap: region(1723.0, 35.0, 101.0, 16.0),
            tracker: region(1580.0, 302.0, 238.0, 558.0),
            ..Self::default()
        }
    }
}

pub struct Snapshot {
    pub capture_id: CaptureId,
    pub seq: u64,
    pub time: Instant,
    // This is a sample from this exact frame. No cached reads are re-counted
    // as independent observations or included in the recognition protocol.
    pub player: Option<PlayerReading>,
    pub observation: Observation,
    pub result: Recognition,
    pub server: bool,
    pub frame_size: (u32, u32),
    pub dialog: Option<DialogSample>,
}

// Only panel verification needs to retain pixels after OCR. Bind the panel
// to its exact preview so an unrelated later frame can never authorize a click.
pub struct DialogSample {
    pub panel: QuestDialog,
    pub video: Arc<VideoFrame>,
}

// The original and scaled preview always refer to the same WGC sample. Cloning
// this pair shares the pixel buffers with OCR and the single latest-frame slot.
#[derive(Clone)]
pub struct QuestionFrame {
    pub capture_id: CaptureId,
    pub video: Arc<VideoFrame>,
    pub original: Arc<RgbaImage>,
}

impl QuestionFrame {
    #[cfg(test)]
    fn new(seq: u64, time: Instant, frame: RgbaImage) -> Self {
        Self::from_capture(FrameLedger::default().capture_id(), seq, time, frame)
    }

    fn from_capture(capture_id: CaptureId, seq: u64, time: Instant, frame: RgbaImage) -> Self {
        Self {
            capture_id,
            video: Arc::new(VideoFrame {
                seq,
                time,
                preview: preview(&frame),
            }),
            original: Arc::new(frame),
        }
    }

    pub fn stamp(&self) -> FrameStamp {
        FrameStamp {
            capture_id: self.capture_id,
            seq: self.video.seq,
            observed_at: self.video.time,
            size: self.original.dimensions(),
        }
    }

    fn sampled(
        capture_id: CaptureId,
        seq: u64,
        time: Instant,
        pixels: RgbaImage,
        previous: Option<&Self>,
    ) -> Self {
        if let Some(old) = previous
            && old.capture_id == capture_id
            && old.original.dimensions() == pixels.dimensions()
            && old.original.as_raw() == pixels.as_raw()
        {
            // Equality is checked on every native byte of this *new* readback.
            // Keep the immutable original and avoid recomputing the thumbnail.
            return Self {
                capture_id,
                original: old.original.clone(),
                video: Arc::new(VideoFrame {
                    seq,
                    time,
                    preview: old.video.preview.clone(),
                }),
            };
        }
        Self::from_capture(capture_id, seq, time, pixels)
    }
}

pub struct Session {
    control: Option<CaptureControl<Sampler, CaptureError>>,
    feed: Arc<Feed>,
    pub latest: Arc<Mutex<Option<Result<Snapshot, String>>>>,
}

// Only the wake-up signal is queued. Replacing the pending value keeps a slow
// consumer near live time without blocking the WGC callback or queuing pixels.
struct Latest<T> {
    pending: Arc<Mutex<Option<T>>>,
    signal: mpsc::SyncSender<()>,
}

fn mailbox<T>() -> (Latest<T>, impl Iterator<Item = T>) {
    let (signal, rx) = mpsc::sync_channel(1);
    let pending = Arc::new(Mutex::new(None));
    let slot = pending.clone();
    (
        Latest { pending, signal },
        rx.into_iter()
            .filter_map(move |_| slot.lock().unwrap().take()),
    )
}

impl<T> Latest<T> {
    fn publish(&self, item: T) -> bool {
        let mut slot = self.pending.lock().unwrap();
        *slot = Some(item);
        if let Err(mpsc::TrySendError::Disconnected(())) = self.signal.try_send(()) {
            *slot = None;
            return false;
        }
        true
    }
}

struct Feed {
    capture_id: CaptureId,
    hwnd: usize,
    state: Mutex<FeedState>,
}

struct FeedState {
    stopped: bool,
    frames: FrameLedger,
    visible_since: Instant,
    dialog_since: Option<Instant>,
    game: Option<GameOcr>,
    frame: Option<QuestionFrame>,
    activity: Activity,
}

impl FeedState {
    fn interactive(&self) -> bool {
        self.game.is_some() || self.dialog_since.is_some()
    }
}

// Separate from the general recognition result. No gameplay notices are
// appended to chat, the recognition protocol or the observation history.
struct GameOcr {
    since: Instant,
    steering: bool,
    samples: VecDeque<(Instant, (u32, u32), GameObservation)>,
}

impl Feed {
    fn live(&self) -> Option<MutexGuard<'_, FeedState>> {
        let mut state = self.state.lock().unwrap();
        if state.stopped {
            return None;
        }
        let hwnd = HWND(self.hwnd as _);
        if unsafe { IsIconic(hwnd).as_bool() || !IsWindowVisible(hwnd).as_bool() } {
            // Invalidate both the displayed frame and in-flight work so a
            // restore cannot re-publish images from before minimization.
            state.frame = None;
            state.frames.invalidate();
            state.activity = Activity::default();
            if let Some(game) = &mut state.game {
                game.samples.clear();
            }
            state.visible_since = Instant::now();
            return None;
        }
        Some(state)
    }

    fn accepts(&self, time: Instant) -> bool {
        self.live().is_some_and(|state| time >= state.visible_since)
    }

    fn completed_recognition(&self, snapshot: &Snapshot) -> bool {
        self.live().is_some_and(|mut state| {
            snapshot.time >= state.visible_since
                && state.frames.record_recognition(
                    FrameStamp {
                        capture_id: snapshot.capture_id,
                        seq: snapshot.seq,
                        observed_at: snapshot.time,
                        size: snapshot.frame_size,
                    },
                    Instant::now(),
                    Duration::from_secs(6),
                )
        })
    }

    fn wants_dialog(&self, time: Instant) -> bool {
        self.live().is_some_and(|state| {
            time >= state.visible_since && state.dialog_since.is_some_and(|start| time >= start)
        })
    }

    fn wants_game(&self, time: Instant) -> bool {
        self.live().is_some_and(|state| {
            time >= state.visible_since && state.game.as_ref().is_some_and(|g| time >= g.since)
        })
    }

    fn publish_game(&self, time: Instant, size: (u32, u32), observation: GameObservation) {
        // Revoking or replacing the order also invalidates OCR in progress.
        if let Some(mut state) = self.live()
            && time >= state.visible_since
            && state.frames.status(
                FrameStamp {
                    capture_id: self.capture_id,
                    seq: observation.seq,
                    observed_at: time,
                    size,
                },
                Instant::now(),
                Duration::from_secs(2),
            ) == EvidenceAge::Fresh
            && let Some(game) = &mut state.game
            && time >= game.since
            && game
                .samples
                .back()
                .is_none_or(|(_, _, last)| last.seq < observation.seq)
        {
            if game.samples.len() == 8 {
                game.samples.pop_front();
            }
            game.samples.push_back((time, size, observation));
        }
    }

    fn video(&self) -> Option<Arc<VideoFrame>> {
        self.live()?.frame.as_ref().map(|frame| frame.video.clone())
    }

    fn next_ocr_sample(&self, clocks: &mut OcrClocks) -> Option<QuestionFrame> {
        let state = self.live()?;
        let frame = state.frame.as_ref()?;
        let time = frame.video.time;
        let interval = if state.interactive() {
            OCR_INTERVAL
        } else {
            state.activity.ocr_interval(time, clocks)
        };
        if time < state.visible_since
            || clocks
                .last
                .is_some_and(|previous| time.saturating_duration_since(previous) < interval)
        {
            return None;
        }
        clocks.previous = clocks.last.replace(time);
        Some(frame.clone())
    }

    fn stop(&self) {
        let mut state = self.state.lock().unwrap();
        state.stopped = true;
        state.frames.invalidate();
        state.frame = None;
    }
}

impl Session {
    pub fn start(choice: &Choice, options: Options) -> Result<Self> {
        let window = Window::from_raw_hwnd(choice.id as _);
        ensure!(
            window.is_valid() && window.title()? == choice.title,
            "目标窗口已变化，请重新选择"
        );
        ensure!(
            !unsafe { IsIconic(HWND(choice.id as _)) }.as_bool(),
            "请先还原游戏窗口"
        );
        let frames = FrameLedger::default();
        let feed = Arc::new(Feed {
            capture_id: frames.capture_id(),
            hwnd: choice.id,
            state: Mutex::new(FeedState {
                stopped: false,
                frames,
                visible_since: Instant::now(),
                dialog_since: None,
                game: None,
                frame: None,
                activity: Activity::default(),
            }),
        });
        let (sender, frames) = mailbox();
        let control = Sampler::start_free_threaded(Settings::new(
            window,
            CursorCaptureSettings::WithoutCursor,
            DrawBorderSettings::Default,
            SecondaryWindowSettings::Default,
            // Limit work in the compositor too, where supported. Leave room
            // for low-latency steering and keep the callback limits below.
            if GraphicsCaptureApi::is_minimum_update_interval_supported().unwrap_or(false) {
                MinimumUpdateIntervalSettings::Custom(Duration::from_millis(40))
            } else {
                MinimumUpdateIntervalSettings::Default
            },
            DirtyRegionSettings::Default,
            ColorFormat::Rgba8,
            Sampler {
                feed: feed.clone(),
                sender,
                last: None,
            },
        ))
        .map_err(|error| anyhow::anyhow!("窗口捕捉启动失败：{error}"))?;
        // A slow OCR pass must not pin a second queued native window. The
        // worker takes the latest matched pair only once it is ready.
        let (ocr, samples) = mpsc::sync_channel(1);
        let stream = feed.clone();
        let layout = options.clone();
        thread::spawn(move || {
            for (index, (time, frame)) in frames.enumerate() {
                let Some((old, interactive)) = stream
                    .live()
                    .filter(|s| time >= s.visible_since)
                    .map(|s| (s.frame.clone(), s.interactive()))
                else {
                    continue;
                };
                let frame = QuestionFrame::sampled(
                    stream.capture_id,
                    index as u64 + 1,
                    time,
                    frame,
                    old.as_ref(),
                );
                // Pixel comparisons must stay off the WGC callback and outside
                // the lock used by the UI, controller and network workers.
                let change = match old.as_ref() {
                    Some(previous) if !interactive => Change::between(previous, &frame, &layout),
                    _ => Change::Motion,
                };
                drop(old);
                let previous = {
                    let Some(mut state) = stream.live().filter(|s| time >= s.visible_since) else {
                        continue;
                    };
                    if !state.frames.record(frame.stamp()) {
                        continue;
                    }
                    state.activity.observe(time, change);
                    state.frame.replace(frame)
                };
                // A large old pixel buffer can be freed without holding the feed lock.
                drop(previous);
                // A pending wake-up or missing OCR support never blocks video.
                let _ = ocr.try_send(());
            }
        });
        let latest = Arc::new(Mutex::new(None));
        let output = Arc::clone(&latest);
        let stream = feed.clone();
        thread::spawn(move || {
            let report = |value| {
                *output.lock().unwrap() = Some(value);
            };
            let engine = (|| -> Result<_> {
                let apartment = Apartment::new()?;
                let engine = ocr_engine(options.language)
                    .context("无法加载 OCR，请安装对应的 Windows OCR 语言能力")?;
                Ok((engine, apartment))
            })();
            let (engine, _apartment) = match engine {
                Ok(engine) => engine,
                Err(error) => {
                    report(Err(format!("{error}")));
                    return;
                }
            };
            let mut clocks = OcrClocks::default();
            for () in samples {
                let Some(sample) = stream.next_ocr_sample(&mut clocks) else {
                    continue;
                };
                let time = sample.video.time;
                let result = analyze(sample, &engine, &options, &stream, &mut clocks)
                    .map_err(|error| format!("画面分析失败：{error}"));
                let valid = match &result {
                    Ok(snapshot) => stream.completed_recognition(snapshot),
                    Err(_) => stream.accepts(time),
                };
                if valid {
                    report(result);
                }
            }
        });
        Ok(Self {
            control: Some(control),
            feed,
            latest,
        })
    }

    pub fn ended(&self) -> bool {
        self.control
            .as_ref()
            .is_none_or(CaptureControl::is_finished)
    }

    pub fn window_id(&self) -> usize {
        self.feed.hwnd
    }

    pub fn set_dialog_ocr(&self, enabled: bool) {
        let mut state = self.feed.state.lock().unwrap();
        if enabled {
            state.dialog_since.get_or_insert_with(Instant::now);
        } else {
            state.dialog_since = None;
        }
    }

    pub(super) fn set_game_ocr(&self, enabled: bool) {
        let mut state = self.feed.state.lock().unwrap();
        if enabled {
            state.game.get_or_insert_with(|| GameOcr {
                since: Instant::now(),
                steering: false,
                samples: VecDeque::new(),
            });
        } else {
            state.game = None;
        }
    }

    // Request lower latency only during turns, local searches and pointer
    // paths. The game OCR and remote model retain their own independent limits.
    pub(super) fn set_steering(&self, active: bool) {
        if let Some(game) = self.feed.state.lock().unwrap().game.as_mut() {
            game.steering = active;
        }
    }

    /// Consume each sample just once, including notifications that appeared
    /// and disappeared while the controller waited for another model turn.
    pub(super) fn game_observations(&self) -> Vec<(Instant, GameObservation)> {
        let Some(mut state) = self.feed.live() else {
            return Vec::new();
        };
        let Some(current) = state.frame.as_ref() else {
            return Vec::new();
        };
        let latest = current.video.time;
        let dimensions = current.original.dimensions();
        let visible = state.visible_since;
        let FeedState { frames, game, .. } = &mut *state;
        let Some(game) = game else {
            return Vec::new();
        };
        game.samples
            .drain(..)
            .filter_map(|(time, size, reading)| {
                (time >= visible
                    && time <= latest
                    && size == dimensions
                    && frames.status(
                        FrameStamp {
                            capture_id: self.feed.capture_id,
                            seq: reading.seq,
                            observed_at: time,
                            size,
                        },
                        Instant::now(),
                        Duration::from_secs(2),
                    ) == EvidenceAge::Fresh)
                    .then_some((time, reading))
            })
            .collect()
    }

    /// A late recognition result from before hiding or resizing must not
    /// reach companion dialogue, even if it has the same dimensions again.
    pub fn valid_snapshot(&self, snapshot: &Snapshot) -> bool {
        self.feed.live().is_some_and(|state| {
            snapshot.time >= state.visible_since
                && state.frames.status(
                    FrameStamp {
                        capture_id: snapshot.capture_id,
                        seq: snapshot.seq,
                        observed_at: snapshot.time,
                        size: snapshot.frame_size,
                    },
                    Instant::now(),
                    Duration::from_secs(6),
                ) == EvidenceAge::Fresh
        })
    }

    /// Numeric session-only counters for the local diagnostics UI.
    pub fn capture_metrics(&self) -> (CaptureStats, Option<Duration>) {
        let state = self.feed.state.lock().unwrap();
        let age = state
            .frames
            .latest()
            .map(|stamp| stamp.observed_at.elapsed());
        (state.frames.stats(), age)
    }

    pub fn minimized(&self) -> bool {
        self.feed.live().is_none()
    }

    pub fn video(&self) -> Option<Arc<VideoFrame>> {
        self.feed.video()
    }

    pub fn question_frame(&self) -> Option<QuestionFrame> {
        self.feed.live()?.frame.clone()
    }

    /// Unlike a frozen picture, a survey starts between captures and checks
    /// multiple later frames. Its start is a visibility boundary, not a stamp.
    pub(super) fn visible_since(&self, started: Instant) -> bool {
        self.feed.accepts(started)
    }

    // Check again after encoding. A stopped/hidden capture, geometry change
    // or retired frame invalidates earlier work, even after A -> B -> A.
    pub fn question_guard(&self) -> impl Fn(FrameStamp) -> bool + Send + Sync + 'static + use<> {
        let feed = Arc::downgrade(&self.feed);
        move |stamp| {
            feed.upgrade().is_some_and(|feed| {
                feed.live().is_some_and(|state| {
                    stamp.observed_at >= state.visible_since && state.frames.contains(stamp)
                })
            })
        }
    }

    pub fn video_source(&self) -> impl Fn() -> Option<Arc<VideoFrame>> + Send + 'static + use<> {
        let feed = Arc::downgrade(&self.feed);
        move || feed.upgrade()?.video()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.feed.stop();
        if let Some(control) = self.control.take() {
            thread::spawn(move || {
                let _ = control.stop();
            });
        }
    }
}

struct Sampler {
    feed: Arc<Feed>,
    sender: Latest<(Instant, RgbaImage)>,
    last: Option<Instant>,
}

impl Sampler {
    fn readback_due(&self, now: Instant) -> bool {
        let Some(last) = self.last else {
            return true;
        };
        let elapsed = now.saturating_duration_since(last);
        if elapsed < STEERING_INTERVAL {
            return false;
        }
        let state = self.feed.state.lock().unwrap();
        let interval = if state.game.as_ref().is_some_and(|g| g.steering) {
            STEERING_INTERVAL
        } else if state.interactive() {
            VIDEO_INTERVAL
        } else {
            state.activity.video_interval(last)
        };
        drop(state);
        // Avoid a full GPU readback just to overwrite a queued frame. Keep
        // refreshing a stalled preview's slot at half rate to bound its age.
        elapsed >= interval
            && (elapsed >= interval * 2 || self.sender.pending.lock().unwrap().is_none())
    }
}

impl GraphicsCaptureApiHandler for Sampler {
    type Flags = Self;
    type Error = CaptureError;

    fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
        Ok(ctx.flags)
    }

    fn on_closed(&mut self) -> Result<(), Self::Error> {
        self.feed.stop();
        Ok(())
    }

    fn on_frame_arrived(
        &mut self,
        frame: &mut Frame,
        control: InternalCaptureControl,
    ) -> Result<(), Self::Error> {
        let now = Instant::now();
        if !self.readback_due(now) || !self.feed.accepts(now) {
            return Ok(());
        }
        let (width, height) = (frame.width(), frame.height());
        if width < 200 || height < 150 || width > 7680 || height > 4320 {
            return Ok(());
        }
        self.last = Some(now);
        let mut buffer = frame.buffer()?;
        let stride = buffer.row_pitch() as usize;
        let image = copy_rgba(width, height, stride, buffer.as_raw_buffer());
        if !self.sender.publish((now, image)) {
            control.stop();
        }
        Ok(())
    }
}

fn copy_rgba(width: u32, height: u32, stride: usize, pixels: &[u8]) -> RgbaImage {
    let row = width as usize * 4;
    let bytes = if stride == row {
        pixels.to_vec()
    } else {
        let mut data = Vec::with_capacity(row * height as usize);
        for line in pixels.chunks_exact(stride) {
            data.extend_from_slice(&line[..row]);
        }
        data
    };
    RgbaImage::from_raw(width, height, bytes).expect("WGC RGBA8 frame")
}

pub(super) fn preview_size((w, h): (u32, u32)) -> (u32, u32) {
    if w <= 1280 && h <= 800 {
        return (w, h);
    }
    let scale = (1280.0 / w as f64).min(800.0 / h as f64);
    (
        (w as f64 * scale).round() as u32,
        (h as f64 * scale).round() as u32,
    )
}

fn preview(frame: &RgbaImage) -> RgbaImage {
    let (w, h) = preview_size(frame.dimensions());
    if (w, h) == frame.dimensions() {
        return frame.clone();
    }
    super::thumbnail::downscale(frame, w, h)
}

/// WinRT TryCreateFromLanguage may return null when the language is
/// unavailable. Check support before attempting to construct/use an engine.
/// A missing language is a read failure, never evidence about the game.
pub(super) fn ocr_engine(tag: &str) -> Result<OcrEngine> {
    let language = Language::CreateLanguage(&HSTRING::from(tag))?;
    ensure!(
        OcrEngine::IsLanguageSupported(&language)?,
        "Windows OCR 不支持 {tag}，请安装对应语言能力"
    );
    OcrEngine::TryCreateFromLanguage(&language).context("无法创建 Windows OCR 引擎")
}

pub(super) struct Apartment;

impl Apartment {
    pub(super) fn new() -> Result<Self> {
        unsafe {
            RoInitialize(RO_INIT_MULTITHREADED)?;
        }
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() };
    }
}

#[derive(Default)]
struct OcrClocks {
    previous: Option<Instant>,
    last: Option<Instant>,
    empty_journal: Option<Instant>,
    player: Option<Instant>,
    recognition_retry: LoopbackCooldown,
}

impl OcrClocks {
    fn sample_player(&mut self, time: Instant, options: &Options, frame: &RgbaImage) -> bool {
        if options.game != GAME
            || frame.dimensions() != (1922, 1112)
            || self
                .player
                .is_some_and(|last| time.saturating_duration_since(last) < PLAYER_INTERVAL)
        {
            return false;
        }
        self.player = Some(time);
        super::question_images::locate(frame, options)
            == Some(super::question_images::Focus::Player)
    }
}

fn analyze(
    sample: QuestionFrame,
    engine: &OcrEngine,
    options: &Options,
    stream: &Feed,
    clocks: &mut OcrClocks,
) -> Result<Snapshot> {
    let QuestionFrame {
        video,
        original: frame,
        ..
    } = sample;
    let time = video.time;
    let seq = video.seq;
    let adapter = ReadOnlyAdapter::for_game(&options.game);
    let forever = options.game == GAME;
    let mut observation = Observation {
        game: options.game.clone(),
        minimap: read(engine, &frame, options.minimap, true)?,
        tracker: read(engine, &frame, options.tracker, false)?,
        target: read(engine, &frame, options.target, false)?,
    };
    let frame_size = frame.dimensions();
    let game = forever && stream.wants_game(time);
    let mut target_dead = false;
    if game && frame_size == (1922, 1112) && options.target == Options::game_layout().target {
        // The wider crop includes power text and portrait ornaments. Read the
        // visible title on its own before using it to gate a combat key.
        let title = imageops::crop_imm(frame.as_ref(), 1286, 788, 118, 16).to_image();
        use super::{
            game_observe::comparable_target,
            selection_ocr::{Filter, read},
        };
        let plain = read(engine, &title, Filter::Original)
            .as_deref()
            .and_then(comparable_target);
        let gold = read(engine, &title, Filter::Gold)
            .as_deref()
            .and_then(comparable_target);
        let wide = comparable_target(&observation.target);
        let mut approved = [&plain, &gold, &wide]
            .into_iter()
            .flatten()
            .filter(|name| azeroth_companion::game::HATECREST.contains(&name.as_str()));
        if let Some(found) = approved.next() {
            if approved.all(|other| other == found) {
                observation.target = found.clone();
            } else {
                observation.target.clear();
            }
        } else if let Some(title) = gold
            .as_deref()
            .filter(|title| plain.as_deref().is_none_or(|plain| plain == *title))
        {
            observation.target = title.to_owned();
        }
        if super::vitals::target_health(&frame).is_none_or(|hp| hp == 0) {
            let health_label = imageops::crop_imm(frame.as_ref(), 1304, 804, 81, 17).to_image();
            target_dead = read(engine, &health_label, Filter::Gold)
                .is_some_and(|text| matches!(text.as_str(), "死亡" | "尸体" | "Dead"));
        }
    }
    let dialog = if forever && (game || stream.wants_dialog(time)) {
        QuestDialog::read(engine, &frame).ok().flatten()
    } else {
        None
    };
    let player = if stream.accepts(time) && clocks.sample_player(time, options, &frame) {
        super::player_ocr::reading(engine, &frame)
    } else {
        None
    };
    // Read only the original tracker, before the journal and party tooltip
    // supplement it. A teammate's counter cannot prove our own progress.
    if game && stream.wants_game(time) {
        let notices = super::game_observe::notices(engine, &frame).unwrap_or_default();
        let player_text = if player.is_some() && stream.wants_game(time) {
            read(engine, &frame, options.player, false).unwrap_or_default()
        } else {
            String::new()
        };
        let mut reading = super::game_observe::observe(
            video.seq,
            &observation,
            player.as_ref().map(|p| p.level),
            &player_text,
            dialog.as_ref(),
            &notices,
        );
        if options.player == Options::game_layout().player
            && let Some([hp, mp]) = super::vitals::read(&frame)
        {
            reading.health_percent = Some(hp);
            reading.mana_percent = Some(mp);
        }
        if options.player == Options::game_layout().player && reading.health_percent.is_none() {
            reading.health_percent = super::vitals::native_player_health(&frame);
        }
        reading.player_in_combat = super::vitals::player_in_combat(&frame);
        if options.target == Options::game_layout().target && reading.target.is_some() {
            reading.target_health_percent = if target_dead {
                Some(0)
            } else {
                super::vitals::target_health(&frame)
            };
            reading.target_engaged = super::vitals::target_engaged(&frame);
            if reading.player_in_combat && !reading.target_engaged && frame_size == (1922, 1112) {
                use super::selection_ocr::{Filter, read};
                let player = imageops::crop_imm(frame.as_ref(), 519, 790, 119, 16).to_image();
                let targets = imageops::crop_imm(frame.as_ref(), 1430, 854, 70, 17).to_image();
                if let Some((player, target)) =
                    read(engine, &player, Filter::Gold).zip(read(engine, &targets, Filter::Gold))
                {
                    // The small target-of-target label clips long names.
                    let shared = player
                        .chars()
                        .zip(target.chars())
                        .take_while(|(a, b)| a == b)
                        .count();
                    reading.target_engaged = player == target && shared >= 2 || shared >= 4;
                }
            }
        }
        stream.publish_game(time, frame_size, reading);
    }
    // The journal is normally closed. Back off only on misses, never reuse
    // old quest text, and do not delay video or invalidate the main OCR path.
    if forever
        && clocks
            .empty_journal
            .is_none_or(|last| time.duration_since(last) >= OCR_INTERVAL * 2)
        && stream.accepts(time)
    {
        let journal = read(engine, &frame, options.journal, true)
            .map(|text| journal_quests(&text))
            .unwrap_or_default();
        clocks.empty_journal = journal.is_empty().then_some(time);
        if !journal.is_empty() {
            observation.tracker.push('\n');
            observation.tracker.push_str(&journal);
        }
    }
    // The party tooltip can include other players' names and progress. Only
    // forward a fixed, corroborated objective, never the text of the tooltip.
    if forever
        && options.target == Options::game_layout().target
        && stream.accepts(time)
        && let Ok(text) = read(engine, &frame, PARTY_TOOLTIP, true)
        && bounty_complete(&text)
    {
        observation
            .tracker
            .push_str("\n悬赏：黑石氏族\n15/15 黑石勇士");
    }
    observation.tracker = observation.tracker.chars().take(2000).collect();
    // Release the native window and any unneeded preview before recognition
    // can block on the optional local server.
    drop(frame);
    let dialog = dialog.map(|panel| DialogSample { panel, video });
    let remote = if options.server
        && observation.valid()
        && adapter.pack_info().is_some()
        && time.elapsed() < Duration::from_secs(5)
        && stream.accepts(time)
        && clocks.recognition_retry.ready(Instant::now())
    {
        match assistant::remote_recognize(&observation) {
            Ok(answer) => LoopbackReply::Returned(answer),
            Err(_) => LoopbackReply::Unavailable,
        }
    } else {
        LoopbackReply::Skipped
    };
    let resolution = adapter.resolve_ocr(&observation, remote);
    clocks
        .recognition_retry
        .note(Instant::now(), resolution.check);
    let server = resolution.route == RecognitionRoute::LoopbackConfirmed;
    let result = resolution.result;
    Ok(Snapshot {
        capture_id: stream.capture_id,
        seq,
        time,
        player,
        observation,
        result,
        server,
        frame_size,
        dialog: dialog.filter(|_| stream.wants_dialog(time)),
    })
}

// Only canonical quest names and associated, unambiguous counters can leave
// this crop. It overlaps the centre of the game when the map is closed.
pub(super) fn normalized_lines(text: &str) -> Vec<String> {
    text.lines()
        .map(|line| {
            line.chars()
                .filter(|c| !c.is_whitespace())
                .map(|c| match c {
                    '０'..='９' => char::from(b'0' + (c as u32 - '０' as u32) as u8),
                    '／' => '/',
                    _ => c.to_ascii_lowercase(),
                })
                .collect()
        })
        .collect()
}

fn bounty_complete(text: &str) -> bool {
    let rows = normalized_lines(text);
    let Some(header) = rows.iter().position(|line| {
        let line = line.replace([':', '：', '（', '）', '(', ')'], "");
        line.contains("悬赏黑石氏族完成")
    }) else {
        return false;
    };
    let mut matched = false;
    for row in &rows[header + 1..] {
        if row.contains('/') || row.contains("黑石勇士") {
            if ratio(row) != Some((15, 15)) || !row.contains("黑石勇士") {
                return false;
            }
            matched = true;
        }
    }
    matched
}

fn journal_quests(text: &str) -> String {
    let lines = normalized_lines(text);
    let header = lines
        .iter()
        .any(|line| (line.contains("任务") || line.contains("quest")) && ratio(line).is_some());
    let mut found = Vec::new();
    let mut has_objective = false;
    for (i, line) in lines.iter().enumerate() {
        let matches = recognize(&Observation {
            game: GAME.into(),
            minimap: String::new(),
            tracker: line.clone(),
            target: String::new(),
        })
        .matches;
        let [quest] = matches.as_slice() else {
            continue;
        };
        if found
            .iter()
            .any(|row: &String| row.starts_with(&quest.name))
        {
            continue;
        }
        let mut row = quest.name.clone();
        if let Some(objective) = lines[i..]
            .iter()
            .take(2)
            .find_map(|s| journal_objective(&quest.id, s))
        {
            row.push('\n');
            row.push_str(&objective);
            has_objective = true;
        }
        found.push(row);
    }
    if header || has_objective || found.len() >= 2 {
        found.join("\n")
    } else {
        String::new()
    }
}

pub(super) fn ratio(line: &str) -> Option<(u16, u16)> {
    let (before, after) = line.split_once('/')?;
    if after.contains('/') {
        return None;
    }
    let current = &before[before.trim_end_matches(|c: char| c.is_ascii_digit()).len()..];
    let total = &after[..after
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(after.len())];
    let current = current.parse::<u16>().ok()?;
    let total = total.parse::<u16>().ok()?;
    (current <= total && (1..=999).contains(&total)).then_some((current, total))
}

fn journal_objective(id: &str, line: &str) -> Option<String> {
    let (name, english, expected) = match id {
        "quest:128" => ("黑石勇士", "blackrockchampion", 15),
        "quest:126" => ("犹勒的爪子", "yowler'spaw", 1),
        "quest:115" => ("午夜宝珠", "midnightorb", 3),
        "quest:19" => ("萨瑞尔祖恩的头颅", "tharil'zun'shead", 1),
        "quest:7" => ("狗头人歹徒", "koboldvermin", 10),
        _ => return None,
    };
    let (current, total) = ratio(line)?;
    (total == expected && (line.contains(name) || line.contains(english)))
        .then(|| format!("{current}/{total} {name}"))
}

fn read(
    engine: &OcrEngine,
    frame: &RgbaImage,
    region: [f32; 4],
    small_text: bool,
) -> Result<String> {
    let crop = ocr_crop(frame, region, small_text, OcrEngine::MaxImageDimension()?);
    let lines = ocr_pixels(engine, crop)?.Lines()?;
    let mut text = String::new();
    for line in lines {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&line.Text()?.to_string_lossy());
        if text.len() >= 8192 {
            break;
        }
    }
    Ok(text.chars().take(2000).collect())
}

fn ocr_bounds(frame: &RgbaImage, region: [f32; 4]) -> (u32, u32, u32, u32) {
    let [left, top, width, height] = region;
    let bounds = |offset: f32, length: f32, total: u32| {
        let from = (offset * total as f32) as u32;
        let start = from.min(total - 1);
        (
            start,
            ((length * total as f32) as u32).clamp(1, total - start),
        )
    };
    let (left, width) = bounds(left, width, frame.width());
    let (top, height) = bounds(top, height, frame.height());
    (left, top, width, height)
}

fn ocr_crop(frame: &RgbaImage, region: [f32; 4], small_text: bool, max: u32) -> RgbaImage {
    let (left, top, width, height) = ocr_bounds(frame, region);
    // Resize directly from the source view. Large tracker/journal regions
    // otherwise require a temporary full-resolution copy for every read.
    let mut crop = imageops::crop_imm(frame, left, top, width, height);
    // The small gold location label is surrounded by the clock and a metallic
    // frame. Exclude those edges and give the OCR engine a clean page margin.
    let mut padded;
    if small_text && region[2] <= 0.1 && region[3] <= 0.04 {
        padded = RgbaImage::from_pixel(width + 16, height + 20, image::Rgba([255; 4]));
        for (x, y, pixel) in crop.pixels() {
            let shade = 255 - pixel[1];
            padded.put_pixel(x + 8, y + 10, image::Rgba([shade, shade, shade, 255]));
        }
        crop = imageops::crop_imm(&padded, 0, 0, padded.width(), padded.height());
    }
    let (width, height) = crop.dimensions();
    let scale = if region[2] <= 0.14 && region[3] <= 0.08 {
        (max.min(1280) as f32 / width.max(height) as f32).min(4.0)
    } else if small_text {
        (max.min(1280) as f32 / width.max(height) as f32).min(2.4)
    } else {
        (max as f32 / width.max(height) as f32).min(if width < 550 { 1.6 } else { 1.0 })
    };
    imageops::resize(
        &*crop,
        ((width as f32 * scale) as u32).max(1),
        ((height as f32 * scale) as u32).max(1),
        imageops::FilterType::Triangle,
    )
}

pub(super) fn ocr_pixels(engine: &OcrEngine, crop: RgbaImage) -> Result<OcrResult> {
    let (width, height) = crop.dimensions();
    let mut bgra = crop.into_raw();
    for pixel in bgra.chunks_exact_mut(4) {
        pixel.swap(0, 2);
        pixel[3] = 255;
    }
    let writer = DataWriter::new()?;
    writer.WriteBytes(&bgra)?;
    // DataWriter owns a copy. Free the Rust pixels before allocating the
    // software bitmap, so only two copies overlap instead of three.
    drop(bgra);
    let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
        &writer.DetachBuffer()?,
        BitmapPixelFormat::Bgra8,
        width as i32,
        height as i32,
    )?;
    Ok(engine.RecognizeAsync(&bitmap)?.join()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ocr_crops_preserve_native_regions_scaling_and_inverted_title_padding() {
        let source = RgbaImage::from_fn(100, 100, |x, y| image::Rgba([x as u8, y as u8, 11, 255]));
        let scaled = ocr_crop(&source, [0.25, 0.5, 0.5, 0.25], false, 4096);
        let region = imageops::crop_imm(&source, 25, 50, 50, 25).to_image();
        assert_eq!(
            scaled,
            imageops::resize(&region, 80, 40, imageops::FilterType::Triangle)
        );
        let padded = ocr_crop(&source, [0.25, 0.5, 0.1, 0.04], true, 26);
        assert_eq!(padded.dimensions(), (26, 24));
        assert_eq!(padded[(7, 10)], image::Rgba([255; 4]));
        assert_eq!(padded[(8, 10)], image::Rgba([205, 205, 205, 255]));
        assert_eq!(padded[(17, 13)], image::Rgba([202, 202, 202, 255]));
        assert_eq!(padded[(18, 13)], image::Rgba([255; 4]));
    }

    #[test]
    fn slow_preview_defers_readback_without_losing_steering_or_freshness() {
        let session = Session::synthetic_video(Duration::ZERO);
        let (sender, mut frames) = mailbox();
        let now = Instant::now();
        let sampler = Sampler {
            feed: session.feed.clone(),
            sender,
            last: Some(now),
        };
        assert!(!sampler.readback_due(now + STEERING_INTERVAL));
        assert!(sampler.readback_due(now + VIDEO_INTERVAL));
        assert!(sampler.sender.publish((now, RgbaImage::new(1, 1))));
        assert!(!sampler.readback_due(now + VIDEO_INTERVAL));
        assert!(sampler.readback_due(now + VIDEO_INTERVAL * 2));
        session.set_game_ocr(true);
        session.set_steering(true);
        assert!(!sampler.readback_due(now + STEERING_INTERVAL));
        assert!(sampler.readback_due(now + STEERING_INTERVAL * 2));
        assert!(frames.next().is_some());
        assert!(sampler.readback_due(now + STEERING_INTERVAL));
    }

    #[test]
    fn delayed_ocr_reads_the_latest_pair_once_and_respects_the_capture_interval() {
        let session = Session::synthetic_video(Duration::from_secs(2));
        let feed = &session.feed;
        let mut last = OcrClocks::default();
        let first = feed.next_ocr_sample(&mut last).unwrap();
        let start = first.video.time;
        assert!(feed.next_ocr_sample(&mut last).is_none());
        let publish = |seq, since| {
            let frame = QuestionFrame::new(seq, start + since, RgbaImage::new(2, 2));
            let pixels = Arc::downgrade(&frame.original);
            feed.state.lock().unwrap().frame = Some(frame);
            pixels
        };
        publish(2, OCR_INTERVAL - Duration::from_millis(1));
        assert!(feed.next_ocr_sample(&mut last).is_none());
        let skipped = publish(3, OCR_INTERVAL);
        let newest = publish(4, OCR_INTERVAL + VIDEO_INTERVAL);
        assert!(skipped.upgrade().is_none());
        let sample = feed.next_ocr_sample(&mut last).unwrap();
        assert_eq!(sample.video.seq, 4);
        assert!(Arc::ptr_eq(&sample.original, &newest.upgrade().unwrap()));
        publish(5, OCR_INTERVAL * 2);
        assert!(feed.next_ocr_sample(&mut last).is_none());
        publish(6, OCR_INTERVAL * 2 + VIDEO_INTERVAL);
        assert_eq!(feed.next_ocr_sample(&mut last).unwrap().video.seq, 6);
    }

    #[test]
    fn background_player_reads_require_a_matching_game_layout_and_fresh_hud() {
        let now = Instant::now();
        let mut clocks = OcrClocks::default();
        let mut image = RgbaImage::new(1922, 1112);
        let mut options = Options::game_layout();
        assert!(!clocks.sample_player(now, &options, &image));
        for row in [810, 817] {
            for x in 518..638 {
                image.put_pixel(x, row, image::Rgba([0, 150, 0, 255]));
            }
        }
        assert!(!clocks.sample_player(now + OCR_INTERVAL, &options, &image));
        assert!(clocks.sample_player(now + PLAYER_INTERVAL, &options, &image));
        assert!(!clocks.sample_player(now + PLAYER_INTERVAL * 2, &Options::default(), &image));
        options.game = "another-game".into();
        assert!(!clocks.sample_player(now + PLAYER_INTERVAL * 3, &options, &image));
    }

    #[test]
    fn game_layout_includes_window_chrome_and_preserves_the_journal() {
        let options = Options::game_layout();
        assert_eq!(options.game, GAME);
        assert_eq!(options.journal, Options::default().journal);
        for ([x, y, w, h], [left, top, right, bottom]) in [
            (options.target, [1280, 783, 1407, 807]),
            (options.minimap, [1726, 36, 1822, 50]),
            (options.tracker, [1588, 310, 1810, 852]),
        ] {
            assert!((x * 1922.0) as u32 <= left && (y * 1112.0) as u32 <= top);
            assert!(((x + w) * 1922.0) as u32 >= right && ((y + h) * 1112.0) as u32 >= bottom);
        }
    }

    #[test]
    fn party_tooltip_needs_a_completed_header_and_consistent_objectives() {
        let text = "[25] 悬 赏：黑 石 氏 族（完成）\n15/15 消灭黑石勇士（队友甲）\n１５／１５ 消灭黑石勇士（队友乙）";
        assert!(bounty_complete(text));
        assert!(!bounty_complete(&text.replace("完成", "未完成")));
        assert!(!bounty_complete(&text.replace("15/15", "1/15")));
        assert!(!bounty_complete(&text.replace("黑石勇士", "黑石猎人")));
        assert!(!bounty_complete("悬赏：黑石氏族（完成）"));
    }

    #[test]
    fn journal_forwards_only_known_quests_and_their_own_counters() {
        let raw = "任务：31/40\n赤脊山\n[25] 悬赏：黑 石 氏 族\n- １ ／ １５ 消灭黑石勇士\n[25] 群山中的嚎叫\n- 0/1 犹勒的爪子\n[23+] 暗影魔法\n[25+] 萨瑞尔祖恩\n玩家留言：私人文字";
        assert_eq!(
            journal_quests(raw),
            "悬赏：黑石氏族\n1/15 黑石勇士\n群山中的嚎叫\n0/1 犹勒的爪子\n暗影魔法\n萨瑞尔祖恩"
        );
        assert_eq!(
            journal_quests("Quest Log 3/25\nKobold Camp Cleanup\nKobold Vermin slain: 2/10"),
            "剿灭狗头人\n2/10 狗头人歹徒"
        );
    }

    #[test]
    fn journal_rejects_mismatches_and_unrelated_center_text() {
        for raw in [
            "悬赏：黑石氏族",
            "玩家名字\n萨瑞尔祖恩\n0/1 犹勒的爪子",
            "任务：31/40\n玩家留言\n一些文本",
            "群山中的嚎叫\n0/1 犹勒的爪子 1/1",
            "群山中的嚎叫\n2/1 犹勒的爪子",
            "群山中的嚎叫\n0/15 犹勒的爪子",
            "群山中的嚎叫\n另一项任务\n0/1 犹勒的爪子",
        ] {
            assert!(journal_quests(raw).is_empty(), "{raw}");
        }
    }

    #[test]
    fn slow_consumer_gets_only_the_latest_frame_and_wakes_on_shutdown() {
        let (tx, mut frames) = mailbox();
        for seq in 1..=100 {
            assert!(tx.publish(seq));
        }
        assert_eq!(frames.next(), Some(100));
        assert!(tx.publish(101));
        drop(tx);
        assert_eq!(frames.next(), Some(101));
        assert_eq!(frames.next(), None);
    }

    #[test]
    fn disconnected_preview_discards_pixels() {
        let (tx, samples) = mailbox();
        drop(samples);
        assert!(!tx.publish(42));
        assert!(tx.pending.lock().unwrap().is_none());
    }

    impl Session {
        pub(in crate::desktop) fn synthetic_video(age: Duration) -> Self {
            Self::synthetic_image(RgbaImage::new(1, 1), age)
        }

        pub(in crate::desktop) fn synthetic_image(image: RgbaImage, age: Duration) -> Self {
            // Only the visibility check uses a real HWND. No capture is started.
            let hwnd = unsafe { windows::Win32::UI::WindowsAndMessaging::GetDesktopWindow() };
            mock_session(hwnd.0 as usize, image, age)
        }

        pub(in crate::desktop) fn publish_synthetic_image(&self, image: RgbaImage) {
            let mut state = self.feed.state.lock().unwrap();
            let previous = state.frames.latest().unwrap();
            let time = Instant::now().max(previous.observed_at + Duration::from_nanos(1));
            let frame =
                QuestionFrame::from_capture(self.feed.capture_id, previous.seq + 1, time, image);
            assert!(state.frames.record(frame.stamp()));
            state.frame = Some(frame);
        }
    }

    fn mock_session(hwnd: usize, image: RgbaImage, age: Duration) -> Session {
        let now = Instant::now() - age;
        let mut frames = FrameLedger::default();
        let frame = QuestionFrame::from_capture(frames.capture_id(), 1, now, image);
        assert!(frames.record(frame.stamp()));
        Session {
            control: None,
            feed: Arc::new(Feed {
                capture_id: frames.capture_id(),
                hwnd,
                state: Mutex::new(FeedState {
                    stopped: false,
                    frames,
                    visible_since: now,
                    dialog_since: None,
                    game: None,
                    frame: Some(frame),
                    activity: Activity::default(),
                }),
            }),
            latest: Arc::new(Mutex::new(None)),
        }
    }

    #[test]
    fn companion_snapshot_requires_published_provenance_after_resize() {
        let session = Session::synthetic_image(RgbaImage::new(8, 4), Duration::from_secs(1));
        let initial = session.question_frame().unwrap();
        let observation = Observation {
            game: GAME.into(),
            minimap: String::new(),
            tracker: String::new(),
            target: String::new(),
        };
        let snapshot = Snapshot {
            capture_id: session.feed.capture_id,
            seq: initial.video.seq,
            time: initial.video.time,
            frame_size: initial.original.dimensions(),
            result: recognize(&observation),
            observation,
            player: None,
            server: false,
            dialog: None,
        };
        assert!(session.valid_snapshot(&snapshot));
        {
            let mut state = session.feed.state.lock().unwrap();
            let changed = snapshot.time + Duration::from_millis(100);
            let resized = state.frames.stamp(2, changed, (12, 9));
            let back =
                state
                    .frames
                    .stamp(3, changed + Duration::from_millis(100), snapshot.frame_size);
            assert!(state.frames.record(resized));
            assert!(state.frames.record(back));
        }
        assert!(!session.valid_snapshot(&snapshot));
        let restored = Snapshot {
            seq: 3,
            time: snapshot.time + Duration::from_millis(200),
            ..snapshot
        };
        assert!(session.valid_snapshot(&restored));
        session.feed.state.lock().unwrap().frames.invalidate();
        assert!(!session.valid_snapshot(&restored));
    }

    #[test]
    fn questions_share_native_pixels_and_release_the_replaced_frame() {
        let image = RgbaImage::from_pixel(1600, 900, image::Rgba([10, 20, 30, 255]));
        let pixels = image.as_raw().as_ptr();
        let session = Session::synthetic_image(image, Duration::ZERO);
        let first = session.question_frame().unwrap();
        let held = first.clone();
        assert_eq!(first.original.as_raw().as_ptr(), pixels);
        assert!(Arc::ptr_eq(&first.original, &held.original));
        assert_eq!(first.video.preview.dimensions(), (1280, 720));
        assert_eq!(
            first.video.preview.get_pixel(8, 8),
            first.original.get_pixel(8, 8)
        );
        let video = session.video().unwrap();
        assert!(Arc::ptr_eq(&video, &first.video));
        assert_eq!(first.original.dimensions(), (1600, 900));
        let original = Arc::downgrade(&first.original);
        drop(first);
        session.feed.state.lock().unwrap().frame =
            Some(QuestionFrame::new(2, Instant::now(), RgbaImage::new(8, 4)));
        assert_eq!(session.question_frame().unwrap().video.seq, 2);
        assert_eq!(held.video.seq, 1);
        drop(held);
        // A video-only consumer does not retain the native pixels.
        assert!(original.upgrade().is_none());
        assert_eq!(video.seq, 1);
    }

    #[test]
    fn question_guard_rejects_previous_visibility_period_and_dropped_session() {
        let session = Session::synthetic_video(Duration::from_secs(1));
        let guard = session.question_guard();
        let frame = session.question_frame().unwrap();
        assert!(guard(frame.stamp()));
        let resumed = frame.video.time + Duration::from_millis(100);
        {
            let mut state = session.feed.state.lock().unwrap();
            state.visible_since = resumed;
            state.frames.invalidate();
        }
        assert!(!guard(frame.stamp()));
        assert!(!guard(FrameStamp {
            seq: 2,
            observed_at: resumed,
            ..frame.stamp()
        }));
        {
            let mut state = session.feed.state.lock().unwrap();
            let stamp = state.frames.stamp(2, resumed, (1, 1));
            assert!(state.frames.record(stamp));
            state.frame = Some(QuestionFrame::from_capture(
                session.feed.capture_id,
                2,
                resumed,
                RgbaImage::new(1, 1),
            ));
        }
        assert!(guard(session.question_frame().unwrap().stamp()));
        let resized = resumed + Duration::from_millis(100);
        let restored = resized + Duration::from_millis(100);
        {
            let mut state = session.feed.state.lock().unwrap();
            let b = state.frames.stamp(3, resized, (8, 4));
            let a = state.frames.stamp(4, restored, (1, 1));
            assert!(state.frames.record(b));
            assert!(state.frames.record(a));
            state.frame = Some(QuestionFrame::from_capture(
                session.feed.capture_id,
                4,
                restored,
                RgbaImage::new(1, 1),
            ));
        }
        assert!(!guard(FrameStamp {
            seq: 2,
            observed_at: resumed,
            ..frame.stamp()
        }));
        assert!(!guard(FrameStamp {
            seq: 3,
            observed_at: resized,
            size: (8, 4),
            ..frame.stamp()
        }));
        let stamp = session.question_frame().unwrap().stamp();
        assert!(guard(stamp));
        assert!(!guard(FrameStamp {
            capture_id: FrameLedger::default().capture_id(),
            ..stamp
        }));
        let weak = Arc::downgrade(&session.feed);
        drop(session);
        assert!(weak.upgrade().is_none());
        assert!(!guard(stamp));
    }

    #[test]
    fn dialog_ocr_is_opt_in_and_polling_does_not_reset_its_start_time() {
        let session = mock_session(0, RgbaImage::new(1, 1), Duration::ZERO);
        let since = || session.feed.state.lock().unwrap().dialog_since;
        assert_eq!(since(), None);
        let before = Instant::now();
        session.set_dialog_ocr(true);
        let enabled = since().unwrap();
        assert!(enabled >= before);
        session.set_dialog_ocr(true);
        assert_eq!(since(), Some(enabled));
        session.set_dialog_ocr(false);
        assert_eq!(since(), None);
    }

    #[test]
    fn game_ocr_is_scoped_to_the_order_and_visible_frame() {
        let session = Session::synthetic_video(Duration::from_secs(1));
        let previous = session.video().unwrap().time;
        assert!(!session.feed.wants_game(previous));
        session.set_game_ocr(true);
        assert!(!session.feed.wants_game(previous));
        let now = Instant::now();
        {
            let mut state = session.feed.state.lock().unwrap();
            let stamp = state.frames.stamp(2, now, (8, 4));
            assert!(state.frames.record(stamp));
            state.frame = Some(QuestionFrame::from_capture(
                session.feed.capture_id,
                2,
                now,
                RgbaImage::new(8, 4),
            ));
        }
        let sample = GameObservation {
            seq: 2,
            ..Default::default()
        };
        assert!(session.feed.wants_game(now));
        assert!(!session.feed.wants_dialog(now));
        session.feed.publish_game(now, (8, 4), sample.clone());
        session.set_game_ocr(true);
        assert_eq!(session.game_observations(), vec![(now, sample.clone())]);
        assert!(session.game_observations().is_empty());
        session.feed.publish_game(now, (4, 4), sample.clone());
        assert!(session.game_observations().is_empty());
        session.feed.publish_game(now, (8, 4), sample.clone());
        session.feed.state.lock().unwrap().visible_since = now + Duration::from_millis(1);
        assert!(session.game_observations().is_empty());
        session.feed.state.lock().unwrap().visible_since = previous;
        session.feed.publish_game(now, (8, 4), sample.clone());
        session.set_game_ocr(false);
        assert!(session.game_observations().is_empty());
        session.set_game_ocr(true);
        session.feed.publish_game(now, (8, 4), sample);
        assert!(session.game_observations().is_empty());
    }

    #[test]
    fn game_ocr_keeps_a_bounded_ordered_history_without_expired_samples() {
        let session = Session::synthetic_video(Duration::from_secs(4));
        let start = session.video().unwrap().time;
        let now = Instant::now() - Duration::from_millis(20);
        session.set_game_ocr(true);
        {
            let mut state = session.feed.state.lock().unwrap();
            state.visible_since = start;
            state.game.as_mut().unwrap().since = start;
        }
        let frame_time = |seq: u64| now + Duration::from_millis(seq);
        let record = |seq: u64| {
            let time = frame_time(seq);
            let mut state = session.feed.state.lock().unwrap();
            let stamp = state.frames.stamp(seq, time, (1, 1));
            assert!(state.frames.record(stamp));
            state.frame = Some(QuestionFrame::from_capture(
                session.feed.capture_id,
                seq,
                time,
                RgbaImage::new(1, 1),
            ));
        };
        let publish = |seq, time| {
            session.feed.publish_game(
                time,
                (1, 1),
                GameObservation {
                    seq,
                    ..Default::default()
                },
            );
        };
        record(2);
        publish(1, start);
        publish(2, frame_time(2));
        publish(2, frame_time(2));
        publish(1, frame_time(2));
        publish(3, frame_time(2)); // Never published: reject forged provenance.
        let ids = || {
            session
                .game_observations()
                .into_iter()
                .map(|(_, o)| o.seq)
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(), [2]);
        for seq in 3..15 {
            record(seq);
            publish(seq, frame_time(seq));
        }
        assert_eq!(ids(), [7, 8, 9, 10, 11, 12, 13, 14]);
        assert!(ids().is_empty());
    }

    #[test]
    fn closed_window_invalidates_frames_and_reader_does_not_extend_session() {
        let session = mock_session(0, RgbaImage::new(1, 1), Duration::ZERO);
        let reader = session.video_source();
        let guard = session.question_guard();
        let stamp = session
            .feed
            .state
            .lock()
            .unwrap()
            .frame
            .as_ref()
            .unwrap()
            .stamp();
        let weak = Arc::downgrade(&session.feed);
        assert!(session.video().is_none());
        assert!(session.question_frame().is_none());
        assert!(!guard(stamp));
        assert!(session.feed.state.lock().unwrap().frame.is_none());
        drop(session);
        assert!(weak.upgrade().is_none());
        assert!(reader().is_none());
    }

    #[test]
    fn strips_padded_rows_without_corrupting_rgba() {
        let packed = [1, 2, 3, 4, 5, 6, 7, 8];
        let padded = [1, 2, 3, 4, 0, 0, 0, 0, 5, 6, 7, 8, 0, 0, 0, 0];
        assert_eq!(copy_rgba(1, 2, 8, &padded).into_raw(), packed);
        assert_eq!(copy_rgba(1, 2, 4, &packed).into_raw(), packed);
    }

    #[test]
    fn preview_fits_without_stretching_or_upscaling() {
        for (size, expected) in [
            ((640, 480), (640, 480)),
            ((1920, 1080), (1280, 720)),
            ((600, 1200), (400, 800)),
        ] {
            assert_eq!(
                preview(&RgbaImage::new(size.0, size.1)).dimensions(),
                expected
            );
        }
    }
}
