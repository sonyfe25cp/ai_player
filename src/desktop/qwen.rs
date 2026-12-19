//! One private Qwen3-TTS worker per selected voice and style. No listening
//! sockets or temporary audio files. The GUI never waits on model loading.
mod process;
use super::{audio, egui, settings_path, voice};
use anyhow::{Context, Result, bail, ensure};
use std::{
    io::Read,
    os::windows::process::CommandExt,
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        Arc, Mutex, TryLockError,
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
];

// Style is independent of speaker identity. Keep instructions ASCII because
// the Windows CLI receives argv in the active code page; stdin is UTF-8.
pub(super) const STYLES: &[(&str, &str)] = &[
    (
        "亲切聊天",
        "Speak Mandarin warmly and naturally, like chatting with a close friend while playing a game. Relaxed, expressive, with a gentle smile and short natural pauses.",
    ),
    (
        "轻声陪伴",
        "Speak Mandarin in a soft, reassuring, intimate conversational tone. Sound calm and caring, with gentle changes of pitch.",
    ),
    (
        "元气鼓励",
        "Speak Mandarin with a cheerful smile and lively, playful intonation, like encouraging a teammate. Sound genuinely excited.",
    ),
    (
        "干练提醒",
        "Speak Mandarin clearly and briskly to a teammate in the middle of a game. Keep a focused, calm tone and emphasize the key words.",
    ),
];

fn folder() -> Option<PathBuf> {
    Some(settings_path()?.with_file_name("qwen3-tts-v1"))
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

fn command(speaker: &str, style: usize) -> Result<Command> {
    ensure!(
        VOICES.iter().any(|v| v.0 == speaker),
        "请选择有效的千问音色"
    );
    let instruction = STYLES.get(style).context("请选择有效的说话风格")?.1;
    let dir = folder().context("找不到千问语音目录")?;
    let mut command = Command::new(dir.join(EXE));
    command
        .current_dir(dir)
        .args([
            "--model",
            TALKER,
            "--codec",
            CODEC,
            "--lang",
            "chinese",
            "--speaker",
            speaker,
            "--instruct",
            instruction,
            "--codec-chunk-dur",
            "0.32",
            "--stream-by-line",
            "--format",
            "wav16",
            "--seed",
            "42",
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
    text: &str,
    cancel: &AtomicBool,
    packets: mpsc::SyncSender<Vec<u8>>,
) -> Result<()> {
    let command = command(speaker, style)?;
    let text = line(text);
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

const WARMING: u8 = 0;
const READY: u8 = 1;
const STOPPED: u8 = 2;
const INTERRUPTED: u8 = 3;

struct Shared {
    process: Mutex<Option<process::Process>>,
    state: AtomicU8,
    stop: AtomicBool,
}

pub(super) struct Resident {
    speaker: String,
    style: usize,
    shared: Arc<Shared>,
}

impl Resident {
    pub(super) fn prepare(speaker: &str, style: usize, ctx: &egui::Context) -> Arc<Self> {
        let shared = Arc::new(Shared {
            process: Mutex::new(None),
            state: AtomicU8::new(WARMING),
            stop: AtomicBool::new(false),
        });
        let current = Arc::new(Self {
            speaker: speaker.into(),
            style,
            shared: shared.clone(),
        });
        let speaker = speaker.to_owned();
        let ctx = ctx.clone();
        thread::spawn(move || {
            // Run the whole first inference, including the codec and its tail.
            // Warming with an empty prompt would only load the model weights.
            let warmed = (|| -> Result<process::Process> {
                let mut process = process::Process::spawn(&speaker, style)?;
                process.generate("你好。", &shared.stop, |_| Ok(()))?;
                Ok(process)
            })();
            let ready = warmed.is_ok();
            if let Ok(mut slot) = shared.process.lock() {
                *slot = warmed.ok();
            }
            shared
                .state
                .store(if ready { READY } else { STOPPED }, Ordering::Release);
            ctx.request_repaint();
        });
        current
    }

    pub(super) fn matches(&self, speaker: &str, style: usize) -> bool {
        self.speaker == speaker
            && self.style == style
            && self.shared.state.load(Ordering::Acquire) != INTERRUPTED
    }

    pub(super) fn status(&self) -> &'static str {
        match self.shared.state.load(Ordering::Acquire) {
            READY => "本机千问已预热",
            WARMING => "正在预热本机千问…",
            _ => "千问将在下次播报时重新加载",
        }
    }

    fn stream(
        &self,
        text: &str,
        cancel: &AtomicBool,
        packets: mpsc::SyncSender<Vec<u8>>,
    ) -> Result<()> {
        let start = Instant::now();
        let mut slot = loop {
            ensure!(!cancel.load(Ordering::Relaxed), "语音已取消");
            ensure!(start.elapsed() < Duration::from_secs(25), "千问预热超时");
            if self.shared.state.load(Ordering::Acquire) != WARMING {
                match self.shared.process.try_lock() {
                    Ok(lock) => break lock,
                    Err(TryLockError::Poisoned(_)) => bail!("千问预热进程异常"),
                    Err(TryLockError::WouldBlock) => {}
                }
            }
            thread::sleep(Duration::from_millis(10));
        };
        let text = line(text);
        ensure!(!text.is_empty(), "朗读内容为空");
        let mut emitted = false;
        let result = (|| -> Result<()> {
            if !slot.as_mut().is_some_and(process::Process::alive) {
                *slot = Some(process::Process::spawn(&self.speaker, self.style)?);
            }
            slot.as_mut()
                .context("千问未就绪")?
                .generate(&text, cancel, |pcm| {
                    packets
                        .send(pcm)
                        .map_err(|_| anyhow::anyhow!("播放已停止"))?;
                    emitted = true;
                    Ok(())
                })
        })();
        if result.is_err() {
            // A cancelled sentence can leave a partial WAV in either pipe.
            // Never give the next request the old process in that situation.
            *slot = None;
            let cancelled = cancel.load(Ordering::Relaxed);
            self.shared.state.store(
                if cancelled { INTERRUPTED } else { STOPPED },
                Ordering::Release,
            );
            if !emitted && !cancelled {
                return generate(&self.speaker, self.style, &text, cancel, packets);
            }
        } else {
            self.shared.state.store(READY, Ordering::Release);
        }
        result
    }
}

impl Drop for Resident {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
    }
}

pub(super) fn speak(
    speaker: &str,
    style: usize,
    resident: Option<&Resident>,
    text: &str,
    cancel: &AtomicBool,
) -> Result<()> {
    let (tx, rx) = mpsc::sync_channel(16);
    thread::scope(|scope| {
        let generator = scope.spawn(
            move || match resident.filter(|r| r.matches(speaker, style)) {
                Some(r) => r.stream(text, cancel, tx),
                None => generate(speaker, style, text, cancel, tx),
            },
        );
        let played = audio::play_stream(rx, 24_000, cancel);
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
    fn only_an_interrupted_session_is_automatically_rewarmed() {
        let resident = Resident {
            speaker: "serena".into(),
            style: 0,
            shared: Arc::new(Shared {
                process: Mutex::new(None),
                state: AtomicU8::new(WARMING),
                stop: AtomicBool::new(false),
            }),
        };
        for state in [WARMING, READY, STOPPED] {
            resident.shared.state.store(state, Ordering::Release);
            assert!(resident.matches("serena", 0));
            assert!(!resident.matches("serena", 1));
            assert!(!resident.matches("vivian", 0));
        }
        resident.shared.state.store(INTERRUPTED, Ordering::Release);
        assert!(!resident.matches("serena", 0));
        assert_eq!(line("甲\r\n乙\0丙"), "甲  乙 丙");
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
        for (name, style) in [("serena", 0), ("serena", 1), ("vivian", 2)] {
            let start = std::time::Instant::now();
            let (tx, rx) = mpsc::sync_channel(128);
            let cancel = AtomicBool::new(false);
            let pcm = thread::scope(|scope| -> Result<_> {
                let g = scope.spawn(move || {
                    generate(name, style, "先别急，咱们看看任务日志。", &cancel, tx)
                });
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
