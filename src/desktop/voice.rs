use anyhow::{Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{
    io::{Read, Write},
    os::windows::process::CommandExt,
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use windows::Win32::UI::{
    Input::KeyboardAndMouse::{
        MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey, VK_F8,
    },
    WindowsAndMessaging::{MSG, PM_REMOVE, PeekMessageW, WM_HOTKEY},
};

const SETUP: &str = r#"
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
try { Add-Type -AssemblyName System.Speech } catch { exit 2 }
$lang = $env:XIDENG_VOICE_LANG
$format = [System.Speech.AudioFormat.SpeechAudioFormatInfo]::new(
  16000,
  [System.Speech.AudioFormat.AudioBitsPerSample]::Sixteen,
  [System.Speech.AudioFormat.AudioChannel]::Mono
)
"#;

const RECOGNIZERS: &str = r#"
[System.Speech.Recognition.SpeechRecognitionEngine]::InstalledRecognizers() |
  ForEach-Object { [Console]::WriteLine($_.Culture.Name) }
"#;

const TRANSCRIBE: &str = r#"
$stream = [IO.MemoryStream]::new()
$recognizer = $null
try {
  [Console]::OpenStandardInput().CopyTo($stream)
  $stream.Position = 0
  $pack = [System.Speech.Recognition.SpeechRecognitionEngine]::InstalledRecognizers() |
    Where-Object { $_.Culture.Name -eq $lang } | Select-Object -First 1
  if (-not $pack) { exit 4 }
  $recognizer = [System.Speech.Recognition.SpeechRecognitionEngine]::new($pack)
  $recognizer.SetInputToAudioStream($stream, $format)
  $recognizer.LoadGrammar([System.Speech.Recognition.DictationGrammar]::new())
  $recognizer.EndSilenceTimeout = [TimeSpan]::FromMilliseconds(700)
  $result = $recognizer.Recognize([TimeSpan]::FromSeconds(5))
  if (-not $result -or [string]::IsNullOrWhiteSpace($result.Text)) { exit 5 }
  if ($result.Confidence -lt 0.35) { exit 6 }
  [Console]::WriteLine($result.Text)
} finally {
  if ($recognizer) { $recognizer.Dispose() }
  $stream.Dispose()
}
"#;

const SPEAK: &str = r#"
[Console]::InputEncoding = [Text.UTF8Encoding]::new($false)
$synth = [System.Speech.Synthesis.SpeechSynthesizer]::new()
try {
  $voice = $synth.GetInstalledVoices() | Where-Object { $_.Enabled -and $_.VoiceInfo.Culture.Name -eq $lang } | Select-Object -First 1
  if (-not $voice) { exit 3 }
  $synth.SelectVoice($voice.VoiceInfo.Name)
  $synth.SetOutputToDefaultAudioDevice()
  $synth.Speak([Console]::In.ReadToEnd())
} finally { $synth.Dispose() }
"#;

const SYNTHESIZE_SAMPLE: &str = r#"
$synth = [System.Speech.Synthesis.SpeechSynthesizer]::new()
$stream = [IO.MemoryStream]::new()
try {
  $voice = $synth.GetInstalledVoices() | Where-Object { $_.Enabled -and $_.VoiceInfo.Culture.Name -eq $lang } | Select-Object -First 1
  if (-not $voice) { exit 3 }
  $synth.SelectVoice($voice.VoiceInfo.Name)
  $synth.SetOutputToAudioStream($stream, $format)
  $synth.Speak('你好，请问这个任务下一步怎么做？')
  $synth.SetOutputToNull()
  $stream.Position = 0
  $stream.CopyTo([Console]::OpenStandardOutput())
} finally {
  $synth.Dispose()
  $stream.Dispose()
}
"#;

pub(super) fn command(script: &str, language: &str) -> Command {
    let bytes: Vec<_> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let root = std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into());
    let mut command = Command::new(
        std::path::PathBuf::from(root).join("System32/WindowsPowerShell/v1.0/powershell.exe"),
    );
    command
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-EncodedCommand",
            &STANDARD.encode(bytes),
        ])
        .env("XIDENG_VOICE_LANG", language)
        .creation_flags(0x08000000)
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .stdin(Stdio::null());
    command
}

pub fn recognizers() -> Result<Vec<String>> {
    let bytes = run(
        command(&[SETUP, RECOGNIZERS].concat(), ""),
        None,
        &AtomicBool::new(false),
        10,
        "查询识别语言",
    )?;
    let mut languages: Vec<_> = String::from_utf8_lossy(&bytes)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect();
    languages.sort();
    languages.dedup();
    Ok(languages)
}

/// Transcribe a single utterance of 16 kHz mono PCM, without opening a device.
pub fn transcribe(samples: &[i16], language: &str, cancel: &AtomicBool) -> Result<String> {
    ensure!(!cancel.load(Ordering::Relaxed), "语音已取消");
    ensure!(!samples.is_empty(), "没有收到语音，请再说一次");
    let pcm: Vec<_> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
    let bytes = run(
        command(&[SETUP, TRANSCRIBE].concat(), language),
        Some(&pcm),
        cancel,
        15,
        "语音转写",
    )?;
    let text = String::from_utf8_lossy(&bytes)
        .trim()
        .chars()
        .take(500)
        .collect::<String>();
    ensure!(!text.is_empty(), "没有识别出语音，请再说一次");
    Ok(text)
}

pub(super) fn synthetic_sample() -> Result<Vec<i16>> {
    let cancel = AtomicBool::new(false);
    let bytes = run(
        command(&[SETUP, SYNTHESIZE_SAMPLE].concat(), "zh-CN"),
        None,
        &cancel,
        15,
        "合成测试语音",
    )?;
    ensure!(
        !bytes.is_empty() && bytes.len().is_multiple_of(2),
        "合成测试语音的 PCM 格式无效"
    );
    Ok(bytes
        .chunks_exact(2)
        .map(|s| i16::from_le_bytes([s[0], s[1]]))
        .collect())
}

pub fn speak(text: &str, language: &str, cancel: &AtomicBool) -> Result<()> {
    run(
        command(&[SETUP, SPEAK].concat(), language),
        Some(text.as_bytes()),
        cancel,
        45,
        "语音播报",
    )
    .map(|_| ())
}

fn run(
    command: Command,
    input: Option<&[u8]>,
    cancel: &AtomicBool,
    timeout: u64,
    operation: &str,
) -> Result<Vec<u8>> {
    run_stream(
        command,
        input,
        cancel,
        timeout,
        operation,
        |code| match code {
            Some(0) => Ok(()),
            Some(2) => bail!("本机缺少 Windows 桌面语音组件 System.Speech"),
            Some(3) => bail!("未安装所选语言的 Windows 桌面语音合成包"),
            Some(4) => bail!("未安装所选语言的 Windows 桌面语音识别包"),
            Some(5) => bail!("没有识别出语音，请再说一次"),
            Some(6) => bail!("语音识别置信度过低，请靠近麦克风重说或改用文字"),
            _ => bail!("{operation}失败，请检查 Windows 桌面语音组件"),
        },
        |stdout| {
            const LIMIT: u64 = 1024 * 1024;
            let mut output = Vec::new();
            stdout.take(LIMIT + 1).read_to_end(&mut output)?;
            ensure!(
                output.len() <= LIMIT as usize,
                "{operation}结果超出大小限制"
            );
            Ok(output)
        },
    )
}

pub(super) fn run_stream<T: Send>(
    mut command: Command,
    input: Option<&[u8]>,
    cancel: &AtomicBool,
    timeout: u64,
    operation: &str,
    check_status: impl FnOnce(Option<i32>) -> Result<()>,
    read: impl FnOnce(std::process::ChildStdout) -> Result<T> + Send,
) -> Result<T> {
    ensure!(!cancel.load(Ordering::Relaxed), "语音已取消");
    if input.is_some() {
        command.stdin(Stdio::piped());
    }
    let mut child = command
        .spawn()
        .map_err(|_| anyhow::anyhow!("无法启动{operation}，请检查本机语音组件"))?;
    let started = Instant::now();
    // PCM in either direction can exceed a Windows pipe buffer. Keep the
    // watchdog independent of both pipes, and kill the child before joining.
    thread::scope(|scope| {
        let writer = input.map(|bytes| {
            let mut stdin = child.stdin.take().expect("piped stdin");
            scope.spawn(move || stdin.write_all(bytes))
        });
        let stdout = child.stdout.take().expect("piped stdout");
        let reader = scope.spawn(move || read(stdout));
        let status = loop {
            let cancelled = cancel.load(Ordering::Relaxed);
            let timed_out = started.elapsed() >= Duration::from_secs(timeout);
            if !cancelled && !timed_out {
                match child.try_wait() {
                    Ok(Some(status)) => break status,
                    Ok(None) => {
                        thread::sleep(Duration::from_millis(30));
                        continue;
                    }
                    Err(_) => {}
                }
            }
            let _ = child.kill();
            let _ = child.wait();
            ensure!(!cancelled, "语音已取消");
            ensure!(!timed_out, "{operation}超时，请重试");
            bail!("{operation}失败，无法检查语音进程");
        };
        check_status(status.code())?;
        if let Some(writer) = writer {
            ensure!(
                matches!(writer.join(), Ok(Ok(()))),
                "{operation}失败，无法传入语音数据"
            );
        }
        reader
            .join()
            .map_err(|_| anyhow::anyhow!("{operation}失败，无法读取语音结果"))?
    })
}

pub struct Hotkey(Arc<AtomicBool>);

impl Hotkey {
    pub fn start(events: mpsc::SyncSender<()>, context: eframe::egui::Context) -> Result<Self> {
        let stopped = Arc::new(AtomicBool::new(false));
        let stopping = stopped.clone();
        let (ready, registered) = mpsc::sync_channel(1);
        thread::spawn(move || unsafe {
            let result = RegisterHotKey(
                None,
                1,
                MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
                u32::from(VK_F8.0),
            );
            let ok = result.is_ok();
            if ready.send(result).is_ok() && ok {
                let mut message = MSG::default();
                while !stopping.load(Ordering::Relaxed) {
                    while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                        if message.message == WM_HOTKEY && events.try_send(()).is_ok() {
                            context.request_repaint();
                        }
                    }
                    thread::sleep(Duration::from_millis(65));
                }
            }
            if ok {
                let _ = UnregisterHotKey(None, 1);
            }
        });
        registered.recv()??;
        Ok(Self(stopped))
    }
}

impl Drop for Hotkey {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stalled_pcm_pipe_does_not_block_cancellation() {
        let cancel = AtomicBool::new(false);
        let started = Instant::now();
        let err = thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(180));
                cancel.store(true, Ordering::Relaxed);
            });
            // Intentionally never read the input, which exceeds pipe capacity.
            run(
                command("[Threading.Thread]::Sleep(10000)", ""),
                Some(&vec![0; 256 * 1024]),
                &cancel,
                8,
                "语音转写",
            )
            .unwrap_err()
        });
        assert!(err.to_string().contains("取消"));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn transcription_rejects_empty_or_cancelled_audio_before_spawning() {
        assert!(transcribe(&[], "zh-CN", &AtomicBool::new(false)).is_err());
        let err = transcribe(&[1, 2], "zh-CN", &AtomicBool::new(true)).unwrap_err();
        assert!(err.to_string().contains("取消"));
    }
}
