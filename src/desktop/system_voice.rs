//! OneCore speech synthesis. Only plain metadata and WAV bytes leave the worker.
use anyhow::{Context, Result, bail, ensure};
use std::{
    sync::{
        LazyLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use windows::{
    Media::SpeechSynthesis::{SpeechSynthesizer, VoiceGender},
    Storage::Streams::DataReader,
    Win32::System::Com::CoIncrementMTAUsage,
    core::HSTRING,
};

#[derive(Clone, Debug)]
pub(super) struct Voice {
    pub id: String,
    pub name: String,
    pub language: String,
    pub female: bool,
}

fn init() -> Result<()> {
    // windows-rs caches agile WinRT factories for the life of the process.
    // Keep the MTA alive for the same lifetime, including between short-lived
    // speech workers, or a cached voice factory can outlive its apartment.
    static MTA: LazyLock<windows::core::Result<()>> =
        LazyLock::new(|| unsafe { CoIncrementMTAUsage() }.map(|_| ()));
    MTA.clone().context("无法初始化 Windows 语音组件")
}

pub(super) fn voices() -> Result<Vec<Voice>> {
    init()?;
    let mut voices = Vec::new();
    for info in SpeechSynthesizer::AllVoices().context("无法读取 Windows 音色列表")? {
        voices.push(Voice {
            id: info.Id()?.to_string(),
            name: info.DisplayName()?.to_string(),
            language: info.Language()?.to_string(),
            female: info.Gender()? == VoiceGender::Female,
        });
    }
    voices.sort_by_key(|v| {
        (
            !v.language.starts_with("zh-"),
            v.language != "zh-CN",
            !v.female,
        )
    });
    Ok(voices)
}

// The UI joins the speech worker when interrupted. Do not block on WinRT's
// join() or keep waiting for a canceled operation to acknowledge cancellation.
fn wait<T>(
    receiver: mpsc::Receiver<windows::core::Result<T>>,
    cancel: &AtomicBool,
    abort: impl FnOnce() -> windows::core::Result<()>,
) -> Result<T> {
    let start = Instant::now();
    loop {
        let cancelled = cancel.load(Ordering::Relaxed);
        if cancelled || start.elapsed() >= Duration::from_secs(15) {
            let _ = abort();
            ensure!(!cancelled, "语音已取消");
            bail!("Windows 语音合成超时，请重试");
        }
        match receiver.recv_timeout(Duration::from_millis(20)) {
            Ok(result) => return result.context("Windows 语音合成失败，请检查所选音色"),
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => bail!("Windows 语音合成已中断"),
        }
    }
}

pub(super) fn synthesize(id: &str, text: &str, cancel: &AtomicBool) -> Result<Vec<u8>> {
    ensure!(!cancel.load(Ordering::Relaxed), "语音已取消");
    ensure!(!text.trim().is_empty(), "没有可播报的文字");
    init()?;
    let voice = SpeechSynthesizer::AllVoices()?
        .into_iter()
        .find(|v| v.Id().is_ok_and(|key| key == id))
        .context("所选 Windows 音色不可用，请重新选择")?;
    let synth = SpeechSynthesizer::new().context("无法启动 Windows 语音合成")?;
    synth
        .SetVoice(&voice)
        .context("无法使用所选 Windows 音色")?;
    let operation = synth.SynthesizeTextToStreamAsync(&HSTRING::from(text))?;
    let (tx, rx) = mpsc::channel();
    operation.when(move |result| {
        let _ = tx.send(result);
    })?;
    let stream = wait(rx, cancel, || operation.Cancel())?;
    let size = stream.Size()?;
    ensure!(
        (44..=16 * 1024 * 1024).contains(&size),
        "合成的音频大小异常"
    );
    let reader = DataReader::CreateDataReader(&stream)?;
    let load = reader.LoadAsync(size as u32)?;
    let (tx, rx) = mpsc::channel();
    load.when(move |result| {
        let _ = tx.send(result);
    })?;
    let count = wait(rx, cancel, || load.Cancel())?;
    ensure!(u64::from(count) == size, "合成的音频不完整");
    let mut wav = vec![0; count as usize];
    reader.ReadBytes(&mut wav)?;
    ensure!(!cancel.load(Ordering::Relaxed), "语音已取消");
    ensure!(
        wav.starts_with(b"RIFF") && &wav[8..12] == b"WAVE",
        "Windows 未返回 WAV 音频"
    );
    Ok(wav)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_synthesis_does_not_require_a_voice() {
        let err = synthesize("missing", "你好", &AtomicBool::new(true)).unwrap_err();
        assert!(err.to_string().contains("取消"));
    }

    #[test]
    fn interrupt_aborts_an_unfinished_operation() {
        let (_tx, rx) = mpsc::channel::<windows::core::Result<()>>();
        let mut aborted = false;
        let result = wait(rx, &AtomicBool::new(true), || {
            aborted = true;
            Ok(())
        });
        assert!(aborted && result.is_err());
    }

    #[test]
    #[ignore = "requires installed Windows voices, no audio playback"]
    fn synthesize_installed_voices_in_memory() -> Result<()> {
        let voices = voices()?;
        ensure!(!voices.is_empty(), "请先安装 Windows 语音包");
        for voice in voices {
            let sample = if voice.language.starts_with("zh-") {
                "你好，我是溪灯，今天想去哪里冒险呀？"
            } else {
                "Hello, let's go on an adventure!"
            };
            let wav = synthesize(&voice.id, sample, &AtomicBool::new(false))?;
            let (pcm, rate) = super::super::audio::wav_pcm(&wav)?;
            println!(
                "{} ({}): {} Hz, {} PCM bytes",
                voice.name,
                voice.language,
                rate,
                pcm.len()
            );
            assert!((8_000..=96_000).contains(&rate));
            assert!(pcm.len() > 1024 && pcm.len().is_multiple_of(2));
            assert!(pcm.iter().any(|&byte| byte != 0));
        }
        Ok(())
    }
}
