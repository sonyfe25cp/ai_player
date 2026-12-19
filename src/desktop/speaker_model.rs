//! CPU-only CAM++ speaker embeddings for 16 kHz, mono microphone audio.
use super::voice;
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use sherpa_onnx::{SpeakerEmbeddingExtractor, SpeakerEmbeddingExtractorConfig};
use std::{
    fs::File,
    io::{BufRead, BufReader, Read},
    path::PathBuf,
    sync::Arc,
};

pub(super) type Extractor = dyn Fn(&[i16]) -> Result<Vec<f32>> + Send + Sync;
pub(super) const DIM: usize = 192;
// Bind stored profiles to the exact model, even across same-dimension upgrades.
pub(super) const MODEL_ID: &str =
    "53cab20ba8f2eb2f6e2d89ecc18e88ef3222169b61b4419cbc13666744a4574b";
const MODEL_SIZE: u64 = 28_281_165;

fn path() -> Result<PathBuf> {
    Ok(
        PathBuf::from(std::env::var_os("LOCALAPPDATA").context("无法定位本地应用目录")?)
            .join("Xideng/speaker-v1/campplus.onnx"),
    )
}

/// Quick presence check for the UI. Only load() can mark the model ready.
pub(super) fn installed() -> bool {
    path().is_ok_and(|p| {
        p.metadata()
            .is_ok_and(|m| m.is_file() && m.len() == MODEL_SIZE)
    })
}

fn verify(mut file: File) -> Result<()> {
    ensure!(
        file.metadata()?.len() == MODEL_SIZE,
        "声纹模型大小异常，请修复"
    );
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 128 * 1024];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    let digest: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    ensure!(digest == MODEL_ID, "声纹模型校验失败，请修复");
    Ok(())
}

/// File verification, initialization and inference all run off the UI and
/// microphone callback threads. Each utterance gets a fresh feature stream.
pub(super) fn load() -> Result<Arc<Extractor>> {
    let path = path()?;
    verify(File::open(&path).context("未找到本地声纹模型，请先安装")?)?;
    let model = SpeakerEmbeddingExtractor::create(&SpeakerEmbeddingExtractorConfig {
        model: Some(path.to_str().context("声纹模型路径无效")?.into()),
        num_threads: 2,
        ..Default::default()
    })
    .context("无法加载本地声纹模型")?;
    ensure!(model.dim() == DIM as i32, "声纹模型维度错误，请修复");
    Ok(Arc::new(move |pcm| {
        ensure!(!pcm.is_empty(), "没有可用的声纹音频");
        let stream = model.create_stream().context("无法创建声纹识别流")?;
        let samples: Vec<_> = pcm.iter().map(|&n| f32::from(n) / 32768.0).collect();
        stream.accept_waveform(16_000, &samples);
        stream.input_finished();
        ensure!(
            model.is_ready(&stream),
            voice::UnclearSpeech("说话时间太短，无法核对声纹。")
        );
        let mut embedding = model.compute(&stream).context("本地声纹提取失败")?;
        let norm = embedding.iter().map(|x| x * x).sum::<f32>().sqrt();
        ensure!(
            norm.is_finite() && norm > f32::EPSILON,
            voice::UnclearSpeech("未提取到清晰声纹。")
        );
        for x in &mut embedding {
            *x /= norm;
        }
        Ok(embedding)
    }))
}

pub(super) fn install(mut progress: impl FnMut(String)) -> Result<()> {
    let script = include_str!("../../scripts/install-speaker.ps1");
    let mut child = voice::command(script.trim_start_matches('\u{feff}'), "")
        .spawn()
        .context("无法启动声纹模型安装程序")?;
    let mut error = "声纹模型安装失败，请检查网络和磁盘空间。".to_owned();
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
