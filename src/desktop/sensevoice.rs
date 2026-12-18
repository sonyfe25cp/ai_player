//! Local, CPU-only SenseVoice. One initialized recognizer is shared by all
//! utterances in the selected language. No audio ever goes to the installer.
use super::voice;
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use sherpa_onnx::{OfflineRecognizer, OfflineRecognizerConfig, OfflineSenseVoiceModelConfig};
use std::{
    fs::File,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    sync::Arc,
};

pub(super) type Decoder = dyn Fn(&[i16]) -> Result<String> + Send + Sync;

fn verified_path(dir: &Path, name: &str, expected: &str) -> Result<String> {
    let path = dir.join(name);
    let mut file = File::open(&path).with_context(|| format!("未找到 SenseVoice 文件 {name}"))?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 128 * 1024];
    loop {
        let n = file.read(&mut buffer).context("读取本地语音模型失败")?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    ensure!(
        hash.finalize()
            .iter()
            .zip(expected.as_bytes().chunks_exact(2))
            .all(|(byte, pair)| format!("{byte:02x}").as_bytes() == pair)
            && expected.len() == 64,
        "SenseVoice 文件 {name} 校验失败，请重新安装"
    );
    Ok(path.to_str().context("模型路径无效")?.to_owned())
}

/// Run only on a worker, including file validation and ONNX initialization.
pub(super) fn load(language: &str) -> Result<Arc<Decoder>> {
    let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA").context("无法定位本地应用目录")?)
        .join("Xideng/sensevoice-v1");
    let mut config = OfflineRecognizerConfig::default();
    config.model_config.sense_voice = OfflineSenseVoiceModelConfig {
        model: Some(verified_path(
            &dir,
            "model.int8.onnx",
            "c71f0ce00bec95b07744e116345e33d8cbbe08cef896382cf907bf4b51a2cd51",
        )?),
        language: Some(
            match language {
                "en-US" => "en",
                "zh-CN" => "zh",
                _ => anyhow::bail!("不支持的转写语言"),
            }
            .into(),
        ),
        use_itn: true,
    };
    config.model_config.tokens = Some(verified_path(
        &dir,
        "tokens.txt",
        "f449eb28dc567533d7fa59be34e2abca8784f771850c78a47fb731a31429a1dc",
    )?);
    config.model_config.provider = Some("cpu".into());
    config.model_config.num_threads = 2;
    let recognizer = OfflineRecognizer::create(&config).context("无法加载本地 SenseVoice 模型")?;
    Ok(Arc::new(move |pcm| {
        let peak = pcm.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
        let gain = (12_000.0 / f32::from(peak.max(1))).clamp(1.0, 8.0) / 32768.0;
        let samples: Vec<_> = pcm.iter().map(|&s| f32::from(s) * gain).collect();
        let stream = recognizer.create_stream();
        stream.accept_waveform(16_000, &samples);
        recognizer.decode(&stream);
        let result = stream.get_result().context("SenseVoice 未返回转写结果")?;
        let text = result.text.trim();
        ensure!(
            text.chars().any(char::is_alphanumeric),
            voice::UnclearSpeech("听到了声音，但未识别出清晰语句。请靠近麦克风再说一次。")
        );
        Ok(text.chars().take(500).collect())
    }))
}

pub(super) fn install(mut progress: impl FnMut(String)) -> Result<()> {
    let script = include_str!("../../scripts/install-sensevoice.ps1");
    let mut child = voice::command(script.trim_start_matches('\u{feff}'), "")
        .spawn()
        .context("无法启动 SenseVoice 安装程序")?;
    let mut error = "安装失败，请检查网络和磁盘空间。".to_owned();
    for line in BufReader::new(child.stdout.take().expect("piped stdout"))
        .lines()
        .map_while(Result::ok)
    {
        if line.starts_with("安装失败") {
            error.clone_from(&line);
        }
        progress(line);
    }
    ensure!(child.wait()?.success(), "{error}");
    Ok(())
}
