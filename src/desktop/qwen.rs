//! Load the private Qwen3-TTS process on the first real utterance. No
//! listening sockets, silent inference or temporary audio files.
mod cadence;
mod process;
use super::{audio, egui, voice};
use anyhow::{Context, Result, bail, ensure};
use std::{
    io::Read,
    os::windows::process::CommandExt,
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        Arc, Mutex, OnceLock, TryLockError,
        atomic::{AtomicBool, AtomicU8, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const TALKER: &str = "qwen-talker-1.7b-customvoice-Q4_K_M.gguf";
const CODEC: &str = "qwen-tokenizer-12hz-Q8_0.gguf";
const EXE: &str = "qwen-tts.exe";

pub(super) const VOICES: &[(&str, &str)] = &[
    ("serena", "苏瑶  ·  温柔女声"),
    ("vivian", "薇薇  ·  明亮女声"),
    ("uncle_fu", "福叔  ·  浑厚男声"),
    ("dylan", "迪伦  ·  京味男声"),
    ("eric", "艾瑞克  ·  川味男声"),
    ("ryan", "Ryan  ·  英语活力男声"),
    ("aiden", "Aiden  ·  英语清朗男声"),
    ("ono_anna", "Ono Anna  ·  日语轻快女声"),
    ("sohee", "Sohee  ·  韩语温暖女声"),
];

// Use each CustomVoice speaker's native language. Keep the original
// Mandarin default for existing preferences. command_in validates the ID.
pub(super) fn locale(speaker: &str) -> &'static str {
    match speaker {
        "ryan" | "aiden" => "en-US",
        "ono_anna" => "ja-JP",
        "sohee" => "ko-KR",
        _ => "zh-CN",
    }
}

pub(super) const STYLES: &[(&str, &str)] = &[
    ("亲切聊天", "Sound warm and friendly."),
    ("轻声陪伴", "Sound gentle and reassuring."),
    ("元气鼓励", "Sound friendly and encouraging."),
    ("干练提醒", "Sound calm and focused."),
];

fn folder() -> Option<PathBuf> {
    voice::component("qwen3-tts-v1")
}

pub(super) fn installed() -> bool {
    folder().is_some_and(|folder| {
        [
            TALKER,
            CODEC,
            EXE,
            "ggml.dll",
            "ggml-base.dll",
            "ggml-vulkan.dll",
        ]
        .iter()
        .all(|name| folder.join(name).is_file())
    })
}

fn command(speaker: &str, style: usize, cpu_only: bool) -> Result<Command> {
    command_in(
        folder().context("找不到千问语音目录")?,
        speaker,
        style,
        cpu_only,
    )
}

fn command_in(dir: PathBuf, speaker: &str, style: usize, cpu_only: bool) -> Result<Command> {
    ensure!(
        VOICES.iter().any(|v| v.0 == speaker),
        "请选择有效的千问音色"
    );
    let mood = STYLES.get(style).context("请选择有效的说话风格")?.1;
    // Windows argv uses the active code page. Keep instructions in ASCII
    // and send the UTF-8 utterance through stdin.
    let (lang, pronunciation) = match locale(speaker) {
        "en-US" => ("english", "American English"),
        "ja-JP" => ("japanese", "Japanese"),
        "ko-KR" => ("korean", "Korean"),
        _ => ("chinese", "Standard Mandarin (Putonghua)"),
    };
    let instruction =
        format!("Speak clear {pronunciation} at a steady, normal conversational pace. {mood}");
    let mut command = Command::new(dir.join(EXE));
    if cpu_only {
        // Override only this child. Otherwise keep the installed backend's
        // normal selection, including any environment set by the user.
        command.env("GGML_BACKEND", "CPU");
    }
    command
        .current_dir(dir)
        .args([
            "--model",
            TALKER,
            "--codec",
            CODEC,
            "--lang",
            lang,
            "--speaker",
            speaker,
            "--instruct",
            &instruction,
            "--codec-chunk-dur",
            "0.32",
            "--stream-by-line",
            "--format",
            "wav16",
            "--seed",
            "42",
            "--temp",
            "0.75",
            "--sub-temp",
            "0.75",
            "-o",
            "-",
        ])
        .creation_flags(0x08000000)
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    Ok(command)
}

fn line(text: &str) -> String {
    text.replace(['\r', '\n', '\0'], " ").trim().to_owned()
}

fn generate(
    speaker: &str,
    style: usize,
    cpu_only: bool,
    text: &str,
    cancel: &AtomicBool,
    packets: mpsc::SyncSender<Vec<u8>>,
) -> Result<()> {
    let text = line(text);
    ensure!(!text.is_empty(), "朗读内容为空");
    let command = command(speaker, style, cpu_only)?;
    voice::run_stream(
        command,
        Some(text.as_bytes()),
        cancel,
        180,
        "千问语音合成",
        |code| {
            ensure!(
                code == Some(0),
                "千问语音生成失败，请检查显存和离线音色包，或切换 Windows 音色。"
            );
            Ok(())
        },
        |stdout| read_stream(stdout, &packets, cancel),
    )
}

fn read_stream(
    mut source: impl Read,
    packets: &mpsc::SyncSender<Vec<u8>>,
    cancel: &AtomicBool,
) -> Result<()> {
    // qwen-tts.exe -o - writes an unsigned length placeholder in both the
    // RIFF and data chunks. Read until EOF, never allocate by either size.
    let mut header = [0; 44];
    source.read_exact(&mut header).context("未收到千问语音")?;
    ensure!(valid_header(&header), "千问音频格式错误");
    let mut total = 0;
    let mut buf = [0; 8192];
    loop {
        ensure!(!cancel.load(Ordering::Relaxed), "语音已取消");
        let mut n = source.read(&mut buf)?;
        if n == 0 {
            ensure!(total > 0, "千问语音为空");
            return Ok(());
        }
        if n % 2 != 0 {
            source
                .read_exact(&mut buf[n..=n])
                .context("千问语音数据不完整")?;
            n += 1;
        }
        total += n;
        ensure!(total <= 180 * 24_000 * 2, "千问语音过长");
        if packets.send(buf[..n].to_vec()).is_err() {
            return Ok(());
        }
    }
}

fn valid_header(header: &[u8; 44]) -> bool {
    header.starts_with(b"RIFF")
        && &header[8..24] == b"WAVEfmt \x10\0\0\0\x01\0\x01\0"
        && header[24..28] == 24_000_u32.to_le_bytes()
        && &header[32..40] == b"\x02\0\x10\0data"
}

const UNLOADED: u8 = 0;
const READY: u8 = 1;
const STOPPED: u8 = 2;
const LOADING: u8 = 3;
const IDLE: u8 = 4;
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);

struct Shared {
    process: Mutex<Option<process::Process>>,
    state: AtomicU8,
}

pub(super) struct Resident {
    speaker: String,
    style: usize,
    cpu_only: bool,
    shared: Arc<Shared>,
    activity: OnceLock<mpsc::SyncSender<()>>,
    ctx: egui::Context,
}

// Start one sleeping timer after the first successful synthesis. The sender
// lives only as long as this voice, so switching engines wakes it immediately.
fn release_when_idle<T>(
    process: &Mutex<Option<T>>,
    activity: mpsc::Receiver<()>,
    timeout: Duration,
    on_release: impl Fn(),
) {
    loop {
        match activity.recv_timeout(timeout) {
            Ok(()) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        {
            let Ok(mut slot) = process.lock() else { return };
            // Generation holds this lock and signals before unlocking. A
            // sentence spanning the deadline gets a full new idle interval.
            if activity.try_recv().is_ok() {
                continue;
            }
            if slot.take().is_some() {
                on_release();
            }
        }
        // The next timer starts only after another successful synthesis.
        if activity.recv().is_err() {
            return;
        }
    }
}

impl Resident {
    pub(super) fn prepare(
        speaker: &str,
        style: usize,
        cpu_only: bool,
        ctx: &egui::Context,
    ) -> Arc<Self> {
        // Called by the UI when preferences change. Do not start a process,
        // load weights or even create the idle thread until speech is needed.
        Arc::new(Self {
            speaker: speaker.into(),
            style,
            cpu_only,
            shared: Arc::new(Shared {
                process: Mutex::new(None),
                state: AtomicU8::new(UNLOADED),
            }),
            activity: OnceLock::new(),
            ctx: ctx.clone(),
        })
    }

    fn reset_idle_timer(&self) -> bool {
        let activity = self.activity.get_or_init(|| {
            let (activity, timer) = mpsc::sync_channel(1);
            let shared = self.shared.clone();
            let ctx = self.ctx.clone();
            let _ = thread::Builder::new().spawn(move || {
                release_when_idle(&shared.process, timer, IDLE_TIMEOUT, || {
                    shared.state.store(IDLE, Ordering::Release);
                    ctx.request_repaint();
                });
            });
            activity
        });
        // A queued reset already covers the current sentence. If the timer
        // failed to start, release the child instead of retaining it forever.
        !matches!(
            activity.try_send(()),
            Err(mpsc::TrySendError::Disconnected(()))
        )
    }

    pub(super) fn matches(&self, speaker: &str, style: usize, cpu_only: bool) -> bool {
        self.speaker == speaker && self.style == style && self.cpu_only == cpu_only
    }

    pub(super) fn status(&self) -> &'static str {
        match self.shared.state.load(Ordering::Acquire) {
            UNLOADED => "千问将在首次播报或试听时加载",
            READY => "本机千问已加载",
            LOADING => "正在加载本机千问…",
            IDLE => "千问空闲已卸载，下次播报时重新加载",
            _ => "千问将在下次播报时重新加载",
        }
    }

    fn stream(
        &self,
        text: &str,
        cancel: &AtomicBool,
        packets: mpsc::SyncSender<Vec<u8>>,
    ) -> Result<()> {
        let text = line(text);
        ensure!(!text.is_empty(), "朗读内容为空");
        let start = Instant::now();
        let mut slot = loop {
            ensure!(!cancel.load(Ordering::Relaxed), "语音已取消");
            ensure!(
                start.elapsed() < Duration::from_secs(25),
                "等待千问语音超时"
            );
            match self.shared.process.try_lock() {
                Ok(lock) => break lock,
                Err(TryLockError::Poisoned(_)) => bail!("千问语音进程异常"),
                Err(TryLockError::WouldBlock) => {}
            }
            thread::sleep(Duration::from_millis(10));
        };
        if !slot.as_mut().is_some_and(process::Process::alive) {
            // Shut down stale workers before starting another copy of the model.
            *slot = None;
            ensure!(!cancel.load(Ordering::Relaxed), "语音已取消");
            self.shared.state.store(LOADING, Ordering::Release);
            match process::Process::spawn(&self.speaker, self.style, self.cpu_only) {
                Ok(child) => *slot = Some(child),
                Err(error) => {
                    self.shared.state.store(STOPPED, Ordering::Release);
                    return Err(error);
                }
            }
        }
        let mut received_audio = false;
        let result = slot
            .as_mut()
            .context("千问未就绪")?
            .generate(&text, cancel, |pcm| {
                // Once audio exists, a closed playback channel is a stop,
                // not a reason to launch a second copy of the model.
                received_audio = true;
                packets
                    .send(pcm)
                    .map_err(|_| anyhow::anyhow!("播放已停止"))?;
                Ok(())
            });
        if result.is_err() {
            // A cancelled sentence can leave a partial WAV in either pipe.
            // Never give the next request the old process in that situation.
            *slot = None;
            let cancelled = cancel.load(Ordering::Relaxed);
            self.shared.state.store(STOPPED, Ordering::Release);
            if !received_audio && !cancelled {
                return generate(
                    &self.speaker,
                    self.style,
                    self.cpu_only,
                    &text,
                    cancel,
                    packets,
                );
            }
        } else if self.reset_idle_timer() {
            self.shared.state.store(READY, Ordering::Release);
        } else {
            *slot = None;
            self.shared.state.store(IDLE, Ordering::Release);
        }
        result
    }
}

impl Drop for Resident {
    fn drop(&mut self) {
        // Initiate termination even if the application is about to exit.
        // Dropping activity wakes the timer for wait() and pipe-thread joins.
        if let Ok(mut slot) = self.shared.process.try_lock()
            && let Some(process) = slot.as_mut()
        {
            process.terminate();
        }
    }
}

pub(super) fn speak(
    speaker: &str,
    style: usize,
    cpu_only: bool,
    resident: Option<&Resident>,
    text: &str,
    cancel: &AtomicBool,
) -> Result<()> {
    let (tx, rx) = mpsc::sync_channel(16);
    thread::scope(|scope| {
        let generator =
            scope.spawn(
                move || match resident.filter(|r| r.matches(speaker, style, cpu_only)) {
                    Some(r) => r.stream(text, cancel, tx),
                    None => generate(speaker, style, cpu_only, text, cancel, tx),
                },
            );
        let played = cadence::play(rx, text, locale(speaker), cancel);
        if played.is_err() && !generator.is_finished() {
            cancel.store(true, Ordering::Relaxed);
        }
        let result = generator
            .join()
            .map_err(|_| anyhow::anyhow!("千问语音进程已中断"))?;
        if !cancel.load(Ordering::Relaxed) {
            result?;
        }
        played
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_moods_keep_the_selected_speaker_and_native_language() -> Result<()> {
        let mandarin = "Standard Mandarin (Putonghua)";
        let voices = [
            ("serena", "zh-CN", "chinese", mandarin),
            ("vivian", "zh-CN", "chinese", mandarin),
            ("uncle_fu", "zh-CN", "chinese", mandarin),
            ("dylan", "zh-CN", "chinese", mandarin),
            ("eric", "zh-CN", "chinese", mandarin),
            ("ryan", "en-US", "english", "American English"),
            ("aiden", "en-US", "english", "American English"),
            ("ono_anna", "ja-JP", "japanese", "Japanese"),
            ("sohee", "ko-KR", "korean", "Korean"),
        ];
        assert_eq!(VOICES.len(), voices.len());
        for (speaker, tag, lang, pronunciation) in voices {
            assert_eq!(locale(speaker), tag);
            for (style, &(_, mood)) in STYLES.iter().enumerate() {
                let cmd = command_in(PathBuf::from("voices"), speaker, style, false)?;
                let args: Vec<_> = cmd.get_args().map(|s| s.to_str().unwrap()).collect();
                let value = |flag| args[args.iter().position(|&s| s == flag).unwrap() + 1];
                assert_eq!(value("--speaker"), speaker);
                assert_eq!(value("--lang"), lang);
                assert_eq!(
                    value("--instruct"),
                    format!(
                        "Speak clear {pronunciation} at a steady, normal conversational pace. {mood}"
                    )
                );
                assert!(value("--instruct").is_ascii());
                assert_eq!(value("--seed"), "42");
                assert_eq!(value("--temp"), "0.75");
                assert_eq!(value("--sub-temp"), "0.75");
                assert_eq!(value("--codec-chunk-dur"), "0.32");
            }
        }
        assert!(command_in(PathBuf::from("voices"), "unknown", 0, false).is_err());
        assert!(command_in(PathBuf::from("voices"), "ryan", STYLES.len(), false).is_err());
        Ok(())
    }

    #[test]
    fn cpu_override_is_opt_in_and_child_local() -> Result<()> {
        let before = std::env::var_os("GGML_BACKEND");
        for cpu_only in [false, true, false] {
            let cmd = command_in(PathBuf::from("voices"), "serena", 0, cpu_only)?;
            let backend = cmd.get_envs().find(|(key, _)| *key == "GGML_BACKEND");
            if cpu_only {
                assert_eq!(backend.unwrap().1.unwrap(), "CPU");
            } else {
                assert!(backend.is_none());
            }
            assert_eq!(std::env::var_os("GGML_BACKEND"), before);
        }
        Ok(())
    }

    #[test]
    fn selecting_a_voice_and_skipping_empty_or_cancelled_speech_never_loads_it() {
        let resident = Resident::prepare("serena", 0, false, &egui::Context::default());
        for (text, cancelled) in [("  \n", false), ("先看看任务日志。", true)] {
            let (tx, _rx) = mpsc::sync_channel(1);
            assert!(
                resident
                    .stream(text, &AtomicBool::new(cancelled), tx)
                    .is_err()
            );
            assert_eq!(resident.shared.state.load(Ordering::Acquire), UNLOADED);
            assert!(resident.shared.process.lock().unwrap().is_none());
            assert!(resident.activity.get().is_none());
        }
        for state in [UNLOADED, LOADING, READY, STOPPED, IDLE] {
            resident.shared.state.store(state, Ordering::Release);
            assert!(resident.matches("serena", 0, false));
            assert!(!resident.matches("serena", 1, false));
            assert!(!resident.matches("vivian", 0, false));
            assert!(!resident.matches("serena", 0, true));
        }
        assert_eq!(line("甲\r\n乙\0丙"), "甲  乙 丙");
    }

    #[test]
    fn idle_timer_releases_the_worker_and_rearms_after_reuse() {
        let slot = Mutex::new(Some(1));
        let (activity, timer) = mpsc::sync_channel(1);
        let (done, released) = mpsc::channel();
        thread::scope(|scope| {
            scope.spawn(|| {
                release_when_idle(&slot, timer, Duration::ZERO, || done.send(()).unwrap())
            });
            for cycle in 1..=2 {
                released.recv_timeout(Duration::from_secs(2)).unwrap();
                let mut guard = slot.lock().unwrap();
                assert!(guard.is_none());
                if cycle == 1 {
                    *guard = Some(2);
                    activity.send(()).unwrap();
                }
            }
            drop(activity);
        });
    }

    #[test]
    fn dropping_the_selected_voice_wakes_the_timer_before_the_idle_deadline() {
        let resident = Resident::prepare("serena", 0, false, &egui::Context::default());
        let shared = Arc::downgrade(&resident.shared);
        assert!(resident.reset_idle_timer());
        assert!(resident.reset_idle_timer());
        drop(resident);
        let start = Instant::now();
        while shared.strong_count() != 0 && start.elapsed() < Duration::from_secs(2) {
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(shared.strong_count(), 0);
    }

    #[test]
    fn live_wav_uses_only_complete_samples_and_ignores_placeholder_lengths() {
        let wav = b"RIFF\xff\xff\xff\x7fWAVEfmt \x10\0\0\0\x01\0\x01\0\xc0\x5d\0\0\x80\xbb\0\0\x02\0\x10\0data\xff\xff\xff\x7f\x01\x02\x03\x04";
        let cancel = AtomicBool::new(false);
        let (tx, rx) = mpsc::sync_channel(2);
        read_stream(&wav[..], &tx, &cancel).unwrap();
        assert_eq!(rx.recv().unwrap(), [1, 2, 3, 4]);
        assert!(read_stream(&wav[..45], &tx, &cancel).is_err());
        assert!(read_stream(&wav[..44], &tx, &cancel).is_err());
    }

    #[test]
    #[ignore = "requires an installed Qwen3-TTS voice pack, no playback"]
    fn local_conversation_voices() -> Result<()> {
        let mut previous = Vec::new();
        let chinese = "先别急，咱们看看任务日志。";
        for (name, style, text) in [
            ("serena", 0, chinese),
            ("serena", 1, chinese),
            ("vivian", 2, chinese),
            ("ryan", 0, "Let's take a look at your quest log."),
            ("aiden", 1, "Let's take a look at your quest log."),
            ("ono_anna", 2, "まずはクエストログを確認しましょう。"),
            ("sohee", 3, "먼저 퀘스트 목록을 확인해 볼까요?"),
        ] {
            let start = std::time::Instant::now();
            let (tx, rx) = mpsc::sync_channel(128);
            let cancel = AtomicBool::new(false);
            let pcm = thread::scope(|scope| -> Result<_> {
                let g = scope.spawn(move || generate(name, style, false, text, &cancel, tx));
                let mut pcm = Vec::new();
                for bytes in rx {
                    if pcm.is_empty() {
                        println!("{name} {style} first packet {:?}", start.elapsed());
                    }
                    pcm.extend(bytes);
                }
                g.join().unwrap()?;
                Ok(pcm)
            })?;
            println!("{} PCM bytes in {:?}", pcm.len(), start.elapsed());
            assert!(pcm.len() > 24_000 && pcm.iter().any(|&b| b != 0));
            assert_ne!(pcm, previous);
            previous = pcm;
        }
        Ok(())
    }
}
