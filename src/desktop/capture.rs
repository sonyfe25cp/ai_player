use anyhow::{Context as _, Result, ensure};
use azeroth_companion::{
    assistant,
    model::{GAME, Observation, Recognition, recognize},
    realtime::VideoFrame,
};
use image::{DynamicImage, RgbaImage, imageops};
use std::{
    sync::{Arc, Mutex, MutexGuard, mpsc},
    thread,
    time::{Duration, Instant},
};
use windows::{
    Globalization::Language,
    Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap},
    Media::Ocr::OcrEngine,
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
    graphics_capture_api::InternalCaptureControl,
    settings::{
        ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
        MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
    },
    window::Window,
};

type CaptureError = Box<dyn std::error::Error + Send + Sync>;
const VIDEO_INTERVAL: Duration = Duration::from_millis(166);
const OCR_INTERVAL: Duration = Duration::from_millis(600);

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
    pub language: &'static str,
    pub server: bool,
    pub target: [f32; 4],
    pub minimap: [f32; 4],
    pub tracker: [f32; 4],
    pub journal: [f32; 4],
}

impl Default for Options {
    fn default() -> Self {
        Self {
            language: "zh-Hans",
            server: false,
            target: [0.12, 0.0, 0.28, 0.14],
            minimap: [0.77, 0.0, 0.23, 0.17],
            tracker: [0.74, 0.16, 0.26, 0.46],
            journal: [0.372, 0.14, 0.165, 0.475],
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
            minimap: region(1723.0, 35.0, 101.0, 16.0),
            tracker: region(1580.0, 302.0, 238.0, 558.0),
            ..Self::default()
        }
    }
}

pub struct Snapshot {
    pub time: Instant,
    pub observation: Observation,
    pub result: Recognition,
    pub server: bool,
    pub preview: DynamicImage,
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
    hwnd: usize,
    state: Mutex<FeedState>,
}

struct FeedState {
    stopped: bool,
    visible_since: Instant,
    video: Option<Arc<VideoFrame>>,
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
            state.video = None;
            state.visible_since = Instant::now();
            return None;
        }
        Some(state)
    }

    fn accepts(&self, time: Instant) -> bool {
        self.live().is_some_and(|state| time >= state.visible_since)
    }

    fn video(&self) -> Option<Arc<VideoFrame>> {
        self.live()?.video.clone()
    }

    fn stop(&self) {
        let mut state = self.state.lock().unwrap();
        state.stopped = true;
        state.video = None;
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
        let feed = Arc::new(Feed {
            hwnd: choice.id,
            state: Mutex::new(FeedState {
                stopped: false,
                visible_since: Instant::now(),
                video: None,
            }),
        });
        let (sender, frames) = mailbox();
        let control = Sampler::start_free_threaded(Settings::new(
            window,
            CursorCaptureSettings::WithoutCursor,
            DrawBorderSettings::Default,
            SecondaryWindowSettings::Default,
            MinimumUpdateIntervalSettings::Default,
            DirtyRegionSettings::Default,
            ColorFormat::Rgba8,
            Sampler {
                feed: feed.clone(),
                sender,
                last: None,
            },
        ))
        .map_err(|error| anyhow::anyhow!("窗口捕捉启动失败：{error}"))?;
        let (ocr, samples) = mailbox();
        let stream = feed.clone();
        thread::spawn(move || {
            let mut last_ocr = None;
            for (index, (time, frame)) in frames.enumerate() {
                if !stream.accepts(time) {
                    continue;
                }
                let video = Arc::new(VideoFrame {
                    seq: index as u64 + 1,
                    time,
                    preview: preview(&frame),
                });
                {
                    let Some(mut state) = stream.live().filter(|s| time >= s.visible_since) else {
                        continue;
                    };
                    state.video = Some(video.clone());
                }
                // OCR gets the original pixels and the exact matching preview.
                // Missing OCR support must never shut down the video path.
                if last_ocr.is_none_or(|last| time.duration_since(last) >= OCR_INTERVAL) {
                    last_ocr = Some(time);
                    ocr.publish((video, frame));
                }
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
                let language = Language::CreateLanguage(&HSTRING::from(options.language))?;
                let engine = OcrEngine::TryCreateFromLanguage(&language)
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
            let mut empty_journal = None;
            for (video, frame) in samples {
                if !stream.accepts(video.time) {
                    continue;
                }
                let result = analyze(
                    &video,
                    frame,
                    &engine,
                    &options,
                    &stream,
                    &mut empty_journal,
                )
                .map_err(|error| format!("画面分析失败：{error}"));
                if stream.accepts(video.time) {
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

    pub fn minimized(&self) -> bool {
        self.feed.live().is_none()
    }

    pub fn video(&self) -> Option<Arc<VideoFrame>> {
        self.feed.video()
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
        if self
            .last
            .is_some_and(|last| now.duration_since(last) < VIDEO_INTERVAL)
            || !self.feed.accepts(now)
        {
            return Ok(());
        }
        self.last = Some(now);
        let (width, height) = (frame.width(), frame.height());
        if width < 200 || height < 150 || width > 7680 || height > 4320 {
            return Ok(());
        }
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

fn preview(frame: &RgbaImage) -> RgbaImage {
    let (w, h) = frame.dimensions();
    if w <= 1280 && h <= 800 {
        return frame.clone();
    }
    let scale = (1280.0 / w as f64).min(800.0 / h as f64);
    imageops::thumbnail(
        frame,
        (w as f64 * scale).round() as u32,
        (h as f64 * scale).round() as u32,
    )
}

struct Apartment;

impl Apartment {
    fn new() -> Result<Self> {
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

fn analyze(
    video: &VideoFrame,
    frame: RgbaImage,
    engine: &OcrEngine,
    options: &Options,
    stream: &Feed,
    empty_journal: &mut Option<Instant>,
) -> Result<Snapshot> {
    let time = video.time;
    let mut observation = Observation {
        game: GAME.into(),
        minimap: read(engine, &frame, options.minimap, true)?,
        tracker: read(engine, &frame, options.tracker, false)?,
        target: read(engine, &frame, options.target, false)?,
    };
    // The journal is normally closed. Back off only on misses, never reuse
    // old quest text, and do not delay video or invalidate the main OCR path.
    if empty_journal.is_none_or(|last| time.duration_since(last) >= OCR_INTERVAL * 2)
        && stream.accepts(time)
    {
        let journal = read(engine, &frame, options.journal, true)
            .map(|text| journal_quests(&text))
            .unwrap_or_default();
        *empty_journal = journal.is_empty().then_some(time);
        if !journal.is_empty() {
            observation.tracker.push('\n');
            observation.tracker.push_str(&journal);
        }
    }
    // The party tooltip can include other players' names and progress. Only
    // forward a fixed, corroborated objective, never the text of the tooltip.
    if options.target == Options::game_layout().target
        && stream.accepts(time)
        && let Ok(text) = read(engine, &frame, [0.85, 0.79, 0.15, 0.14], true)
        && bounty_complete(&text)
    {
        observation
            .tracker
            .push_str("\n悬赏：黑石氏族\n15/15 黑石勇士");
    }
    observation.tracker = observation.tracker.chars().take(2000).collect();
    drop(frame);
    let remote = (options.server
        && observation.valid()
        && time.elapsed() < Duration::from_secs(5)
        && stream.accepts(time))
    .then(|| assistant::remote_recognize(&observation).ok())
    .flatten()
    .filter(|answer| answer.revision == azeroth_companion::model::REVISION);
    let server = remote.is_some();
    let result = remote.unwrap_or_else(|| recognize(&observation));
    Ok(Snapshot {
        time,
        observation,
        result,
        server,
        preview: DynamicImage::ImageRgba8(video.preview.clone()),
    })
}

// Only canonical quest names and associated, unambiguous counters can leave
// this crop. It overlaps the centre of the game when the map is closed.
fn normalized_lines(text: &str) -> Vec<String> {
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

fn ratio(line: &str) -> Option<(u16, u16)> {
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
    let mut crop = imageops::crop_imm(frame, left, top, width, height).to_image();
    // The small gold location label is surrounded by the clock and a metallic
    // frame. Exclude those edges and give the OCR engine a clean page margin.
    if small_text && region[2] <= 0.1 && region[3] <= 0.04 {
        let mut padded = RgbaImage::from_pixel(width + 16, height + 20, image::Rgba([255; 4]));
        for (x, y, pixel) in crop.enumerate_pixels() {
            let shade = 255 - pixel[1];
            padded.put_pixel(x + 8, y + 10, image::Rgba([shade, shade, shade, 255]));
        }
        crop = padded;
    }
    let (width, height) = crop.dimensions();
    let max = OcrEngine::MaxImageDimension()?;
    let scale = if region[2] <= 0.14 && region[3] <= 0.08 {
        (max.min(1280) as f32 / width.max(height) as f32).min(4.0)
    } else if small_text {
        (max.min(1280) as f32 / width.max(height) as f32).min(2.4)
    } else {
        (max as f32 / width.max(height) as f32).min(if width < 550 { 1.6 } else { 1.0 })
    };
    let crop = imageops::resize(
        &crop,
        ((width as f32 * scale) as u32).max(1),
        ((height as f32 * scale) as u32).max(1),
        imageops::FilterType::Triangle,
    );
    ocr_pixels(engine, crop)
}

fn ocr_pixels(engine: &OcrEngine, crop: RgbaImage) -> Result<String> {
    let bitmap = SoftwareBitmap::Create(
        BitmapPixelFormat::Bgra8,
        crop.width() as i32,
        crop.height() as i32,
    )?;
    let mut bgra = crop.into_raw();
    for pixel in bgra.chunks_exact_mut(4) {
        pixel.swap(0, 2);
        pixel[3] = 255;
    }
    let writer = DataWriter::new()?;
    writer.WriteBytes(&bgra)?;
    bitmap.CopyFromBuffer(&writer.DetachBuffer()?)?;
    let lines = engine.RecognizeAsync(&bitmap)?.join()?.Lines()?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_layout_includes_window_chrome_and_preserves_the_journal() {
        let options = Options::game_layout();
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
    fn disconnected_ocr_discards_pixels() {
        let (tx, samples) = mailbox();
        drop(samples);
        assert!(!tx.publish(42));
        assert!(tx.pending.lock().unwrap().is_none());
    }

    #[test]
    fn closed_window_invalidates_frames_and_reader_does_not_extend_session() {
        let now = Instant::now();
        let session = Session {
            control: None,
            feed: Arc::new(Feed {
                hwnd: 0,
                state: Mutex::new(FeedState {
                    stopped: false,
                    visible_since: now,
                    video: Some(Arc::new(VideoFrame {
                        time: now,
                        seq: 1,
                        preview: RgbaImage::new(1, 1),
                    })),
                }),
            }),
            latest: Arc::new(Mutex::new(None)),
        };
        let reader = session.video_source();
        let weak = Arc::downgrade(&session.feed);
        assert!(session.video().is_none());
        assert!(session.feed.state.lock().unwrap().video.is_none());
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
