use anyhow::{Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{
    io::Write,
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

const LISTEN: &str = r#"
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
Add-Type -AssemblyName System.Speech
$lang = [Globalization.CultureInfo]::GetCultureInfo($env:XIDENG_VOICE_LANG)
$recognizer = [System.Speech.Recognition.SpeechRecognitionEngine]::new($lang)
try {
  $recognizer.SetInputToDefaultAudioDevice()
  $recognizer.LoadGrammar([System.Speech.Recognition.DictationGrammar]::new())
  $recognizer.InitialSilenceTimeout = [TimeSpan]::FromSeconds(5)
  $recognizer.EndSilenceTimeout = [TimeSpan]::FromMilliseconds(700)
  $result = $recognizer.Recognize([TimeSpan]::FromSeconds(5))
  if ($result -and $result.Confidence -ge 0.35) { [Console]::WriteLine($result.Text) }
} finally { $recognizer.Dispose() }
"#;

const SPEAK: &str = r#"
$ErrorActionPreference = 'Stop'
[Console]::InputEncoding = [Text.UTF8Encoding]::new($false)
Add-Type -AssemblyName System.Speech
$synth = [System.Speech.Synthesis.SpeechSynthesizer]::new()
try {
  $lang = $env:XIDENG_VOICE_LANG
  $voice = $synth.GetInstalledVoices() | Where-Object { $_.Enabled -and $_.VoiceInfo.Culture.Name -eq $lang } | Select-Object -First 1
  if (-not $voice) { exit 3 }
  $synth.SelectVoice($voice.VoiceInfo.Name)
  $synth.SetOutputToDefaultAudioDevice()
  $synth.Speak([Console]::In.ReadToEnd())
} finally { $synth.Dispose() }
"#;

const PROBE: &str = r#"
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
Add-Type -AssemblyName System.Speech
$lang = [Globalization.CultureInfo]::GetCultureInfo($env:XIDENG_VOICE_LANG)
$synth = [System.Speech.Synthesis.SpeechSynthesizer]::new()
$recognizer = [System.Speech.Recognition.SpeechRecognitionEngine]::new($lang)
$stream = [IO.MemoryStream]::new()
try {
  $voice = $synth.GetInstalledVoices() | Where-Object { $_.Enabled -and $_.VoiceInfo.Culture.Name -eq $lang.Name } | Select-Object -First 1
  if (-not $voice) { exit 3 }
  $synth.SelectVoice($voice.VoiceInfo.Name)
  $synth.SetOutputToWaveStream($stream)
  $synth.Speak('你好，请问这个任务下一步怎么做？')
  $synth.SetOutputToNull()
  $stream.Position = 0
  $recognizer.LoadGrammar([System.Speech.Recognition.DictationGrammar]::new())
  $recognizer.SetInputToWaveStream($stream)
  $result = $recognizer.Recognize([TimeSpan]::FromSeconds(5))
  if (-not $result -or -not $result.Text.Contains('任务')) { exit 4 }
  [Console]::WriteLine($result.Text)
} finally {
  $recognizer.Dispose()
  $synth.Dispose()
  $stream.Dispose()
}
"#;

fn command(script: &str, language: &str) -> Command {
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

pub fn listen(language: &str, cancel: &AtomicBool) -> Result<String> {
    run(command(LISTEN, language), None, cancel, 14)
}

pub fn probe() -> Result<String> {
    run(command(PROBE, "zh-CN"), None, &AtomicBool::new(false), 15)
}

pub fn speak(text: &str, language: &str, cancel: &AtomicBool) -> Result<()> {
    let text: String = text.chars().take(350).collect();
    run(command(SPEAK, language), Some(&text), cancel, 45).map(|_| ())
}

fn run(
    mut command: Command,
    text: Option<&str>,
    cancel: &AtomicBool,
    timeout: u64,
) -> Result<String> {
    if text.is_some() {
        command.stdin(Stdio::piped());
    }
    let mut child = command.spawn()?;
    if let Some(text) = text
        && let Err(error) = child
            .stdin
            .take()
            .expect("piped stdin")
            .write_all(text.as_bytes())
    {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error.into());
    }
    let now = Instant::now();
    loop {
        if cancel.load(Ordering::Relaxed) || now.elapsed() >= Duration::from_secs(timeout) {
            let _ = child.kill();
            let _ = child.wait();
            bail!("语音已停止或超时");
        }
        if child.try_wait()?.is_some() {
            let output = child.wait_with_output()?;
            if !output.status.success() {
                bail!("本机语音不可用：请检查麦克风权限及所选语言的桌面语音识别/合成组件");
            }
            return Ok(String::from_utf8_lossy(&output.stdout)
                .trim()
                .chars()
                .take(500)
                .collect());
        }
        thread::sleep(Duration::from_millis(60));
    }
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
