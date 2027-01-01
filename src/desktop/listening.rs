//! Metering never buffers or transcribes speech. Automatic and single-shot
//! input use bounded in-memory utterances and an in-memory SenseVoice recognizer.
#[cfg(test)]
mod echo_tests;
mod profile;
mod speaker;

use super::{
    ACCENT, App, Event, MUTED, Mood,
    capture::QuestionFrame,
    egui, join_voice,
    microphone::{self, Device},
    playback_reference::{self, Output, Route},
    sensevoice::{self, Decoder},
    speaker_model::{self, Extractor},
    system_voice, voice,
};
use anyhow::{Context, Result, ensure};
use speaker::{Gate, Speaker};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const RATE: usize = 16_000;
const TEST_SECONDS: u64 = 3;
const MAX_SECONDS: u64 = 15;
const WINDOW: usize = RATE / 50; // 20 ms, independent of device packet size
const COMMAND_SILENCE: usize = 30 * WINDOW; // 600 ms
const VOICE_FRAME_SKEW: Duration = Duration::from_millis(500);
const ECHO_TAIL: Duration = Duration::from_millis(350);
const CONTINUOUS_HINT: &str = "开启后逐句自动提问，和「按一下说话」共用附图设置。默认播报时暂停收音。周围谈话也可能发给模型并产生费用。";

#[derive(Default)]
pub(super) struct Meter {
    count: usize,
    peak: u16,
}

impl Meter {
    fn observe(&mut self, samples: &[i16]) -> u16 {
        let peak = samples.iter().map(|v| v.unsigned_abs()).max().unwrap_or(0);
        self.count += samples.len();
        self.peak = self.peak.max(peak);
        peak
    }

    fn report(&self) -> String {
        if self.count == 0 {
            "麦克风没有返回音频数据，请检查连接和权限。".into()
        } else if self.peak == 0 {
            "麦克风只返回静音，请检查硬件静音键和系统输入音量。".into()
        } else {
            let signal = if self.peak < 160 {
                "输入很弱，试着靠近麦克风或调高输入音量"
            } else {
                "已收到声音"
            };
            format!(
                "{signal}。峰值 {:.0} dBFS，测试音频没有转写或发送。",
                db(self.peak)
            )
        }
    }
}

fn db(peak: u16) -> f32 {
    20.0 * (peak.max(1) as f32 / 32_768.0).log10()
}

#[derive(Default)]
struct Phrase {
    audio: Vec<i16>,
    levels: Vec<u16>,
    threshold: u16,
    loudest: u32,
    last_near: usize,
    checked: usize,
    first: Option<usize>,
    last: usize,
    voiced: usize,
}

impl Phrase {
    fn append(&mut self, pcm: &[i16]) -> bool {
        let left = MAX_SECONDS as usize * RATE - self.audio.len();
        self.audio.extend_from_slice(&pcm[..pcm.len().min(left)]);
        for frame in self.audio[self.levels.len() * WINDOW..].chunks_exact(WINDOW) {
            self.levels.push(rms(frame));
        }
        // Buffer the first 200 ms so a fan already running at startup doesn't
        // count as a speech onset. Re-estimate the floor from quiet frames
        // every 200 ms, independently of how WASAPI splits its packets.
        while self.levels.len() >= 10 && self.checked / WINDOW < self.levels.len() {
            let i = self.checked / WINDOW;
            if i.is_multiple_of(10) {
                let end = (i + 1).max(10);
                let mut recent = self.levels[end.saturating_sub(60)..end].to_vec();
                let n = recent.len() / 6;
                let floor = *recent.select_nth_unstable(n).1;
                self.threshold = floor.saturating_mul(2).max(80);
            }
            // Over a persistent TV soundtrack the level may never drop to
            // silence. Track the loudest nearby syllable, not individual peaks.
            if i >= 4 {
                let strength = syllable(&self.levels[i - 4..=i]);
                self.loudest = self.loudest.max(strength);
                if 3 * strength >= self.loudest {
                    self.last_near = self.checked + WINDOW;
                }
            }
            if self.levels[i] >= self.threshold && self.checked <= self.last_near + RATE / 5 {
                if self.voiced < RATE / 10 && self.checked.saturating_sub(self.last) > RATE / 4 {
                    self.first = None;
                    self.voiced = 0;
                }
                self.first.get_or_insert(self.checked);
                self.last = self.checked + WINDOW;
                self.voiced += WINDOW;
            }
            self.checked += WINDOW;
        }
        let enough = self.voiced >= RATE / 10;
        let silence = self.checked.saturating_sub(self.last);
        self.audio.len() < MAX_SECONDS as usize * RATE
            && if enough {
                silence < RATE
            } else {
                self.checked < RATE * 7
            }
    }

    fn speech(&self) -> Result<&[i16]> {
        ensure!(
            self.voiced >= RATE / 10,
            voice::UnclearSpeech("未检测到清晰语音，请在「设置 → 语音输入」测试麦克风。")
        );
        // Preserve a short lead-in for soft consonants. Gain is applied only
        // inside SenseVoice, never to the growing capture buffer.
        let start = self.first.unwrap_or_default().saturating_sub(RATE / 3);
        Ok(&self.audio[start..])
    }

    // Exclude distant dialogue before and after a nearby speaker. A rolling
    // 100 ms average avoids letting a single key click set the reference.
    fn foreground(&self) -> Option<&[i16]> {
        let levels = &self.levels[..self.last / WINDOW];
        let near = |w: &[u16]| 3 * syllable(w) >= self.loudest;
        let first = levels.windows(5).position(near)?;
        let last = levels.windows(5).rposition(near)? + 5;
        // Keep enough context for unvoiced initials and short commands.
        let onset = self.first?.saturating_sub(RATE / 6);
        let start = if first * WINDOW > onset + RATE * 3 / 4 {
            first * WINDOW - RATE / 5
        } else {
            onset
        };
        self.audio
            .get(start..(last * WINDOW + RATE / 5).min(self.audio.len()))
    }
}

fn syllable(levels: &[u16]) -> u32 {
    let sum: u32 = levels.iter().map(|&v| u32::from(v)).sum();
    sum - u32::from(*levels.iter().max().unwrap())
}

fn rms(frame: &[i16]) -> u16 {
    let energy: i64 = frame.iter().map(|&n| i64::from(n).pow(2)).sum();
    (energy as f64 / frame.len() as f64).sqrt() as u16
}

#[derive(Clone, Copy)]
pub(super) enum Phase {
    Preparing,
    Recording,
    Recognizing,
}

pub(super) enum Outcome {
    Test(Meter),
    Enrolled(Vec<f32>),
    Filtered,
    Question(String),
}

pub(super) enum InputEvent {
    Devices(Result<Vec<Device>>),
    Outputs(Result<Vec<Output>>),
    Playback(String, bool),
    Engine(Result<Arc<Decoder>>),
    InstallProgress(String),
    SpeakerEngine(Result<Arc<Extractor>>),
    SpeakerProgress(String),
    Enrolling(usize),
    Candidate,
    SpeechStarted,
    SpeechEnded(Instant),
    VoiceAnchor(Instant),
    Paused(Instant, String),
    Preview(String),
    Progress(Phase, u16),
    Done(Result<Outcome>),
}

/// Never run ONNX in the capture callback. Keep at most one pending snapshot
/// and join the preview worker before Done, so a stale preview cannot appear
/// after cancellation, the final result, or a change of model/permissions.
fn transcribe(
    decoder: &Decoder,
    gate: Option<&Gate>,
    control_enabled: bool,
    cancel: &AtomicBool,
    finish: &AtomicBool,
    send: &(impl Fn(InputEvent) + Sync),
    capture: impl FnOnce(&mut dyn FnMut(&[i16]) -> bool) -> Result<()>,
) -> Result<Outcome> {
    use azeroth_companion::orders::{GameRequest, Order, classify_desktop};

    let mut phrase = Phrase::default();
    let mut preview_at = 0;
    let preview_interval = if gate.is_some() { RATE } else { RATE / 2 };
    let mut last_voice = None;
    let completed = AtomicBool::new(false);
    let verified = AtomicBool::new(false);
    // A preview may shorten only the pause it observed. Its text never
    // substitutes for the final transcription or the final speaker check.
    let command_end = AtomicUsize::new(0);
    thread::scope(|scope| -> Result<()> {
        let (tx, rx) = mpsc::sync_channel::<(Vec<i16>, Option<(usize, Instant)>)>(1);
        let done = &completed;
        let endpoint = &command_end;
        // Do not queue work behind a slow CPU once the final audio is ready.
        let started = &verified;
        let worker = scope.spawn(move || {
            while let Ok((pcm, pause)) = rx.recv() {
                if cancel.load(Ordering::Relaxed) || done.load(Ordering::Relaxed) {
                    break;
                }
                if let Some(gate) = gate {
                    if !gate.accepts(&pcm).unwrap_or(false)
                        || cancel.load(Ordering::Relaxed)
                        || done.load(Ordering::Relaxed)
                    {
                        continue;
                    }
                    if !started.swap(true, Ordering::Relaxed) {
                        send(InputEvent::SpeechStarted);
                    }
                }
                if let Ok(text) = decoder(&pcm)
                    && !text.is_empty()
                    && !cancel.load(Ordering::Relaxed)
                {
                    if let Some((last, at)) = pause {
                        if control_enabled
                            && matches!(classify_desktop(&text), Some(GameRequest::Command(order)) if order != Order::Goal)
                        {
                            endpoint.store(last, Ordering::Relaxed);
                        }
                        if gate.is_none() {
                            send(InputEvent::Paused(at, text.clone()));
                        }
                    }
                    send(InputEvent::Preview(text));
                }
            }
        });
        let mut paused_at = 0;
        let mut anchored_at = 0;
        let result = capture(&mut |pcm| {
            let previous = phrase.last;
            let more = phrase.append(pcm) && !finish.load(Ordering::Relaxed);
            if phrase.last > previous {
                // Timestamp the last voiced 20 ms window, before the end-of-speech
                // timeout and final recognition. A packet may also contain silence.
                let trailing = phrase.audio.len() - phrase.last;
                last_voice = Instant::now()
                    .checked_sub(Duration::from_secs_f64(trailing as f64 / RATE as f64));
            }
            if phrase.voiced >= RATE / 10 {
                if preview_at == 0 {
                    send(if gate.is_some() {
                        InputEvent::Candidate
                    } else {
                        InputEvent::SpeechStarted
                    });
                    preview_at = phrase.first.unwrap_or_default() + preview_interval;
                }
                let silence = phrase.checked - phrase.last;
                // Candidate only: no inference or forwarding until final speech is accepted.
                if silence >= 14 * WINDOW
                    && anchored_at != phrase.last
                    && let Some(at) = last_voice
                {
                    anchored_at = phrase.last;
                    send(InputEvent::VoiceAnchor(at));
                }
                if silence >= COMMAND_SILENCE && command_end.load(Ordering::Relaxed) == phrase.last
                {
                    return false;
                }
                // Other speech keeps the full second. Identity-filtered
                // previews stay local and never start speculative vision.
                let pause = last_voice
                    .filter(|_| {
                        (gate.is_none() || control_enabled)
                            && silence >= 14 * WINDOW
                            && paused_at != phrase.last
                    })
                    .map(|at| (phrase.last, at));
                let due = phrase.checked >= preview_at;
                if more
                    && (due || pause.is_some())
                    && let Some(audio) = if gate.is_some() {
                        phrase.foreground()
                    } else {
                        phrase.speech().ok()
                    }
                {
                    // Never block the microphone. A later window may catch
                    // the same pause once the preview worker is free.
                    if tx.try_send((audio.to_vec(), pause)).is_ok() && pause.is_some() {
                        paused_at = phrase.last;
                    }
                    preview_at = phrase.checked + preview_interval;
                }
            }
            more
        });
        done.store(true, Ordering::Relaxed);
        if result.is_ok() && phrase.voiced >= RATE / 10 {
            if let Some(ended) = last_voice {
                send(InputEvent::SpeechEnded(ended));
            }
            send(InputEvent::Progress(Phase::Recognizing, 0));
        }
        drop(tx);
        worker
            .join()
            .map_err(|_| anyhow::anyhow!("SenseVoice 实时预览异常"))?;
        result
    })?;
    ensure!(!cancel.load(Ordering::Relaxed), "已取消聆听");
    let speech = if let Some(gate) = gate {
        let Some(pcm) = phrase.foreground().filter(|_| phrase.voiced >= RATE / 10) else {
            return Ok(Outcome::Filtered);
        };
        // A matching preview never authorizes later audio. Recheck the final
        // clip, including the tail, before any text can be committed.
        if !gate.accepts(pcm)? {
            return Ok(Outcome::Filtered);
        }
        ensure!(!cancel.load(Ordering::Relaxed), "已取消聆听");
        if !verified.load(Ordering::Relaxed) {
            send(InputEvent::SpeechStarted);
        }
        pcm
    } else {
        phrase.speech()?
    };
    let text = decoder(speech)?;
    ensure!(!cancel.load(Ordering::Relaxed), "已取消聆听");
    Ok(Outcome::Question(text))
}

enum Job {
    Test,
    Enroll(Arc<Extractor>),
    Transcribe(Arc<Decoder>, Option<Gate>, Route),
}

fn record(
    id: Option<&str>,
    job: Job,
    control_enabled: bool,
    cancel: &AtomicBool,
    finish: &AtomicBool,
    send: impl Fn(InputEvent) + Sync,
) -> Result<Outcome> {
    let mut meter = Meter::default();
    let mut updated = Instant::now();
    let mut peak = 0;
    let (seconds, route) = match &job {
        Job::Test => (TEST_SECONDS, Route::Off),
        Job::Enroll(_) => (speaker::ENROLL_SECONDS, Route::Off),
        Job::Transcribe(_, _, route) => (MAX_SECONDS, route.clone()),
    };
    let mut capture = |on_audio: &mut dyn FnMut(&[i16]) -> bool| -> Result<()> {
        microphone::capture(
            id,
            cancel,
            Duration::from_secs(seconds),
            &route,
            |name, signal| send(InputEvent::Playback(name.to_owned(), signal)),
            |pcm| {
                if pcm.is_empty() {
                    send(InputEvent::Progress(Phase::Recording, 0));
                    return true;
                }
                peak = peak.max(meter.observe(pcm));
                if updated.elapsed() >= Duration::from_millis(55) {
                    send(InputEvent::Progress(Phase::Recording, peak));
                    updated = Instant::now();
                    peak = 0;
                }
                on_audio(pcm)
            },
        )?;
        ensure!(!cancel.load(Ordering::Relaxed), "已取消聆听");
        ensure!(
            meter.count > 0,
            "麦克风未返回数据，请检查连接及麦克风权限。"
        );
        Ok(())
    };
    match job {
        Job::Transcribe(decoder, gate, _) => transcribe(
            &*decoder,
            gate.as_ref(),
            control_enabled,
            cancel,
            finish,
            &send,
            capture,
        ),
        Job::Enroll(extractor) => speaker::enroll(&*extractor, cancel, &send, capture),
        Job::Test => {
            let mut remaining = TEST_SECONDS as usize * RATE;
            capture(&mut |pcm| {
                remaining = remaining.saturating_sub(pcm.len());
                remaining != 0
            })?;
            Ok(Outcome::Test(meter))
        }
    }
}

fn round_trip(decoder: &Decoder, prompt: &str) -> Result<String> {
    let mut samples = voice::synthetic_sample(prompt)?;
    samples.resize(samples.len() + RATE, 0);
    let mut phrase = Phrase::default();
    for packet in samples.chunks(160) {
        if !phrase.append(packet) {
            break;
        }
    }
    decoder(phrase.speech()?)
}

/// Exercise free dictation and local intent routing with synthetic audio, without opening a microphone,
/// starting a capture session or dispatching the parsed order.
pub(super) fn probe() -> Result<String> {
    use azeroth_companion::orders::{Direction, GameRequest, Order, classify, parse};
    let decoder = sensevoice::load("zh-CN")?;
    let mut audio = voice::synthetic_sample("你好，请问这个任务下一步怎么做？")?;
    audio.resize(audio.len() + RATE, 0);
    let started = Instant::now();
    let previewed = AtomicBool::new(false);
    let Outcome::Question(final_text) = transcribe(
        &*decoder,
        None,
        false,
        &AtomicBool::new(false),
        &AtomicBool::new(false),
        &|event| {
            if let InputEvent::Preview(text) = event {
                println!("预览 · {} ms · {text}", started.elapsed().as_millis());
                previewed.store(true, Ordering::Relaxed);
            }
        },
        |push| {
            for packet in audio.chunks(WINDOW) {
                thread::sleep(Duration::from_millis(20));
                if !push(packet) {
                    break;
                }
            }
            Ok(())
        },
    )?
    else {
        unreachable!()
    };
    ensure!(
        previewed.load(Ordering::Relaxed),
        "模拟录音过程中未出现预览"
    );
    ensure!(
        final_text.contains("任务") && parse(&final_text).is_none(),
        "最终转写异常：{final_text}"
    );
    let text = round_trip(&*decoder, "这个任务怎么做")?;
    ensure!(
        text.contains("任务") && parse(&text).is_none(),
        "测试问题转写异常：{text}"
    );
    let mut verified = vec![final_text, text];
    for (prompt, intent) in [
        ("向前走", Order::Move(Direction::Forward)),
        ("哎，控制人物往前走。", Order::Move(Direction::Forward)),
        ("快点往前走。", Order::Move(Direction::Forward)),
        ("用技能二。", Order::Cast(2)),
        ("按按技能二。", Order::Cast(2)),
        ("右键点击狮鹫管理员。", Order::ClickMaster("狮鹫管理员")),
        ("你点呀。", Order::ClickAgain),
        ("OK，已经可以了，快去找尸体。", Order::Goal),
        ("向前走到路口然后左转", Order::Goal),
        ("帮我攻击前面的敌人", Order::Goal),
        ("回去交任务", Order::Goal),
        ("停止操作", Order::Stop),
    ] {
        let heard = round_trip(&*decoder, prompt)?;
        ensure!(
            parse(&heard) == Some(intent),
            "指令「{prompt}」未识别为预期意图：{heard}"
        );
        verified.push(heard);
    }
    let heard = round_trip(&*decoder, "你可以替我移动。")?;
    ensure!(
        classify(&heard) == Some(GameRequest::Status),
        "没有方向的授权语句识别异常：{heard}"
    );
    verified.push(heard);
    for prompt in ["不要回去交任务", "不要向前走", "向前走吗", "攻击当前目标吗"]
    {
        match round_trip(&*decoder, prompt) {
            Ok(heard) => ensure!(
                parse(&heard).is_none(),
                "「{prompt}」被转写成了指令：{heard}"
            ),
            Err(error) if error.is::<voice::UnclearSpeech>() => (),
            Err(error) => return Err(error),
        }
    }
    Ok(verified.join(" / "))
}

pub(super) fn diagnose(test: bool, name: Option<String>) -> Result<()> {
    let devices = microphone::devices()?;
    for device in &devices {
        println!(
            "{} | default={} | muted={:?} | volume={:?}",
            device.name, device.default, device.muted, device.volume
        );
    }
    ensure!(!devices.is_empty(), "没有可用的录音设备");
    if !test {
        sensevoice::load("zh-CN")?;
        println!("本地识别 · SenseVoice INT8 (CPU) · 中文 / 英语");
        return Ok(());
    }
    let selected: Vec<_> = devices
        .iter()
        .filter(|d| name.as_ref().map_or(d.default, |n| d.name.contains(n)))
        .collect();
    ensure!(selected.len() == 1, "请选择唯一的录音设备");
    let Outcome::Test(meter) = record(
        Some(&selected[0].id),
        Job::Test,
        false,
        &AtomicBool::new(false),
        &AtomicBool::new(false),
        |_| {},
    )?
    else {
        unreachable!()
    };
    println!("{} samples at 16 kHz. {}", meter.count, meter.report());
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Continuous,
    Question,
    Test,
    Enroll,
}

#[derive(Clone, Copy)]
struct Overlap {
    speech_id: u64,
    reference_seen: bool,
}

pub(super) struct Input {
    pub scanned: bool,
    refreshing: bool,
    devices: Vec<Device>,
    selected: Option<String>,
    route: Route,
    outputs: Vec<Output>,
    output_error: Option<String>,
    playback: Option<(String, bool)>,
    device_error: Option<String>,
    decoder: Option<Arc<Decoder>>,
    loading: Option<String>,
    engine_error: Option<String>,
    speaker: Speaker,
    candidate: bool,
    speaking: bool,
    ended: Option<Instant>,
    anchor: Option<(Instant, QuestionFrame)>,
    early: Option<super::hybrid::Early>,
    preview: String,
    feedback: Option<String>,
    local_only: bool,
    question_busy: bool,
    pub language: &'static str,
    phase: Phase,
    peak: u16,
    mode: Mode,
    pending: Option<Mode>,
    continuous: bool,
    // Separately opted-in; changing this policy discards buffered audio.
    new_question_priority: bool,
    barge_in: bool,
    overlap: Option<Overlap>,
    resume_at: Instant,
    finish: Arc<AtomicBool>,
}

impl Default for Input {
    fn default() -> Self {
        Self {
            scanned: false,
            refreshing: false,
            devices: Vec::new(),
            selected: None,
            route: Route::default(),
            outputs: Vec::new(),
            output_error: None,
            playback: None,
            device_error: None,
            decoder: None,
            loading: None,
            engine_error: None,
            speaker: Speaker::default(),
            candidate: false,
            speaking: false,
            ended: None,
            anchor: None,
            early: None,
            preview: String::new(),
            feedback: None,
            local_only: false,
            question_busy: false,
            language: "zh-CN",
            phase: Phase::Preparing,
            peak: 0,
            mode: Mode::Question,
            pending: None,
            continuous: false,
            new_question_priority: false,
            barge_in: false,
            overlap: None,
            resume_at: Instant::now(),
            finish: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl Input {
    fn device(&self) -> Option<&Device> {
        self.devices
            .iter()
            .find(|d| self.selected.as_ref().map_or(d.default, |s| *s == d.id))
    }

    fn device_warning(&self) -> Option<&str> {
        if let Some(error) = &self.device_error {
            Some(error)
        } else if self
            .device()
            .is_some_and(|d| d.muted == Some(true) || d.volume == Some(0.0))
        {
            Some("麦克风已静音或音量为零，请在 Windows 中调整后刷新。")
        } else if self.device().is_none() && !self.refreshing && self.scanned {
            Some("找不到麦克风，请连接设备后刷新或切换输入。")
        } else {
            None
        }
    }

    pub fn status(&self) -> &'static str {
        match self.phase {
            Phase::Preparing => "正在打开麦克风…",
            Phase::Recording if self.mode == Mode::Test => "测试音量中",
            Phase::Recording if self.mode == Mode::Enroll => "正在录入声纹",
            Phase::Recording => "正在聆听",
            Phase::Recognizing if self.speaker.enabled() && !self.speaking => "正在核对声纹…",
            Phase::Recognizing => "正在本机转写…",
        }
    }

    pub(super) fn has_speech(&self) -> bool {
        self.speaking || self.pending.is_some()
    }

    pub(super) fn continuous(&self) -> bool {
        self.continuous
    }

    pub(super) fn can_transcribe(&self) -> bool {
        self.decoder.is_some() && !self.speaker.blocked()
    }

    pub(super) fn mic_status(&self) -> &'static str {
        if self.loading.is_some() || self.refreshing {
            "正在准备"
        } else if self.decoder.is_none() {
            "安装或修复转写"
        } else if self.speaker.blocked() {
            "请检查声纹"
        } else if self.device_warning().is_some() || self.device().is_none() {
            "请检查设备"
        } else if self.continuous {
            "连续语音已开启"
        } else {
            "已就绪"
        }
    }

    fn job(&self, mode: Mode) -> Result<Job> {
        Ok(match mode {
            Mode::Test => Job::Test,
            Mode::Enroll => Job::Enroll(
                self.speaker
                    .extractor
                    .clone()
                    .context("请先安装声纹模型。")?,
            ),
            Mode::Continuous | Mode::Question => Job::Transcribe(
                self.decoder
                    .clone()
                    .context("SenseVoice 尚未就绪，请查看「设置 → 语音输入」。")?,
                self.speaker.gate()?,
                self.route.clone(),
            ),
        })
    }

    fn reset_preview(&mut self) {
        self.preview.clear();
        self.ended = None;
        self.anchor = None;
        self.overlap = None;
        self.early = None;
        self.speaking = false;
        self.candidate = false;
    }

    fn overlap_ready(&self) -> bool {
        self.barge_in
            && self.continuous
            && self.ready()
            && self.speaker.enabled()
            && !self.speaker.blocked()
            && self.route == Route::Default
            && !self.local_only
    }

    fn ready(&self) -> bool {
        self.continuous
            && self.scanned
            && !self.refreshing
            && self.can_transcribe()
            && self
                .device()
                .is_some_and(|d| d.muted != Some(true) && d.volume != Some(0.0))
    }

    fn meter(&self, ui: &mut egui::Ui, width: f32) {
        if matches!(self.phase, Phase::Recording) {
            let level = ((db(self.peak) + 60.0) / 60.0).clamp(0., 1.);
            ui.add(
                egui::ProgressBar::new(level)
                    .desired_width(width)
                    .desired_height(6.)
                    .fill(ACCENT),
            );
        }
    }
}

impl App {
    pub(super) fn manual_input_active(&self) -> bool {
        self.input.mode != Mode::Continuous && self.listening_cancel.is_some()
    }

    pub(super) fn begin_request(&mut self) {
        self.mood = Mood::Thinking;
        // A question started while the model is busy stays local even if
        // the connection recovers during the pause at the end of the sentence.
        self.input.question_busy |= self.input.has_speech() || self.input.candidate;
    }

    pub(super) fn end_request(&mut self) {
        self.mood = if self.speaking_cancel.is_some() {
            Mood::Speaking
        } else if self.manual_input_active() {
            Mood::Listening
        } else {
            Mood::Idle
        };
    }

    pub(super) fn voice_active(&self) -> bool {
        self.listening_cancel
            .as_ref()
            .is_some_and(|cancel| !cancel.load(Ordering::Relaxed))
    }

    // Keep the worker until Done, even when transcription is already queued.
    // Its cancellation token stays attached to that utterance until discarded.
    pub(super) fn cancel_input(&mut self) {
        self.input.pending = None;
        self.input.reset_preview();
        if let Some(cancel) = &self.listening_cancel {
            cancel.store(true, Ordering::Relaxed);
        }
    }

    // Changing the input source or model must not redirect a running session.
    pub(super) fn stop_voice_input(&mut self) {
        self.input.continuous = false;
        self.input.barge_in = false;
        self.cancel_input();
    }

    fn load_engine(&mut self, context: &egui::Context, install: bool) {
        if self.input.loading.is_some() {
            return;
        }
        self.input.decoder = None;
        self.input.engine_error = None;
        self.input.loading = Some(
            if install {
                "正在准备安装…"
            } else {
                "正在加载本地模型…"
            }
            .into(),
        );
        let language = self.input.language;
        let tx = self.tx.clone();
        let context = context.clone();
        thread::spawn(move || {
            let send = |event| {
                let _ = tx.send(Event::Input(event));
                context.request_repaint();
            };
            let result = (|| {
                if install {
                    sensevoice::install(|s| send(InputEvent::InstallProgress(s)))?;
                }
                sensevoice::load(language)
            })();
            send(InputEvent::Engine(result));
        });
    }

    // Losing an online session revokes forwarding immediately. Finish the
    // in-flight utterance locally, even if it was a push-to-talk question.
    pub(super) fn finish_voice_locally(&mut self) {
        self.input.continuous = false;
        self.input.barge_in = false;
        self.input.anchor = None;
        if self.listening_worker.is_some() || self.input.pending.is_some() {
            self.input.local_only = true;
        }
    }

    pub(super) fn clear_transcript(&mut self) {
        self.cancel_input();
        self.input.feedback = None;
    }

    fn voice_question_busy(&self) -> bool {
        self.input.question_busy || self.mood == Mood::Thinking || self.pending_answer.is_some()
    }

    pub(super) fn discard_voice_anchor(&mut self) {
        self.input.anchor = None;
    }

    fn remember_voice_anchor(&mut self, ended: Instant) {
        if !self.voice_active()
            || self.input.local_only
            || (!self.auto_attach && self.watch.live.is_none())
            || self.watch.bailian()
            || !matches!(self.input.mode, Mode::Question | Mode::Continuous)
        {
            self.input.anchor = None;
            return;
        }
        let frame = self.session.as_ref().and_then(|session| {
            let frame = session.question_frame()?;
            let at = frame.video.time;
            let skew = at
                .saturating_duration_since(ended)
                .max(ended.saturating_duration_since(at));
            (skew <= VOICE_FRAME_SKEW && session.question_guard()(frame.stamp())).then_some(frame)
        });
        // Keep only one candidate per utterance, preferring the earliest usable
        // pause image. A later syllable changes the timestamp and replaces it.
        if self
            .input
            .anchor
            .as_ref()
            .is_none_or(|(at, _)| *at != ended)
        {
            self.input.anchor = frame.map(|frame| (ended, frame));
        }
    }

    fn accept_transcript(&mut self, context: &egui::Context, text: String, ended: Option<Instant>) {
        use azeroth_companion::orders::{GameRequest, Order};

        let local = self.input.local_only;
        let mut busy = self.voice_question_busy();
        let request = self
            .game_request(&text)
            .filter(|r| !local || *r == GameRequest::Command(Order::Stop));
        // Only final, already accepted speech can take over an existing Q&A.
        // This changes no mic permission or game-control classification; a
        // revoked local-only utterance cannot restart the remote request.
        let replace = request.is_none()
            && !local
            && (busy || self.watch.responding())
            && self.input.mode == Mode::Continuous
            && self.input.continuous
            && self.input.new_question_priority
            && (self.pending_answer.is_some() || self.watch.responding());
        if replace {
            self.cancel_agent_answer();
            self.interrupt_agent();
            self.input.question_busy = false;
            busy = self.voice_question_busy();
        }
        let label = if replace && !busy {
            "你 · 语音 · 改口"
        } else if request.is_none() && local {
            "你 · 语音 · 仅本机"
        } else if request.is_none() && busy {
            "你 · 语音 · 模型忙，未发送"
        } else {
            "你 · 语音"
        };
        self.caption(label, text.clone());
        self.input.feedback = None;
        if let Some(request) = request {
            self.game_command(context, &text, request);
        } else if !local && !busy {
            let early = self.input.early.take();
            let anchor = self
                .input
                .anchor
                .take()
                .filter(|(at, _)| Some(*at) == ended)
                .map(|(_, frame)| frame);
            self.send_question(context, text, None, early, true, ended, anchor);
        } else {
            self.control.forget_click();
            // An unsent transcript is neither feedback nor evidence of silence.
            self.suspend_chat_feedback();
        }
    }

    fn can_overlap(&self) -> bool {
        self.input.overlap_ready() && !self.control.enabled() && !self.narrator.previewing
    }

    pub(super) fn poll_voice(&mut self, context: &egui::Context) {
        if self.mood == Mood::Speaking && self.can_overlap() && self.speaking_cancel.is_some() {
            self.input.resume_at = Instant::now() + ECHO_TAIL;
            if self.listening_worker.is_none() {
                self.begin_recording(context, Mode::Continuous);
            } else if self
                .input
                .overlap
                .is_none_or(|o| o.speech_id != self.speech_id)
            {
                // A pre-playback worker cannot become an overlapping capture.
                self.cancel_input();
            }
            return;
        }
        if matches!(self.mood, Mood::Speaking | Mood::Listening) {
            if self.input.mode == Mode::Continuous {
                self.cancel_input();
            }
            if self.mood == Mood::Speaking {
                self.input.resume_at = Instant::now() + ECHO_TAIL;
            }
            return;
        }
        if self.listening_worker.is_some() {
            return;
        }
        if let Some(mode) = self.input.pending.take() {
            self.begin_recording(context, mode);
        } else if self.input.ready() {
            let delay = self
                .input
                .resume_at
                .saturating_duration_since(Instant::now());
            if delay.is_zero() {
                self.begin_recording(context, Mode::Continuous);
            } else {
                context.request_repaint_after(delay);
            }
        }
    }

    pub(super) fn refresh_inputs(&mut self, context: &egui::Context) {
        if self.input.refreshing {
            return;
        }
        self.cancel_input();
        if !self.input.scanned {
            self.restore_speaker(context);
        }
        self.input.scanned = true;
        self.input.refreshing = true;
        if self.input.decoder.is_none() {
            self.load_engine(context, false);
        }
        let context = context.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let _ = tx.send(Event::Input(InputEvent::Devices(microphone::devices())));
            context.request_repaint();
            let _ = tx.send(Event::Input(InputEvent::Outputs(
                playback_reference::outputs(),
            )));
            context.request_repaint();
            let _ = tx.send(Event::Voices(system_voice::voices()));
            context.request_repaint();
        });
    }

    pub(super) fn start_input(&mut self, context: &egui::Context, test: bool) {
        self.start_manual(context, if test { Mode::Test } else { Mode::Question });
    }

    fn start_manual(&mut self, context: &egui::Context, mode: Mode) {
        if self.manual_input_active() || self.input.pending.is_some() {
            return;
        }
        if let Err(error) = self.input.job(mode) {
            self.notice = error.to_string();
            return;
        }
        // Keep the action shown on the button even if the previous request
        // completes while the old microphone worker is shutting down.
        self.input.question_busy = mode == Mode::Question
            && (self.mood == Mood::Thinking || self.pending_answer.is_some());
        if self.input.question_busy && !self.control.enabled() {
            self.input.local_only = true;
        }
        self.stop_speech();
        if self.listening_worker.is_some() {
            // Restart with fresh audio. Never promote buffered ambient speech
            // into a one-shot question or a microphone test.
            self.cancel_input();
            self.input.pending = Some(mode);
            return;
        }
        self.begin_recording(context, mode);
    }

    fn begin_recording(&mut self, context: &egui::Context, mode: Mode) {
        let job = match self.input.job(mode) {
            Ok(job) => job,
            Err(error) => {
                self.notice = error.to_string();
                return;
            }
        };
        if mode == Mode::Question {
            self.interrupt_agent();
        }
        self.input.phase = Phase::Preparing;
        self.input.playback = None;
        self.input.reset_preview();
        self.input.mode = mode;
        if mode == Mode::Continuous && self.mood == Mood::Speaking && self.can_overlap() {
            self.input.overlap = Some(Overlap {
                speech_id: self.speech_id,
                reference_seen: false,
            });
        }
        self.input.question_busy = mode == Mode::Question
            && (self.input.question_busy
                || self.mood == Mood::Thinking
                || self.pending_answer.is_some());
        self.input.peak = 0;
        if mode != Mode::Continuous {
            self.input.feedback = None;
            if self.mood != Mood::Thinking {
                self.mood = Mood::Listening;
                self.notice = self.input.status().into();
            }
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.listening_cancel = Some(cancel.clone());
        let finish = Arc::new(AtomicBool::new(false));
        self.input.finish = finish.clone();
        let context = context.clone();
        let tx = self.tx.clone();
        let id = self.input.selected.clone();
        let control_enabled =
            self.control.enabled() && !self.input.local_only && self.input.overlap.is_none();
        self.listening_worker = Some(thread::spawn(move || {
            let send = |event| {
                let _ = tx.send(Event::Input(event));
                context.request_repaint();
            };
            // Resolve the default on each use. Pin that endpoint until the
            // end of the utterance so a USB hotplug cannot redirect capture.
            let result = microphone::devices().and_then(|devices| {
                let selected = devices
                    .iter()
                    .find(|d| id.as_ref().map_or(d.default, |s| *s == d.id))
                    .map(|d| d.id.clone());
                send(InputEvent::Devices(Ok(devices)));
                let Some(selected) = selected else {
                    anyhow::bail!("找不到所选的麦克风，请检查设备连接，刷新后重新选择。");
                };
                record(
                    Some(&selected),
                    job,
                    control_enabled,
                    &cancel,
                    &finish,
                    send,
                )
            });
            send(InputEvent::Done(result));
        }));
    }

    pub(super) fn input_event(&mut self, context: &egui::Context, event: InputEvent) {
        match event {
            InputEvent::Outputs(result) => {
                self.input.outputs.clear();
                self.input.output_error = None;
                match result {
                    Ok(outputs) => self.input.outputs = outputs,
                    Err(error) => self.input.output_error = Some(error.to_string()),
                }
            }
            InputEvent::Playback(name, signal) => {
                if self.voice_active()
                    && matches!(self.input.mode, Mode::Continuous | Mode::Question)
                {
                    self.input.playback = Some((name, signal));
                    if signal && let Some(overlap) = &mut self.input.overlap {
                        overlap.reference_seen = true;
                    }
                }
            }
            InputEvent::Devices(result) => {
                self.input.refreshing = false;
                self.input.devices.clear();
                self.input.device_error = None;
                match result {
                    Ok(devices) => self.input.devices = devices,
                    Err(error) => self.input.device_error = Some(error.to_string()),
                }
            }
            InputEvent::Engine(result) => {
                self.input.loading = None;
                match result {
                    Ok(decoder) => {
                        self.input.decoder = Some(decoder);
                        self.input.engine_error = None;
                    }
                    Err(error) => self.input.engine_error = Some(error.to_string()),
                }
            }
            InputEvent::InstallProgress(message) => self.input.loading = Some(message),
            InputEvent::SpeakerProgress(message) => self.input.speaker.progress = Some(message),
            InputEvent::SpeakerEngine(result) => {
                self.input.speaker.progress = None;
                match result {
                    Ok(extractor) => self.input.speaker.extractor = Some(extractor),
                    Err(error) => self.input.speaker.model_error = Some(error.to_string()),
                }
            }
            InputEvent::Enrolling(count) => {
                if self.voice_active() && self.input.mode == Mode::Enroll {
                    self.input.speaker.recorded = count;
                }
            }
            InputEvent::Candidate => {
                if self.voice_active() {
                    // Track consent from the onset, without letting ambient
                    // voices interrupt narration or trigger conversation.
                    self.input.candidate = true;
                    self.input.question_busy |=
                        self.mood == Mood::Thinking || self.pending_answer.is_some();
                }
            }
            InputEvent::SpeechStarted => {
                if self.voice_active() {
                    self.input.speaking = true;
                    self.input.question_busy |= self.mood == Mood::Thinking;
                }
            }
            InputEvent::VoiceAnchor(at) => self.remember_voice_anchor(at),
            InputEvent::SpeechEnded(ended) => {
                if self.voice_active() {
                    self.input.ended = Some(ended);
                    self.remember_voice_anchor(ended);
                }
            }
            InputEvent::Paused(at, text) => {
                if self.voice_active()
                    && !self.input.local_only
                    && !self.voice_question_busy()
                    && matches!(self.input.mode, Mode::Question | Mode::Continuous)
                {
                    self.input.early = super::hybrid::Early::begin(self, at, text);
                }
            }
            InputEvent::Preview(text) => {
                if self.voice_active() {
                    self.input.preview = text;
                }
            }
            InputEvent::Progress(phase, peak) => {
                if !self.voice_active() {
                    return;
                }
                if self.input.mode != Mode::Continuous
                    && !self.input.question_busy
                    && !matches!(
                        (self.input.phase, phase),
                        (Phase::Recording, Phase::Recording)
                    )
                {
                    self.notice = match phase {
                        Phase::Recording if self.input.mode == Mode::Test => {
                            "请对着麦克风说话。只测 3 秒音量，不转写、不发送。".into()
                        }
                        Phase::Recording if self.input.mode == Mode::Enroll => {
                            "请读出提示语。仅在本机录入声纹，不转写、不发送。".into()
                        }
                        Phase::Recording => {
                            "现在请说话。停顿约一秒或点「说完了」结束本次转写。".into()
                        }
                        _ => "麦克风已关闭，正在本机转写…".into(),
                    };
                }
                self.input.phase = phase;
                self.input.peak = peak;
            }
            InputEvent::Done(result) => {
                let cancelled = self
                    .listening_cancel
                    .take()
                    .is_none_or(|c| c.load(Ordering::Relaxed));
                join_voice(&mut self.listening_worker);
                let automatic = self.input.mode == Mode::Continuous;
                let overlap = self.input.overlap.take();
                let ended = self.input.ended.take();
                let anchor = self
                    .input
                    .anchor
                    .take()
                    .filter(|(at, _)| Some(*at) == ended);
                let early = self.input.early.take().filter(|e| Some(e.ended) == ended);
                if self.mood == Mood::Listening {
                    self.mood = Mood::Idle;
                }
                self.input.reset_preview();
                if cancelled
                    || (self.mood == Mood::Speaking && overlap.is_none())
                    || (automatic && !self.input.continuous && !self.input.local_only)
                {
                    if self.input.pending.is_none() {
                        self.input.local_only = false;
                    }
                    return;
                }
                if let Some(overlap) = overlap {
                    if !self.can_overlap() || overlap.speech_id != self.speech_id {
                        self.input.local_only = false;
                        return;
                    }
                    // Overlapping capture always uses the enrolled speaker gate
                    // and the default render echo filter. Only the FINAL question
                    // may cancel playback; no recognized game commands in this path.
                    if let Ok(Outcome::Question(text)) = &result {
                        if !overlap.reference_seen
                            || ended.is_none()
                            || text.trim().is_empty()
                            || self.game_request(text).is_some()
                        {
                            self.input.feedback =
                                Some("播报期语音未确认或属于游戏指令，未发送。".into());
                            return;
                        }
                        self.cancel_agent_answer();
                        self.interrupt_agent();
                        self.stop_speech();
                        self.input.question_busy = false;
                    } else if result
                        .as_ref()
                        .err()
                        .is_some_and(|e| !e.is::<voice::UnclearSpeech>())
                    {
                        self.stop_voice_input();
                        self.notice =
                            "播报期间的回声过滤或转写不可用，连续语音已暂停，请检查设置后重启。"
                                .into();
                        return;
                    }
                }
                if !automatic && !self.input.question_busy {
                    self.notice = "本机转写已完成。".into();
                }
                match result {
                    Ok(Outcome::Test(meter)) => self.notice = meter.report(),
                    Ok(Outcome::Enrolled(embedding)) if self.input.mode == Mode::Enroll => {
                        self.notice = match self.input.speaker.save_enrollment(embedding) {
                            Ok(()) => {
                                "已录入声纹，连续语音和单次提问都已开启「只听我的声音」。".into()
                            }
                            Err(error) => error.to_string(),
                        };
                    }
                    Ok(Outcome::Filtered) => {
                        if !automatic {
                            self.input.feedback =
                                Some("声音过短或与声纹不符，未发送。请靠近麦克风再说一次。".into());
                        }
                    }
                    Ok(Outcome::Question(text)) if !text.trim().is_empty() => {
                        if let Some(ended) = ended {
                            self.voice_timing
                                .transcript
                                .record_between(ended, Instant::now());
                        }
                        self.input.early = early;
                        self.input.anchor = anchor;
                        self.accept_transcript(context, text, ended);
                        self.input.early = None;
                        self.input.anchor = None;
                    }
                    Err(error) if error.is::<playback_reference::OutputChanged>() && automatic => {
                        // Rearm on the new default endpoint with a fresh echo filter.
                        self.input.feedback = None;
                    }
                    Err(error) if error.is::<voice::UnclearSpeech>() => {
                        // A quiet room is normal. Keep a concise mic hint without
                        // overwriting model errors or spamming the chat on silence.
                        if automatic && !matches!(self.input.phase, Phase::Recognizing) {
                            self.input.feedback.get_or_insert_with(|| {
                                "未听清，可在「设置 → 语音输入」测试麦克风。".into()
                            });
                        } else {
                            self.input.feedback = Some(format!("没听清 · {error}"));
                        }
                    }
                    Ok(_) => self.input.feedback = Some("没有识别出文字，请重说一次。".into()),
                    Err(error) => {
                        self.input.feedback = Some(error.to_string());
                        if automatic {
                            self.stop_voice_input();
                            self.notice = format!("连续语音已关闭，请排查后重新开启。{error}");
                        }
                    }
                }
                self.input.local_only = false;
                if !automatic && let Some(message) = &self.input.feedback {
                    self.notice = message.clone();
                }
            }
        }
    }

    pub(super) fn finish_button(&self, ui: &mut egui::Ui) {
        if matches!(self.input.phase, Phase::Recording)
            && self.input.mode == Mode::Question
            && ui.button("说完了").clicked()
        {
            self.input.finish.store(true, Ordering::Relaxed);
        }
    }

    pub(super) fn listening_action(&mut self, ui: &mut egui::Ui) {
        if !self.manual_input_active()
            && self.input.pending.is_none()
            && ui
                .toggle_value(&mut self.input.continuous, "连续语音")
                .on_hover_text(CONTINUOUS_HINT)
                .changed()
        {
            if !self.input.continuous {
                self.input.barge_in = false;
            }
            self.clear_transcript();
        }
    }

    pub(super) fn transcript_preview(&self, ui: &mut egui::Ui) {
        let input = &self.input;
        let manual = self.manual_input_active();
        let active = self.voice_active();
        let warning = input.device_warning();
        if !manual
            && !input.continuous
            && input.feedback.is_none()
            && input.engine_error.is_none()
            && warning.is_none()
        {
            return;
        }
        ui.horizontal(|ui| {
            if manual && matches!(input.mode, Mode::Test | Mode::Enroll) {
                ui.colored_label(ACCENT, input.status());
                input.meter(ui, 80.);
                ui.colored_label(
                    MUTED,
                    if input.mode == Mode::Test {
                        "仅测试音量"
                    } else {
                        "仅录入声纹"
                    },
                );
                return;
            }
            if active {
                if manual {
                    ui.colored_label(ACCENT, input.status());
                }
                input.meter(ui, 48.);
            } else if input.continuous {
                let status = if self.mood == Mood::Speaking {
                    if self.can_overlap() {
                        "播报中，准备收音"
                    } else {
                        "播报中，暂停收音"
                    }
                } else if input.speaker.blocked() {
                    "声纹未就绪，已暂停"
                } else if input.loading.is_some() {
                    "正在准备语音"
                } else {
                    "暂停聆听"
                };
                ui.colored_label(MUTED, status);
            }
            if input.continuous && active && !manual {
                let (color, label) = if input.overlap.is_some() {
                    (ACCENT, "播报中 · 核对插话")
                } else if self.control.enabled() && !input.local_only {
                    if self.voice_question_busy() {
                        (ACCENT, "接收指令 · 问答忙")
                    } else {
                        (ACCENT, "指令优先")
                    }
                } else if self.voice_question_busy() {
                    if input.new_question_priority {
                        (ACCENT, "新问题优先")
                    } else {
                        (MUTED, "模型忙，仅本机转写")
                    }
                } else if !self.has_model() && !self.hybrid.ready() && self.watch.live.is_none() {
                    (MUTED, "未接入模型，本地问答")
                } else {
                    (ACCENT, "自动提问")
                };
                ui.colored_label(color, label)
                    .on_hover_text(CONTINUOUS_HINT);
            }
            if !input.preview.is_empty() {
                // Keep the most recent words in view while the utterance grows.
                let n = (ui.available_width() / 14.) as usize;
                let text = &input.preview;
                let tail = text
                    .char_indices()
                    .rev()
                    .nth(n.saturating_sub(2))
                    .map(|(i, c)| &text[i + c.len_utf8()..]);
                let label = tail.map_or_else(|| text.clone(), |s| format!("…{s}"));
                ui.add(
                    egui::Label::new(label)
                        .truncate()
                        .show_tooltip_when_elided(false),
                )
                .on_hover_text(text);
            } else {
                let message = if input.speaking {
                    Some("正在转写…")
                } else if input.speaker.blocked() {
                    Some("请查看「设置 → 语音输入」")
                } else if input.engine_error.is_some() {
                    Some("请在「设置 → 语音输入」修复本地转写")
                } else {
                    warning
                        .or(input.feedback.as_deref())
                        .or_else(|| input.speaker.enabled().then_some("只听我的声音"))
                };
                if let Some(message) = message {
                    ui.add(egui::Label::new(egui::RichText::new(message).color(MUTED)).truncate());
                }
            }
        });
    }

    pub(super) fn input_controls(&mut self, ui: &mut egui::Ui) {
        let manual = self.manual_input_active() || self.input.pending.is_some();
        let input = &mut self.input;
        let selected = match (input.device(), input.selected.is_none()) {
            (Some(d), true) => format!("默认 · {}", d.name),
            (Some(d), false) => d.name.clone(),
            (None, false) => "所选麦克风已断开".into(),
            (None, _) if input.refreshing => "检测麦克风…".into(),
            _ => "未找到默认输入".into(),
        };
        let mut refresh = false;
        let mut test = false;
        let previous_device = input.selected.clone();
        let previous_language = input.language;
        ui.add_enabled_ui(!manual && input.loading.is_none(), |ui| {
            ui.horizontal(|ui| {
                ui.colored_label(MUTED, "输入设备");
                let width = (ui.available_width() - 155.).clamp(170., 360.);
                ui.allocate_ui(egui::vec2(width, 30.), |ui| {
                    ui.set_width(width);
                    egui::ComboBox::from_id_salt("microphone")
                        .width(width)
                        .truncate()
                        .selected_text(&selected)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut input.selected, None, "跟随 Windows 默认输入");
                            for dev in &input.devices {
                                ui.selectable_value(
                                    &mut input.selected,
                                    Some(dev.id.clone()),
                                    &dev.name,
                                );
                            }
                        })
                        .response
                        .on_hover_text(&selected);
                });
                refresh = ui
                    .add_enabled(!input.refreshing, egui::Button::new("刷新"))
                    .clicked();
                test = ui
                    .button("测试 3 秒")
                    .on_hover_text("仅在本地检测麦克风音量，不转写或发送")
                    .clicked();
            });
            ui.horizontal(|ui| {
                ui.colored_label(MUTED, "识别语言");
                ui.selectable_value(&mut input.language, "zh-CN", "中文");
                ui.selectable_value(&mut input.language, "en-US", "英语");
            });
        });
        if let Some(text) = input.device_warning() {
            ui.colored_label(ACCENT, text);
        }
        let changed_language = previous_language != input.language;
        if previous_device != input.selected || changed_language {
            self.stop_voice_input();
            self.input.feedback = None;
            if changed_language {
                self.load_engine(ui.ctx(), false);
            }
        }
        if refresh {
            self.refresh_inputs(ui.ctx());
        }
        if test {
            self.start_input(ui.ctx(), true);
        }
        if manual || self.voice_active() {
            ui.horizontal_wrapped(|ui| {
                if self.voice_active() {
                    ui.colored_label(ACCENT, self.input.status());
                    self.input.meter(ui, 134.);
                }
                if manual {
                    let mode = self.input.pending.unwrap_or(self.input.mode);
                    if ui
                        .button(match mode {
                            Mode::Test => "取消测试",
                            Mode::Enroll => "取消录入",
                            _ => "取消聆听",
                        })
                        .clicked()
                    {
                        self.cancel_input();
                        self.notice = match mode {
                            Mode::Test => "已取消麦克风测试。",
                            Mode::Enroll => "已取消录入，声纹未改变。",
                            _ => "已取消聆听，未发送问题。",
                        }
                        .into();
                    }
                }
            });
        }
        ui.separator();
        self.speaker_controls(ui, manual);
        ui.separator();
        self.playback_controls(ui, manual);
        ui.separator();
        ui.add_enabled_ui(!manual, |ui| {
            if ui
                .checkbox(&mut self.input.continuous, "连续语音")
                .changed()
            {
                if !self.input.continuous { self.input.barge_in = false; }
                self.clear_transcript();
            }
            ui.colored_label(MUTED, CONTINUOUS_HINT);
            if ui
                .add_enabled(self.input.continuous, egui::Checkbox::new(
                    &mut self.input.new_question_priority,
                    "连续语音：新问题优先",
                ))
                .changed()
            {
                self.clear_transcript();
            }
            ui.colored_label(MUTED, "开启后，确认转写的新问题可以中断尚未回答的问题；不会根据预览或未确认声音打断。");
            let overlap_available = self.input.continuous && self.input.speaker.enabled()
                && !self.input.speaker.blocked() && self.input.route == Route::Default;
            if ui.add_enabled(overlap_available, egui::Checkbox::new(&mut self.input.barge_in, "播报时允许插话（实验）")).changed() {
                self.clear_transcript();
            }
            ui.colored_label(MUTED, "仅在启用声纹和默认播放设备回声过滤时可用。最终通过本机声纹与转写核对的问句才中断播报；播报期间不处理游戏指令。默认关闭，试听不收音。");
        });
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.colored_label(MUTED, "本地转写");
            ui.label("SenseVoice");
            if let Some(progress) = &self.input.loading {
                ui.spinner();
                ui.colored_label(MUTED, progress);
            } else if self.input.engine_error.is_some() {
                if ui
                    .button("安装或修复 · 228 MiB")
                    .on_hover_text("从 Hugging Face 下载并校验本地识别模型。不会上传音频。")
                    .clicked()
                {
                    self.load_engine(ui.ctx(), true);
                }
            } else if self.input.decoder.is_some() {
                ui.colored_label(MUTED, "已就绪");
            }
        });
        if let Some(error) = &self.input.engine_error {
            ui.colored_label(ACCENT, error);
        }
    }

    fn playback_controls(&mut self, ui: &mut egui::Ui, manual: bool) {
        let input = &mut self.input;
        let before = input.route.clone();
        ui.add_enabled_ui(!manual, |ui| {
            ui.horizontal_wrapped(|ui| {
                let mut enabled = input.route != Route::Off;
                if ui.checkbox(&mut enabled, "过滤电脑播放声").changed() {
                    input.route = if enabled { Route::Default } else { Route::Off };
                }
                if enabled {
                    let selected = match &input.route {
                        Route::Device(id) => input
                            .outputs
                            .iter()
                            .find(|d| d.id == *id)
                            .map(|d| d.name.clone())
                            .unwrap_or_else(|| "所选设备不可用".into()),
                        _ => "跟随 Windows 默认播放设备".into(),
                    };
                    egui::ComboBox::from_id_salt("playback-reference")
                        .width(ui.available_width().clamp(160., 360.))
                        .truncate()
                        .selected_text(&selected)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut input.route,
                                Route::Default,
                                "跟随 Windows 默认播放设备",
                            );
                            for device in &input.outputs {
                                ui.selectable_value(
                                    &mut input.route,
                                    Route::Device(device.id.clone()),
                                    if device.default {
                                        format!("{}（默认）", device.name)
                                    } else {
                                        device.name.clone()
                                    },
                                );
                            }
                        })
                        .response
                        .on_hover_text(selected);
                }
            });
        });
        if input.route != Route::Off {
            if let Some(error) = &input.output_error {
                ui.colored_label(ACCENT, error);
            }
            if self.voice_active()
                && let Some((name, signal)) = &self.input.playback
            {
                let state = if *signal {
                    "已检测到播放声"
                } else {
                    "暂无播放信号"
                };
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(format!("{state} · {name}")).color(if *signal {
                            ACCENT
                        } else {
                            MUTED
                        }),
                    )
                    .truncate(),
                );
            }
            ui.colored_label(MUTED, "播放视频时若显示「暂无播放信号」，请选择视频实际使用的扬声器或耳机。播放声仅用于本机消回声，不保存或上传。");
        }
        if before != self.input.route {
            self.stop_voice_input();
            self.input.feedback = None;
            self.input.playback = None;
            self.notice = "已更新播放声过滤设置。需要自动提问时，请重新开启连续语音。".into();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A constant level now looks like a running fan. Give simulated speech
    // a syllable envelope while keeping its first and last windows voiced.
    pub(super) fn syllables(samples: usize) -> Vec<i16> {
        (0..samples)
            .map(|i| match (i / WINDOW) % 10 {
                2..=4 => 35,
                _ => 300,
            })
            .collect()
    }

    fn ready_microphone() -> App {
        let mut app = App::new();
        app.speech = false;
        app.models = super::super::providers::Models::new(false);
        app.input.scanned = true;
        app.input.decoder = Some(Arc::new(|_| Ok("测试".into())));
        app.input.devices.push(Device {
            id: "mock".into(),
            name: "模拟麦克风".into(),
            default: true,
            muted: Some(false),
            volume: Some(0.6),
        });
        app
    }

    pub(super) fn simulated_listener() -> App {
        let mut app = ready_microphone();
        app.input.continuous = true;
        app.input.mode = Mode::Continuous;
        app.listening_cancel = Some(Arc::new(AtomicBool::new(false)));
        app
    }

    fn click_continuous(app: &mut App) {
        let ctx = egui::Context::default();
        super::super::theme(&ctx);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(390., 140.));
        let draw = |app: &mut App, events| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        app.transcript_preview(ui);
                        ui.horizontal(|ui| app.listening_action(ui));
                    });
                },
            )
        };
        let _ = draw(app, vec![]);
        let output = draw(app, vec![]);
        let mut action = None;
        let mut automatic = false;
        for shape in output.shapes {
            if let egui::Shape::Text(text) = shape.shape {
                let bounds = text.galley.rect.translate(text.pos.to_vec2());
                assert!(screen.contains_rect(bounds));
                match text.galley.text() {
                    "连续语音" => action = Some(bounds.center()),
                    "自动提问" => automatic = true,
                    "测试 3 秒" | "识别语言" | "输入设备" => {
                        panic!("语音设置出现在对话页")
                    }
                    _ => (),
                }
            }
        }
        assert_eq!(
            automatic,
            app.input.continuous && app.voice_active() && app.has_model()
        );
        let pos = action.expect("continuous voice action");
        for pressed in [true, false] {
            let _ = draw(
                app,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        pressed,
                        button: egui::PointerButton::Primary,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        }
    }

    #[test]
    fn continuous_voice_defaults_off_and_one_click_starts_or_cancels_it() {
        let ctx = egui::Context::default();
        let mut app = ready_microphone();
        app.models = super::super::providers::Models::new(true);
        app.settings.endpoint = "http://127.0.0.1:1/v1".into();
        assert!(!app.input.continuous && !app.input.ready());
        app.poll_voice(&ctx);
        assert!(app.listening_worker.is_none() && !app.voice_active());
        click_continuous(&mut app);
        assert!(app.input.ready() && !app.busy());
        app.input.mode = Mode::Continuous;
        app.listening_cancel = Some(Arc::new(AtomicBool::new(false)));
        app.input.phase = Phase::Recording;
        app.input.preview = "这是一段很长的语音预览".repeat(10);
        click_continuous(&mut app);
        assert!(!app.input.continuous && !app.voice_active());
        assert!(app.input.preview.is_empty());
        app.input_event(
            &ctx,
            InputEvent::Done(Ok(Outcome::Question("迟到的问题".into()))),
        );
        assert!(app.captions.is_empty() && app.request_id == 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn voice_chat_without_capture_keeps_history_and_recovers_from_role_failure() -> Result<()>
    {
        use axum::{Json, Router, http::StatusCode, routing::post};
        use serde_json::{Value, json};
        let (model, questions) = mpsc::channel();
        let (role, lines) = mpsc::channel();
        let api = Router::new()
            .route(
                "/v1/responses",
                post(move |Json(body): Json<Value>| async move {
                    model.send(body).unwrap();
                    Json(json!({"output_text": "好，我记住青色的风筝了。"}))
                }),
            )
            .route(
                "/v1/audio/speech",
                post(move |Json(body): Json<Value>| async move {
                    role.send(body).unwrap();
                    // Abort before opening a real audio device. The text reply and
                    // the next turn must remain available if a role is offline.
                    (StatusCode::SERVICE_UNAVAILABLE, "private-service-error")
                }),
            );
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = socket.local_addr()?;
        let server = tokio::spawn(async move { axum::serve(socket, api).await.unwrap() });
        let ctx = egui::Context::default();
        let mut app = ready_microphone();
        app.speech = true;
        app.models = super::super::providers::Models::new(true);
        app.settings.endpoint = format!("http://{addr}/v1/responses");
        app.settings.model = "test".into();
        app.narrator.test_local_voice(addr.port());
        assert!(app.session.is_none() && app.auto_attach);
        for (mode, question) in [
            (Mode::Question, "风筝是青色的。"),
            (Mode::Continuous, "刚才是什么颜色？"),
        ] {
            app.input.mode = mode;
            app.input.continuous = mode == Mode::Continuous;
            app.listening_cancel = Some(Arc::new(AtomicBool::new(false)));
            app.input_event(&ctx, InputEvent::SpeechEnded(Instant::now()));
            app.input_event(
                &ctx,
                InputEvent::Done(Ok(Outcome::Question(question.into()))),
            );
            assert!(app.pending_answer.is_some());
            let started = Instant::now();
            while app.pending_answer.is_some() || app.speaking_cancel.is_some() {
                assert!(
                    started.elapsed() < Duration::from_secs(20),
                    "{}",
                    app.notice
                );
                app.poll(&ctx);
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let body = questions
                .try_recv()
                .with_context(|| format!("问答模型未收到问题 · {}", app.notice))?
                .to_string();
            assert!(body.contains(question) && !body.contains("input_image"));
            let speech = lines
                .try_recv()
                .with_context(|| format!("角色未收到回复 · {}", app.notice))?;
            assert_eq!(speech["input"], "好，我记住青色的风筝了。");
            assert_eq!(speech["voice"], "ganyu-normal");
            assert!(app.notice.contains("503") && !app.notice.contains("private-service-error"));
            assert_eq!(app.history.last().unwrap().question, question);
            if mode == Mode::Continuous {
                assert!(app.input.ready());
                assert!(body.contains("好，我记住青色的风筝了。"));
            }
        }
        server.abort();
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn questions_share_one_current_frame_and_respect_voice_and_image_settings() {
        use super::super::{Session, Settings, providers::Models, question_images::Frozen};
        use axum::{Json, Router, routing::post};
        use base64::{Engine, engine::general_purpose::STANDARD};
        use image::{RgbImage, Rgba, RgbaImage};
        use serde_json::{Value, json};

        // The first tile starts at (444,764). One-pixel vertical stripes let us
        // detect scaling the preview back up instead of using native pixels.
        let pixels = |channel: usize, hud: bool| {
            let mut color = Rgba([72, 72, 72, 255]);
            color[channel] = 255;
            let mut pixels = RgbaImage::from_pixel(1922, 1112, color);
            for y in 796..828 {
                for x in 476..492 {
                    let v = if x % 2 == 0 { 255 } else { 0 };
                    pixels.put_pixel(x, y, Rgba([v, v, v, 255]));
                }
            }
            if hud {
                for x in 518..638 {
                    for y in 809..819 {
                        pixels.put_pixel(x, y, Rgba([20, 180, 55, 255]));
                    }
                }
            }
            pixels
        };
        let window = |channel, hud| Session::synthetic_image(pixels(channel, hud), Duration::ZERO);
        let check_pair = |images: Vec<RgbImage>, channel: usize, focused: bool| {
            assert_eq!(images.len(), 2);
            let (view, detail) = (&images[0], &images[1]);
            let size = if focused { (640, 371) } else { (1280, 741) };
            assert_eq!(view.dimensions(), size);
            assert!(view.get_pixel(size.0 / 2, size.1 / 2)[channel] > 220);
            assert!(detail.get_pixel(40, 48)[1] > 220);
            assert!(detail.get_pixel(41, 48)[1] < 35);
            for x in [28, 52] {
                assert!(detail.get_pixel(x, 48)[channel] > 220);
            }
        };

        let (tx, rx) = mpsc::channel();
        let api = Router::new().route(
            "/v1/responses",
            post(move |Json(body): Json<Value>| async move {
                tx.send(body).unwrap();
                Json(json!({"output_text":"收到"}))
            }),
        );
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/v1/responses", socket.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(socket, api).await.unwrap() });
        let ctx = egui::Context::default();
        let listener = |age| {
            let mut app = ready_microphone();
            app.settings = Settings {
                endpoint: endpoint.clone(),
                model: "test".into(),
                key: String::new(),
            };
            app.models = Models::new(true);
            app.session = Some(Session::synthetic_video(age));
            assert!(app.auto_attach && app.snapshot.is_none() && app.watch.live.is_none());
            app
        };
        let question = "我在玩哪个角色？";
        let sent_images_for = |app: App, expected: &str| -> Vec<RgbImage> {
            let response = app.rx.recv_timeout(Duration::from_secs(12)).unwrap();
            let Event::Answer(_, _, Ok(_), sources) = response else {
                panic!("问答没有以单个成功的终态交付");
            };
            if expected.contains("阿拉希高地") {
                assert!(
                    sources
                        .iter()
                        .any(|s| s.game == azeroth_companion::model::GAME
                            && s.revision == azeroth_companion::model::REVISION)
                );
            }
            let body = rx.try_recv().unwrap();
            let content = body["input"][0]["content"].as_array().unwrap();
            assert!(content[0]["text"].as_str().unwrap().contains(expected));
            content[1..]
                .iter()
                .map(|part| {
                    assert_eq!(part["type"], "input_image");
                    let url = part["image_url"].as_str().unwrap();
                    let jpeg = STANDARD
                        .decode(url.strip_prefix("data:image/jpeg;base64,").unwrap())
                        .unwrap();
                    image::load_from_memory(&jpeg).unwrap().into_rgb8()
                })
                .collect()
        };
        let sent_images = |app| sent_images_for(app, question);
        for mode in [Mode::Question, Mode::Continuous] {
            let mut app = listener(Duration::ZERO);
            app.session = Some(window(0, true));
            if mode == Mode::Continuous {
                click_continuous(&mut app);
                assert!(app.input.ready());
            }
            app.input.mode = mode;
            app.listening_cancel = Some(Arc::new(AtomicBool::new(false)));
            let ended = Instant::now() - Duration::from_millis(50);
            app.input_event(&ctx, InputEvent::SpeechEnded(ended));
            app.input_event(
                &ctx,
                InputEvent::Done(Ok(Outcome::Question(question.into()))),
            );
            assert_eq!(app.pending_answer.as_ref().unwrap().voice_end, Some(ended));
            assert!(
                app.captions[0]
                    .0
                    .contains("语音 · 附图 #1 · 全景＋玩家框与地名")
            );
            check_pair(sent_images(app), 0, true);
        }
        // Keep the frame near the final syllable even when the game changes
        // during ASR. A new capture, later utterance, or revoked consent must
        // not reuse the previous candidate.
        for (replacement, later_end, revoke) in [
            (false, false, false),
            (true, false, false),
            (false, true, false),
            (false, false, true),
        ] {
            let mut app = listener(Duration::ZERO);
            app.session = Some(window(0, true));
            click_continuous(&mut app);
            app.input.mode = Mode::Continuous;
            app.listening_cancel = Some(Arc::new(AtomicBool::new(false)));
            let ended = Instant::now();
            app.input_event(&ctx, InputEvent::VoiceAnchor(ended));
            assert!(app.input.anchor.is_some());
            if replacement {
                app.session = Some(window(2, true));
            } else {
                app.session
                    .as_ref()
                    .unwrap()
                    .publish_synthetic_image(pixels(2, true));
            }
            if revoke {
                app.auto_attach = false;
                app.discard_voice_anchor();
            }
            // A later end timestamp cannot claim the old candidate.
            let final_end = if later_end { Instant::now() } else { ended };
            app.input_event(&ctx, InputEvent::SpeechEnded(final_end));
            app.input_event(
                &ctx,
                InputEvent::Done(Ok(Outcome::Question(question.into()))),
            );
            let images = sent_images(app);
            if revoke {
                assert!(images.is_empty());
            } else {
                check_pair(images, if replacement || later_end { 2 } else { 0 }, true);
            }
        }

        let mut app = listener(Duration::ZERO);
        app.session = Some(window(0, true));
        click_continuous(&mut app);
        app.input.mode = Mode::Continuous;
        app.listening_cancel = Some(Arc::new(AtomicBool::new(false)));
        let quest = "阿拉希高地有什么任务啊？";
        app.input_event(&ctx, InputEvent::Preview(quest.into()));
        assert!(app.captions.is_empty() && app.request_id == 0);
        app.input_event(&ctx, InputEvent::Done(Ok(Outcome::Question(quest.into()))));
        assert!(app.input.ready() && app.captions[0].0.contains("全景＋原图局部"));
        check_pair(sent_images_for(app, quest), 0, false);

        let mut app = listener(Duration::ZERO);
        app.auto_attach = false;
        app.accept_transcript(&ctx, question.into(), None);
        assert!(sent_images(app).is_empty());
        for (age, enabled) in [(0, false), (4, true)] {
            let mut app = listener(Duration::from_secs(age));
            app.auto_attach = enabled;
            app.ask(&ctx, question.into(), None);
            assert!(sent_images(app).is_empty());
        }
        let mut app = listener(Duration::ZERO);
        app.image_rejected(&anyhow::anyhow!("不支持图片输入"));
        app.ask(&ctx, question.into(), None);
        assert!(sent_images(app).is_empty());

        let mut app = listener(Duration::ZERO);
        app.ask(&ctx, question.into(), None);
        let tiny = sent_images(app);
        assert_eq!(tiny.len(), 1);
        assert_eq!(tiny[0].dimensions(), (1, 1));

        for hud in [true, false] {
            let mut app = listener(Duration::ZERO);
            app.session = Some(window(0, hud));
            app.ask(&ctx, question.into(), None);
            check_pair(sent_images(app), 0, hud);
        }

        // Both images must come from the approved blue frame, not the live red one.
        let mut app = listener(Duration::ZERO);
        app.session = Some(window(2, true));
        let session = app.session.as_ref().unwrap();
        let frame = session.question_frame().unwrap();
        let original = Arc::downgrade(&frame.original);
        let frozen = Frozen::new(frame, &app.options);
        session.publish_synthetic_image(pixels(0, true));
        assert!(original.upgrade().is_none());
        // Layout changes after preview must not alter the approved crops.
        app.options.player = [0., 0., 0.2, 0.2];
        app.ask(&ctx, question.into(), Some(frozen));
        assert!(app.captions[0].0.contains("预览附图 · 全景＋原图局部"));
        check_pair(sent_images(app), 2, false);

        // An attachment from a different capture must not leave the process,
        // even if its timestamps are close and the native dimensions match.
        let mut app = listener(Duration::ZERO);
        app.session = Some(window(0, true));
        let old = window(2, true).question_frame().unwrap();
        let frozen = Frozen::new(old, &app.options);
        app.ask(&ctx, question.into(), Some(frozen));
        let response = app.rx.recv_timeout(Duration::from_secs(12)).unwrap();
        assert!(
            matches!(response, Event::Answer(_, _, Err(ref e), _) if e.to_string().contains("画面已失效"))
        );
        assert!(rx.try_recv().is_err());
        server.abort();
    }

    #[test]
    fn only_armed_single_actions_and_stops_shorten_the_pause() -> Result<()> {
        for (armed, preview, quick) in [
            (true, "往前走。", true),
            (true, "停止操作！", true),
            (true, "跳一下", true),
            (true, "切换目标", true),
            (true, "与目标互动", true),
            (false, "往前走。", false),
            (true, "往前走吗？", false),
            (true, "去找尸体", false),
            (true, "往前走到路口再左转", false),
        ] {
            let (tx, rx) = mpsc::channel();
            let result = transcribe(
                &move |pcm| {
                    Ok(if pcm.len() <= 24 * WINDOW {
                        preview
                    } else {
                        "最终转写"
                    }
                    .into())
                },
                None,
                armed,
                &AtomicBool::new(false),
                &AtomicBool::new(false),
                &|e| tx.send(e).unwrap(),
                |push| {
                    assert!(push(&syllables(10 * WINDOW)));
                    assert!(push(&vec![0; 14 * WINDOW]));
                    while !matches!(
                        rx.recv_timeout(Duration::from_secs(2))?,
                        InputEvent::Paused(..)
                    ) {}
                    assert!(push(&vec![0; 15 * WINDOW]));
                    assert_eq!(push(&[0; WINDOW]), !quick, "{preview}");
                    if !quick {
                        assert!(!push(&vec![0; 20 * WINDOW]));
                    }
                    Ok(())
                },
            )?;
            assert!(matches!(result, Outcome::Question(text) if text == "最终转写"));
        }
        Ok(())
    }

    #[test]
    fn speech_after_a_command_preview_restores_the_full_pause() -> Result<()> {
        let (tx, rx) = mpsc::channel();
        let result = transcribe(
            &|pcm| {
                Ok(if pcm.len() <= 24 * WINDOW {
                    "往前走"
                } else {
                    "往前走到路口再左转"
                }
                .into())
            },
            None,
            true,
            &AtomicBool::new(false),
            &AtomicBool::new(false),
            &|e| tx.send(e).unwrap(),
            |push| {
                assert!(push(&syllables(10 * WINDOW)));
                assert!(push(&vec![0; 14 * WINDOW]));
                while !matches!(
                    rx.recv_timeout(Duration::from_secs(2))?,
                    InputEvent::Paused(..)
                ) {}
                assert!(push(&syllables(10 * WINDOW)));
                assert!(push(&vec![0; 30 * WINDOW]));
                assert!(!push(&vec![0; 20 * WINDOW]));
                Ok(())
            },
        )?;
        assert!(matches!(result, Outcome::Question(text) if text == "往前走到路口再左转"));
        Ok(())
    }

    #[test]
    fn a_pause_after_a_full_question_still_accepts_the_follow_up() {
        let (tx, rx) = mpsc::channel();
        let result = transcribe(
            &|pcm| {
                Ok(if pcm.len() <= 2 * RATE {
                    "我是什么职业？"
                } else {
                    "我是什么职业？请说明依据。"
                }
                .into())
            },
            None,
            true,
            &AtomicBool::new(false),
            &AtomicBool::new(false),
            &|e| tx.send(e).unwrap(),
            |push| {
                assert!(push(&syllables(RATE)));
                while !matches!(
                    rx.recv_timeout(Duration::from_secs(2)).unwrap(),
                    InputEvent::Preview(_)
                ) {}
                assert!(push(&vec![0; RATE * 4 / 5]));
                while !matches!(
                    rx.recv_timeout(Duration::from_secs(2)).unwrap(),
                    InputEvent::Paused(..)
                ) {}
                assert!(push(&syllables(RATE / 2)));
                assert!(!push(&vec![0; RATE]));
                Ok(())
            },
        )
        .unwrap();
        assert!(matches!(result,Outcome::Question(text) if text=="我是什么职业？请说明依据。"));
    }

    #[test]
    fn timing_starts_at_last_speech_not_when_recognition_finishes() {
        let (tx, rx) = mpsc::channel();
        let before = Instant::now();
        let result = transcribe(
            &|_| Ok("我几级".into()),
            None,
            false,
            &AtomicBool::new(false),
            &AtomicBool::new(false),
            &|event| tx.send(event).unwrap(),
            |push| {
                let mut packet = syllables(RATE / 5);
                packet.resize(RATE + RATE / 5, 0);
                assert!(!push(&packet));
                Ok(())
            },
        )
        .unwrap();
        assert!(matches!(result, Outcome::Question(_)));
        let at = rx
            .try_iter()
            .find_map(|e| {
                if let InputEvent::SpeechEnded(at) = e {
                    Some(at)
                } else {
                    None
                }
            })
            .unwrap();
        assert!(at + Duration::from_secs(1) >= before);
        assert!(at + Duration::from_secs(1) <= Instant::now());
    }

    #[test]
    fn incremental_audio_replaces_the_preview_and_only_commits_the_final_sentence() {
        let ctx = egui::Context::default();
        let mut app = simulated_listener();
        app.draft = "未发送的键盘草稿".into();
        let (tx, rx) = mpsc::channel();
        let outcome = transcribe(
            &|pcm| {
                Ok(match pcm.len() {
                    n if n == RATE / 2 => "向前走",
                    RATE => "向前走吗",
                    _ => "向前走吗？",
                }
                .into())
            },
            None,
            true,
            &AtomicBool::new(false),
            &AtomicBool::new(false),
            &|e| tx.send(e).unwrap(),
            |push| {
                for expected in ["向前走", "向前走吗"] {
                    assert!(push(&syllables(RATE / 2)));
                    loop {
                        let event = rx.recv_timeout(Duration::from_secs(2)).unwrap();
                        let preview = matches!(event, InputEvent::Preview(_));
                        app.input_event(&ctx, event);
                        if preview {
                            break;
                        }
                    }
                    assert_eq!(app.input.preview, expected);
                    assert!(app.captions.is_empty() && app.history.is_empty());
                    assert_eq!(app.request_id, 0);
                }
                assert!(!push(&vec![0; RATE]));
                Ok(())
            },
        );
        for e in rx.try_iter() {
            app.input_event(&ctx, e);
        }
        app.input_event(&ctx, InputEvent::Done(outcome));
        assert_eq!(app.captions.len(), 2);
        assert_eq!(app.captions[0].1, "向前走吗？");
        assert_eq!(app.captions[1].0, "溪灯 · 本地");
        assert_eq!(app.draft, "未发送的键盘草稿");
        assert!(app.input.preview.is_empty() && !app.input.has_speech());
    }

    #[test]
    fn a_failed_request_does_not_cancel_the_next_utterance_or_delete_either_caption() {
        let ctx = egui::Context::default();
        let mut app = simulated_listener();
        app.models = super::super::providers::Models::new(true);
        // Drop the original request and both retries before returning any data.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        app.settings = super::super::Settings::default();
        app.settings.endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            for _ in 0..3 {
                drop(listener.accept().unwrap());
            }
        });
        app.settings.model = "test".into();
        app.input_event(
            &ctx,
            InputEvent::Done(Ok(Outcome::Question("第一句".into()))),
        );
        assert_eq!(app.captions.len(), 1);
        assert!(app.mood == Mood::Thinking);
        app.listening_cancel = Some(Arc::new(AtomicBool::new(false)));
        app.listening_worker = Some(thread::spawn(|| {}));
        app.poll_voice(&ctx);
        assert!(app.voice_active());
        app.input_event(&ctx, InputEvent::SpeechStarted);
        app.input_event(&ctx, InputEvent::Preview("下一".into()));
        // Drain first so a fast final failure cannot hide a retry during poll().
        let events: Vec<_> = (0..6)
            .map(|_| app.rx.recv_timeout(Duration::from_secs(6)).unwrap())
            .collect();
        assert!(matches!(
            events.as_slice(),
            [
                Event::Network(1, _),
                Event::Retry(1, 1),
                Event::Network(1, _),
                Event::Retry(1, 2),
                Event::Network(1, _),
                Event::Answer(1, _, Err(_), _)
            ]
        ));
        server.join().unwrap();
        for event in events {
            let retry = matches!(event, Event::Retry(..));
            app.tx.send(event).unwrap();
            app.poll(&ctx);
            if retry {
                assert!(app.voice_active() && app.mood == Mood::Thinking);
                assert!(app.notice.contains("重试"));
                assert_eq!(app.input.preview, "下一");
                assert_eq!(app.captions.len(), 1);
                assert!(!app.captions[0].0.contains("未获回复"));
            }
        }
        assert!(app.voice_active() && app.mood == Mood::Idle);
        assert_eq!(app.input.preview, "下一");
        assert_eq!(app.captions[0].1, "第一句");
        assert!(app.captions[0].0.contains("未获回复"));
        assert!(app.notice.contains("无法连接模型服务"));
        assert_eq!(app.network.len(), 3);
        assert!(app.history.is_empty());
        app.input_event(
            &ctx,
            InputEvent::Done(Ok(Outcome::Question("下一句".into()))),
        );
        assert_eq!(app.captions.len(), 2);
        assert_eq!(app.captions[1].1, "下一句");
        assert!(app.captions[1].0.contains("未发送"));
        assert_eq!(app.request_id, 1);
        assert!(app.input.ready());
    }

    #[test]
    fn final_game_requests_route_locally_in_both_voice_modes() {
        let ctx = egui::Context::default();
        for mode in [Mode::Continuous, Mode::Question] {
            let mut app = ready_microphone();
            if mode == Mode::Continuous {
                click_continuous(&mut app);
            }
            app.input.mode = mode;
            for text in [
                "OK已经可以了，快去找尸体。",
                "你可以替我移动。",
                "哎，控制人物往前走。",
                "用技能2。",
                "按按技能2。",
                "右键点击杜假尔朗德瑞克施救管理员。",
                "你点呀。",
                "右击旅店老板",
                "打开任务日志",
            ] {
                app.listening_cancel = Some(Arc::new(AtomicBool::new(false)));
                let before = app.captions.len();
                app.input_event(&ctx, InputEvent::Preview(text.into()));
                assert_eq!(app.captions.len(), before);
                app.input_event(&ctx, InputEvent::Done(Ok(Outcome::Question(text.into()))));
                assert_eq!(app.captions[before], ("你 · 语音".into(), text.into()));
                assert!(app.captions[before + 1].1.contains("游戏操作已关闭"));
                assert!(!app.control.enabled() && app.history.is_empty());
                assert_eq!(app.request_id, 0);
                assert_eq!(app.input.ready(), mode == Mode::Continuous);
            }
        }
    }

    #[test]
    fn live_disconnect_finishes_locally_and_still_allows_an_emergency_stop() {
        let ctx = egui::Context::default();
        for text in [
            "第二句",
            "向前走",
            "用技能2。",
            "快去找尸体",
            "你可以替我移动",
            "停止操作",
        ] {
            let mut app = simulated_listener();
            app.listening_worker = Some(thread::spawn(|| {}));
            app.input_event(&ctx, InputEvent::SpeechStarted);
            app.finish_voice_locally();
            app.input_event(&ctx, InputEvent::Done(Ok(Outcome::Question(text.into()))));
            assert_eq!(app.captions[0].1, text);
            assert_eq!(app.request_id, 0);
            assert!(!app.input.continuous && !app.input.local_only);
            if text == "停止操作" {
                assert!(app.captions[1].1.contains("已停止"));
            } else {
                assert!(app.captions[0].0.contains("仅本机"));
                assert_eq!(app.captions.len(), 1);
            }
        }
    }

    #[test]
    fn transcription_and_failure_are_visible_in_the_composer_at_both_window_sizes() {
        for size in [egui::vec2(820., 600.), egui::vec2(1060., 760.)] {
            let ctx = egui::Context::default();
            super::super::theme(&ctx);
            let mut app = simulated_listener();
            app.input_event(&ctx, InputEvent::SpeechStarted);
            app.input_event(&ctx, InputEvent::Preview("这句话正在本地转写".into()));
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
            let check = |app: &mut App, expected: &str| {
                let input = egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                };
                let _ = ctx.run(input.clone(), |ctx| app.render(ctx));
                let output = ctx.run(input, |ctx| app.render(ctx));
                let found = output.shapes.iter().any(|s| {
                    let egui::Shape::Text(text) = &s.shape else {
                        return false;
                    };
                    let bounds = text.galley.rect.translate(text.pos.to_vec2());
                    text.galley.text().contains(expected)
                        && screen.contains_rect(bounds)
                        && s.clip_rect.contains_rect(bounds)
                });
                assert!(found, "未显示 {expected} @ {size:?}");
            };
            check(&mut app, "这句话正在本地转写");
            app.input_event(&ctx, InputEvent::Progress(Phase::Recognizing, 0));
            app.input_event(
                &ctx,
                InputEvent::Done(Err(voice::UnclearSpeech("请重试").into())),
            );
            check(&mut app, "没听清");
        }
    }

    #[test]
    fn final_rephrasing_can_retire_a_pending_answer_only_with_opt_in() {
        let ctx = egui::Context::default();
        for (enabled, local, cancelled) in [
            (true, false, false),
            (false, false, false),
            (true, true, false),
            (true, false, true),
        ] {
            let mut app = simulated_listener();
            app.input.new_question_priority = enabled;
            app.input.local_only = local;
            app.mood = Mood::Thinking;
            app.request_id = 7;
            app.pending_answer = Some(super::super::PendingAnswer::new());
            app.caption("你", "上一句".into());
            app.pending_caption = Some(0);
            let previous = Arc::downgrade(&app.request_scope);
            app.input_event(&ctx, InputEvent::SpeechStarted);
            app.input_event(&ctx, InputEvent::Preview("改".into()));
            assert!(previous.upgrade().is_some());
            let ended = Instant::now() - Duration::from_millis(50);
            app.input_event(&ctx, InputEvent::SpeechEnded(ended));
            if cancelled {
                app.cancel_input();
            }
            app.input_event(
                &ctx,
                InputEvent::Done(Ok(Outcome::Question("改问这个任务怎么做？".into()))),
            );
            if enabled && !local && !cancelled {
                assert!(previous.upgrade().is_none());
                assert!(app.captions[0].0.contains("未获回复"));
                assert!(app.captions[1].0.contains("改口"));
                assert!(app.request_id > 7);
            } else {
                assert!(previous.upgrade().is_some());
                assert_eq!(app.request_id, 7);
            }
            assert_eq!(
                app.voice_timing.transcript.summary().samples,
                usize::from(!cancelled)
            );
            assert!(app.history.is_empty());
        }
    }

    #[test]
    fn while_busy_keep_local_text_without_replacing_the_pending_request() {
        let ctx = egui::Context::default();
        let mut app = simulated_listener();
        app.mood = Mood::Thinking;
        app.request_id = 7;
        app.input_event(
            &ctx,
            InputEvent::Done(Ok(Outcome::Question("第二句话".into()))),
        );
        assert!(app.captions[0].0.contains("未发送"));
        assert_eq!(app.captions[0].1, "第二句话");
        assert!(app.history.is_empty() && app.input.ready());
        assert!(app.mood == Mood::Thinking);
        assert_eq!(app.request_id, 7);
    }

    #[test]
    fn clear_or_cancel_discards_in_flight_previews_and_commands() {
        let ctx = egui::Context::default();
        let mut app = simulated_listener();
        app.input_event(&ctx, InputEvent::SpeechStarted);
        app.input_event(&ctx, InputEvent::Preview("走".into()));
        app.speech = true;
        app.say(&ctx, "上一轮回复".into());
        assert!(app.voice_active() && app.speaking_worker.is_none());
        app.clear_transcript();
        app.input_event(&ctx, InputEvent::Preview("走到门口".into()));
        app.input_event(
            &ctx,
            InputEvent::Done(Ok(Outcome::Question("走到门口".into()))),
        );
        assert!(app.input.preview.is_empty() && app.captions.is_empty());
    }

    #[test]
    fn continuous_input_respects_mute_and_keeps_text_controls_available() {
        let mut app = simulated_listener();
        assert!(app.input.ready() && app.voice_active() && !app.busy());
        app.input.devices[0].muted = Some(true);
        assert!(!app.input.ready());
        app.input.devices[0].muted = Some(false);
        app.input.continuous = false;
        assert!(!app.input.ready());
    }

    #[test]
    fn silence_rearms_quietly_but_device_failure_stops_continuous_listening() {
        let ctx = egui::Context::default();
        let mut app = simulated_listener();
        let notice = app.notice.clone();
        let silence = Phrase::default().speech().unwrap_err();
        app.input_event(&ctx, InputEvent::Done(Err(silence)));
        assert_eq!(app.notice, notice);
        assert!(app.input.ready());
        app.listening_cancel = Some(Arc::new(AtomicBool::new(false)));
        app.input_event(&ctx, InputEvent::Progress(Phase::Recognizing, 0));
        app.input_event(
            &ctx,
            InputEvent::Done(Err(voice::UnclearSpeech("低置信度").into())),
        );
        assert!(app.input.feedback.as_deref().unwrap().contains("没听清") && app.input.ready());
        assert!(app.captions.is_empty() && app.history.is_empty());
        app.listening_cancel = Some(Arc::new(AtomicBool::new(false)));
        app.input_event(&ctx, InputEvent::Done(Err(anyhow::anyhow!("设备断开"))));
        assert!(!app.input.ready() && !app.input.continuous);
        assert!(app.notice.contains("设备断开"));
    }

    #[test]
    fn late_transcript_cannot_cross_permission_changes_or_interrupt_playback() {
        let ctx = egui::Context::default();
        let mut app = simulated_listener();
        app.stop_voice_input();
        assert!(!app.input.continuous && !app.voice_active());
        let old = || InputEvent::Done(Ok(Outcome::Question("向前走".into())));
        app.input_event(&ctx, old());
        assert!(app.captions.is_empty());
        app.input.continuous = true;
        app.listening_cancel = Some(Arc::new(AtomicBool::new(false)));
        app.mood = Mood::Speaking;
        app.poll_voice(&ctx);
        assert!(!app.voice_active() && app.input.resume_at > Instant::now());
        app.input_event(&ctx, old());
        assert!(app.mood == Mood::Speaking && app.captions.is_empty());
    }

    #[test]
    fn manual_input_discards_ambient_audio_before_taking_over() {
        let ctx = egui::Context::default();
        for (test, mode) in [(true, Mode::Test), (false, Mode::Question)] {
            let mut app = simulated_listener();
            app.listening_worker = Some(thread::spawn(|| {}));
            app.start_input(&ctx, test);
            assert!(!app.voice_active());
            app.input_event(
                &ctx,
                InputEvent::Done(Ok(Outcome::Question("旧录音".into()))),
            );
            assert!(app.input.pending == Some(mode));
            assert!(app.captions.is_empty() && !app.notice.contains("旧录音"));
            app.cancel_input();
            assert!(app.input.pending.is_none());
        }
    }

    #[test]
    fn silence_clicks_and_quiet_speech_are_distinct() {
        let mut quiet = Phrase::default();
        assert!(quiet.append(&[i16::MIN]));
        assert!(!quiet.append(&vec![0; RATE * 7]));
        assert!(quiet.speech().is_err());
        let mut speech = Phrase::default();
        assert!(speech.append(&vec![0; RATE * 2]));
        for packet in [250_i16; RATE / 2].chunks(137) {
            assert!(speech.append(packet));
        }
        assert!(speech.append(&vec![0; RATE / 2]));
        assert!(!speech.append(&vec![0; RATE / 2]));
        let pcm = speech.speech().unwrap();
        assert!(pcm.len() < 2 * RATE);
        assert_eq!(pcm.iter().max(), Some(&250));
    }

    #[test]
    fn metering_reports_muted_and_clipped_signals_without_overflow() {
        let mut meter = Meter::default();
        assert!(meter.report().contains("没有返回"));
        meter.observe(&[0; 512]);
        assert!(meter.report().contains("静音"));
        meter.observe(&[-35, 60]);
        assert!(meter.report().contains("很弱"));
        meter.observe(&[i16::MIN, i16::MAX]);
        assert_eq!(db(meter.peak), 0.0);
        assert!(meter.report().contains("已收到声音"));
        let mut phrase = Phrase::default();
        let mut clipped = syllables(RATE * 16);
        for s in &mut clipped {
            if *s == 300 {
                *s = i16::MIN;
            }
        }
        assert!(!phrase.append(&clipped));
        assert_eq!(phrase.speech().unwrap().len(), RATE * MAX_SECONDS as usize);
    }

    #[test]
    fn changing_ocr_language_and_unplugging_input_do_not_redirect_voice() {
        let mut app = App::new();
        app.options.language = "en-US";
        app.input.decoder = None;
        assert_eq!(app.input.language, "zh-CN");
        assert!(app.input.decoder.is_none());
        app.input.devices.push(Device {
            id: "one".into(),
            name: "模拟麦克风".into(),
            default: true,
            muted: Some(false),
            volume: Some(0.6),
        });
        assert_eq!(app.input.device().unwrap().id, "one");
        app.input.selected = Some("unplugged".into());
        assert!(app.input.device().is_none());
        app.input.language = "en-US";
        app.start_input(&egui::Context::default(), false);
        assert!(app.notice.contains("SenseVoice"));
        assert!(app.listening_worker.is_none());
    }

    #[test]
    fn meter_and_cancelled_transcript_cannot_submit_questions() {
        let mut app = App::new();
        let ctx = egui::Context::default();
        app.mood = Mood::Listening;
        app.listening_cancel = Some(Arc::new(AtomicBool::new(false)));
        app.input_event(
            &ctx,
            InputEvent::Done(Ok(Outcome::Test(Meter {
                count: RATE,
                peak: 800,
            }))),
        );
        assert!(app.notice.contains("已收到声音"));
        app.mood = Mood::Listening;
        app.listening_cancel = Some(Arc::new(AtomicBool::new(true)));
        app.notice = "已取消".into();
        app.input_event(&ctx, InputEvent::Progress(Phase::Recording, 512));
        app.input_event(
            &ctx,
            InputEvent::Done(Ok(Outcome::Question("迟到的问题".into()))),
        );
        assert_eq!(app.notice, "已取消");
        assert!(app.mood == Mood::Idle && app.captions.is_empty() && app.history.is_empty());
        assert_eq!(app.request_id, 0);
    }
}
