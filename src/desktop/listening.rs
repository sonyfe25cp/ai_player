//! Metering never buffers or transcribes speech. Only an explicit question
//! produces a bounded in-memory utterance for the local Windows recognizer.
use super::{
    ACCENT, App, Event, MUTED, Mood, egui, join_voice,
    microphone::{self, Device},
    system_voice, voice,
};
use anyhow::{Result, ensure};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const RATE: usize = 16_000;
const TEST_SECONDS: u64 = 3;
const MAX_SECONDS: u64 = 15;
const WINDOW: usize = RATE / 50; // 20 ms, independent of device packet size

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
    checked: usize,
    first: Option<usize>,
    last: usize,
    voiced: usize,
}

impl Phrase {
    fn append(&mut self, pcm: &[i16]) -> bool {
        let left = MAX_SECONDS as usize * RATE - self.audio.len();
        self.audio.extend_from_slice(&pcm[..pcm.len().min(left)]);
        while self.checked + WINDOW <= self.audio.len() {
            let part = &self.audio[self.checked..self.checked + WINDOW];
            let energy: i64 = part.iter().map(|&n| i64::from(n).pow(2)).sum();
            // About -52 dBFS RMS. A single click must not end the utterance.
            if energy >= WINDOW as i64 * 80 * 80 {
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

    fn speech(&mut self) -> Result<&[i16]> {
        ensure!(
            self.voiced >= RATE / 10,
            "未检测到清晰语音。请点「测试 3 秒」检查麦克风和输入音量。"
        );
        // Preserve a short lead-in for soft consonants. Amplify quiet voices
        // without clipping or changing the Windows input volume.
        let start = self.first.unwrap_or_default().saturating_sub(RATE / 3);
        let pcm = &mut self.audio[start..];
        let peak = pcm.iter().map(|x| x.unsigned_abs()).max().unwrap_or(0);
        let gain = (12_000 / peak.max(1)).min(8) as i32;
        if gain > 1 {
            for value in pcm.iter_mut() {
                *value = (i32::from(*value) * gain) as i16;
            }
        }
        Ok(pcm)
    }
}

#[derive(Clone, Copy)]
pub(super) enum Phase {
    Preparing,
    Recording,
    Recognizing,
}

pub(super) enum Outcome {
    Test(Meter),
    Question(String),
}

pub(super) enum InputEvent {
    Devices(Result<Vec<Device>>),
    Languages(Result<Vec<String>>),
    Progress(Phase, u16),
    Done(Result<Outcome>),
}

fn record(
    id: Option<&str>,
    language: &str,
    test: bool,
    cancel: &AtomicBool,
    finish: &AtomicBool,
    mut progress: impl FnMut(Phase, u16),
) -> Result<Outcome> {
    let mut meter = Meter::default();
    let mut phrase = Phrase::default();
    let mut updated = Instant::now();
    let mut peak = 0;
    let seconds = if test { TEST_SECONDS } else { MAX_SECONDS };
    microphone::capture(id, cancel, Duration::from_secs(seconds), |pcm| {
        if pcm.is_empty() {
            progress(Phase::Recording, 0);
            return true;
        }
        peak = peak.max(meter.observe(pcm));
        if updated.elapsed() >= Duration::from_millis(55) {
            progress(Phase::Recording, peak);
            updated = Instant::now();
            peak = 0;
        }
        if test {
            meter.count < TEST_SECONDS as usize * RATE
        } else {
            phrase.append(pcm) && !finish.load(Ordering::Relaxed)
        }
    })?;
    ensure!(!cancel.load(Ordering::Relaxed), "已取消聆听");
    ensure!(
        meter.count > 0,
        "麦克风未返回音频数据，请检查设备连接及 Windows 权限。"
    );
    if test {
        return Ok(Outcome::Test(meter));
    }
    let speech = phrase.speech()?;
    progress(Phase::Recognizing, 0);
    voice::transcribe(speech, language, cancel).map(Outcome::Question)
}

/// Exercise the same phrase detection and recognizer with synthetic audio.
pub(super) fn probe() -> Result<String> {
    let mut samples = voice::synthetic_sample()?;
    samples.resize(samples.len() + RATE, 0);
    let mut phrase = Phrase::default();
    for packet in samples.chunks(160) {
        if !phrase.append(packet) {
            break;
        }
    }
    let text = voice::transcribe(phrase.speech()?, "zh-CN", &AtomicBool::new(false))?;
    ensure!(text.contains("任务"), "测试语音转写未能识别关键词“任务”");
    Ok(text)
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
        println!("Speech recognizers: {}", voice::recognizers()?.join(", "));
        return Ok(());
    }
    let selected: Vec<_> = devices
        .iter()
        .filter(|d| name.as_ref().map_or(d.default, |n| d.name.contains(n)))
        .collect();
    ensure!(selected.len() == 1, "请选择唯一的录音设备");
    let Outcome::Test(meter) = record(
        Some(&selected[0].id),
        "zh-CN",
        true,
        &AtomicBool::new(false),
        &AtomicBool::new(false),
        |_, _| {},
    )?
    else {
        unreachable!()
    };
    println!("{} samples at 16 kHz. {}", meter.count, meter.report());
    Ok(())
}

pub(super) struct Input {
    pub scanned: bool,
    refreshing: bool,
    devices: Vec<Device>,
    selected: Option<String>,
    device_error: Option<String>,
    languages: Option<Vec<String>>,
    pub language: &'static str,
    phase: Phase,
    peak: u16,
    testing: bool,
    finish: Arc<AtomicBool>,
}

impl Default for Input {
    fn default() -> Self {
        Self {
            scanned: false,
            refreshing: false,
            devices: Vec::new(),
            selected: None,
            device_error: None,
            languages: None,
            language: "zh-CN",
            phase: Phase::Preparing,
            peak: 0,
            testing: false,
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

    pub fn status(&self) -> &'static str {
        match self.phase {
            Phase::Preparing => "正在打开麦克风…",
            Phase::Recording if self.testing => "测试音量中",
            Phase::Recording => "正在聆听",
            Phase::Recognizing => "正在本机转写…",
        }
    }

    fn missing_language(&self) -> bool {
        self.languages.as_ref().is_some_and(|langs| {
            !langs
                .iter()
                .any(|lang| lang.eq_ignore_ascii_case(self.language))
        })
    }
}

impl App {
    pub(super) fn refresh_inputs(&mut self, context: &egui::Context) {
        if self.input.refreshing {
            return;
        }
        self.input.scanned = true;
        self.input.refreshing = true;
        let context = context.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let _ = tx.send(Event::Input(InputEvent::Devices(microphone::devices())));
            context.request_repaint();
            let _ = tx.send(Event::Voices(system_voice::voices()));
            context.request_repaint();
            let _ = tx.send(Event::Input(InputEvent::Languages(voice::recognizers())));
            context.request_repaint();
        });
    }

    pub(super) fn start_input(&mut self, context: &egui::Context, test: bool) {
        if self.busy() || self.listening_worker.is_some() {
            if self.mood == Mood::Thinking {
                self.notice = "上一条请求还在处理中，请稍后再说。".into();
            }
            return;
        }
        if !test && self.input.missing_language() {
            self.notice = format!(
                "未安装 {} 桌面语音识别组件，请切换语音语言或安装语言包。",
                self.input.language
            );
            return;
        }
        self.stop_speech();
        if !test {
            self.watch.interrupt();
        }
        self.mood = Mood::Listening;
        self.input.phase = Phase::Preparing;
        self.input.testing = test;
        self.input.peak = 0;
        self.notice = self.input.status().into();
        let cancel = Arc::new(AtomicBool::new(false));
        self.listening_cancel = Some(cancel.clone());
        let finish = Arc::new(AtomicBool::new(false));
        self.input.finish = finish.clone();
        let context = context.clone();
        let tx = self.tx.clone();
        let language = self.input.language;
        let id = self.input.selected.clone();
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
                    language,
                    test,
                    &cancel,
                    &finish,
                    |phase, peak| {
                        send(InputEvent::Progress(phase, peak));
                    },
                )
            });
            send(InputEvent::Done(result));
        }));
    }

    pub(super) fn input_event(&mut self, context: &egui::Context, event: InputEvent) {
        match event {
            InputEvent::Devices(result) => {
                self.input.devices.clear();
                self.input.device_error = None;
                match result {
                    Ok(devices) => self.input.devices = devices,
                    Err(error) => self.input.device_error = Some(error.to_string()),
                }
            }
            InputEvent::Languages(result) => {
                self.input.refreshing = false;
                self.input.languages = result.ok();
            }
            InputEvent::Progress(phase, peak) => {
                if self
                    .listening_cancel
                    .as_ref()
                    .is_none_or(|c| c.load(Ordering::Relaxed))
                {
                    return;
                }
                if !matches!(
                    (self.input.phase, phase),
                    (Phase::Recording, Phase::Recording)
                ) {
                    self.notice = match phase {
                        Phase::Recording if self.input.testing => {
                            "请对着麦克风说话。只测 3 秒音量，不转写、不发送。".into()
                        }
                        Phase::Recording => {
                            "现在请说话。停顿约一秒或点「说完了」后，转写文字将作为问题发送。"
                                .into()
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
                self.mood = Mood::Idle;
                if cancelled {
                    return;
                }
                match result {
                    Ok(Outcome::Test(meter)) => self.notice = meter.report(),
                    Ok(Outcome::Question(text)) if !text.is_empty() => {
                        self.ask(context, text, None)
                    }
                    Ok(_) => self.notice = "已收到声音，但没能识别出问题。请重试。".into(),
                    Err(error) => self.notice = error.to_string(),
                }
            }
        }
    }

    pub(super) fn finish_button(&self, ui: &mut egui::Ui) {
        if matches!(self.input.phase, Phase::Recording)
            && !self.input.testing
            && ui.button("说完了").clicked()
        {
            self.input.finish.store(true, Ordering::Relaxed);
        }
    }

    pub(super) fn input_controls(&mut self, ui: &mut egui::Ui) {
        let input = &mut self.input;
        let current = input.device();
        let selected = match (current, input.selected.is_none()) {
            (Some(d), true) => format!("默认 · {}", d.name),
            (Some(d), false) => d.name.clone(),
            (None, false) => "所选麦克风已断开".into(),
            (None, _) if input.refreshing => "检测麦克风…".into(),
            _ => "未找到默认输入".into(),
        };
        if self.mood == Mood::Listening {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(ACCENT, input.status());
                ui.label(&selected);
                if matches!(input.phase, Phase::Recording) {
                    let level = ((db(input.peak) + 60.0) / 60.0).clamp(0., 1.);
                    ui.add(
                        egui::ProgressBar::new(level)
                            .desired_width(150.)
                            .fill(ACCENT),
                    );
                }
            });
            return;
        }
        let warning = if let Some(error) = input.device_error.as_ref() {
            Some(error.as_str())
        } else if current.is_some_and(|d| d.muted == Some(true) || d.volume == Some(0.0)) {
            Some("输入设备已静音或音量为零，请在 Windows 中调整后刷新。")
        } else if current.is_none() && !input.refreshing && input.scanned {
            Some("找不到所选录音设备，请连接麦克风后刷新或切换输入。")
        } else if input.missing_language() {
            Some("当前语音语言未安装桌面识别组件，请切换语言。")
        } else {
            None
        };
        if let Some(text) = warning {
            ui.colored_label(ACCENT, text);
        }
        let mut refresh = false;
        let mut test = false;
        ui.add_enabled_ui(self.mood != Mood::Thinking, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(MUTED, "麦克风");
                egui::ComboBox::from_id_salt("microphone")
                    .width(204.)
                    .selected_text(selected)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut input.selected, None, "跟随 Windows 默认输入");
                        for dev in &input.devices {
                            ui.selectable_value(
                                &mut input.selected,
                                Some(dev.id.clone()),
                                &dev.name,
                            );
                        }
                    });
                egui::ComboBox::from_id_salt("speech-language")
                    .width(64.)
                    .selected_text(if input.language == "zh-CN" {
                        "中文"
                    } else {
                        "英语"
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut input.language, "zh-CN", "中文");
                        ui.selectable_value(&mut input.language, "en-US", "英语");
                    });
                refresh = ui
                    .add_enabled(!input.refreshing, egui::Button::new("刷新"))
                    .clicked();
                test = ui
                    .button("测试 3 秒")
                    .on_hover_text("仅在本地检测麦克风音量，不转写或发送")
                    .clicked();
            });
        });
        if refresh {
            self.refresh_inputs(ui.ctx());
        }
        if test {
            self.start_input(ui.ctx(), true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(pcm.iter().max(), Some(&2000));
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
        assert!(!phrase.append(&vec![i16::MIN; RATE * 16]));
        assert_eq!(phrase.speech().unwrap().len(), RATE * MAX_SECONDS as usize);
    }

    #[test]
    fn changing_ocr_language_and_unplugging_input_do_not_redirect_voice() {
        let mut app = App::new();
        app.options.language = "en-US";
        app.input.languages = Some(vec!["zh-CN".into()]);
        assert_eq!(app.input.language, "zh-CN");
        assert!(!app.input.missing_language());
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
        assert!(app.notice.contains("未安装"));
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
