//! Local character packs are data only. The desktop owns consent and playback.
//! No user-supplied executable, URL, credentials or reference audio are needed.
use anyhow::{Context, Result, bail, ensure};
use reqwest::{Client, StatusCode, redirect::Policy};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::HashSet,
    fs::File,
    io::{ErrorKind, Read},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use tokio::{runtime::Builder, time};

const MAX_MANIFEST: usize = 64 * 1024;
const MAX_AUDIO: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalVoice {
    pub id: String,
    pub name: String,
    pub locale: String,
    pub port: u16,
    pub model: String,
    pub voice: String,
}

pub fn load(path: &Path) -> Result<Vec<LocalVoice>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err).context("无法打开本地角色语音配置"),
    };
    let mut bytes = Vec::new();
    file.take(MAX_MANIFEST as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= MAX_MANIFEST, "本地角色语音配置超过 64 KiB");
    let voices: Vec<LocalVoice> =
        serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes))
            .context("本地角色语音配置格式错误")?;
    ensure!(voices.len() <= 64, "最多支持 64 个本地角色音色");
    let mut ids = HashSet::new();
    for voice in &voices {
        voice.validate()?;
        ensure!(ids.insert(&voice.id), "本地角色 ID 重复");
    }
    Ok(voices)
}

impl LocalVoice {
    fn validate(&self) -> Result<()> {
        let token = |s: &str| {
            s.starts_with(char::is_alphanumeric)
                && s.chars().all(|c| c.is_alphanumeric() || "._-".contains(c))
        };
        ensure!(
            self.id.len() <= 48 && self.id.is_ascii() && token(&self.id),
            "本地角色 ID 无效"
        );
        ensure!(
            self.name.contains(char::is_alphanumeric)
                && self.name.trim() == self.name
                && self.name.chars().count() <= 40
                && self
                    .name
                    .chars()
                    .all(|c| c.is_alphanumeric() || " ._-·（）()".contains(c)),
            "本地角色名称无效"
        );
        ensure!(
            crate::voice_packs::find(&self.locale).is_some(),
            "本地角色语种无效"
        );
        ensure!(self.port >= 1024, "本地角色语音端口无效");
        ensure!(
            self.model.len() <= 96 && self.model.split('/').all(token),
            "本地角色模型无效"
        );
        ensure!(
            self.voice.len() <= 96 && token(&self.voice),
            "本地角色音色无效"
        );
        Ok(())
    }

    /// Run on the speech worker. Interrupt even when the server has sent no bytes.
    pub fn synthesize(&self, text: &str, cancel: &AtomicBool) -> Result<Vec<u8>> {
        ensure!(!cancel.load(Ordering::Relaxed), "语音已取消");
        self.validate()?;
        ensure!(
            !text.trim().is_empty() && text.chars().count() <= 350,
            "本地角色播报文字为空或超过 350 字"
        );
        let runtime = Builder::new_current_thread().enable_all().build()?;
        runtime.block_on(async {
            tokio::select! {
                biased;
                _ = async {
                    while !cancel.load(Ordering::Relaxed) {
                        time::sleep(Duration::from_millis(20)).await;
                    }
                } => bail!("语音已取消"),
                result = time::timeout(Duration::from_secs(45), self.request(text, cancel)) =>
                    result.context("本地角色语音合成超时")?,
            }
        })
    }

    async fn request(&self, text: &str, cancel: &AtomicBool) -> Result<Vec<u8>> {
        let client = Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(2))
            .build()?;
        let url = format!("http://127.0.0.1:{}/v1/audio/speech", self.port);
        ensure!(!cancel.load(Ordering::Relaxed), "语音已取消");
        let mut response = client
            .post(url)
            .json(&json!({
                "model": self.model, "voice": self.voice, "input": text, "response_format": "wav"
            }))
            .send()
            .await
            .context("无法连接本地角色语音服务")?;
        ensure!(
            response.status() == StatusCode::OK,
            "本地角色语音服务返回 HTTP {}",
            response.status().as_u16()
        );
        ensure!(
            response
                .content_length()
                .is_none_or(|len| len <= MAX_AUDIO as u64),
            "本地语音响应过大"
        );
        let mut wav = Vec::new();
        while let Some(chunk) = response.chunk().await.context("本地语音传输中断")? {
            ensure!(!cancel.load(Ordering::Relaxed), "语音已取消");
            ensure!(wav.len() + chunk.len() <= MAX_AUDIO, "本地语音响应过大");
            wav.extend_from_slice(&chunk);
        }
        validate_wav(&wav)?;
        ensure!(!cancel.load(Ordering::Relaxed), "语音已取消");
        Ok(wav)
    }
}

// Accept extra RIFF metadata, including odd-sized padded chunks, but never
// streaming placeholder lengths or multiple competing format/data chunks.
fn validate_wav(wav: &[u8]) -> Result<()> {
    let u32le = |bytes: &[u8]| u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize;
    ensure!(
        wav.len() >= 44
            && wav.starts_with(b"RIFF")
            && &wav[8..12] == b"WAVE"
            && u32le(&wav[4..]) == wav.len() - 8,
        "请提供完整的 WAV 音频"
    );
    let mut chunks = &wav[12..];
    let mut rate = None;
    let mut audio = false;
    while !chunks.is_empty() {
        ensure!(chunks.len() >= 8, "WAV 区块头不完整");
        let len = u32le(&chunks[4..]);
        let payload = &chunks[8..];
        ensure!(len <= payload.len(), "WAV 区块不完整");
        match &chunks[..4] {
            b"fmt " => {
                ensure!(
                    rate.is_none()
                        && len >= 16
                        && payload[..4] == [1, 0, 1, 0]
                        && payload[12..16] == [2, 0, 16, 0],
                    "仅支持 PCM16 单声道 WAV"
                );
                let hz = u32le(&payload[4..]);
                ensure!(
                    (8_000..=96_000).contains(&hz) && u32le(&payload[8..]) == hz * 2,
                    "WAV 采样率无效"
                );
                rate = Some(hz);
            }
            b"data" => {
                let hz = rate.context("WAV 缺少格式信息")?;
                ensure!(
                    !audio && len > 0 && len.is_multiple_of(2) && len <= hz * 2 * 180,
                    "WAV 音频长度无效"
                );
                audio = true;
            }
            _ => {}
        }
        chunks = payload.get(len + len % 2..).context("WAV 填充字节不完整")?;
    }
    ensure!(audio, "WAV 缺少音频数据");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, response::Redirect, routing::post};
    use std::{fs, sync::Arc};
    use tokio::{net::TcpListener, task};

    const VOICE: &str = r#"{"id":"demo","name":"本机演示","locale":"zh-CN","port":8772,"model":"my/tts-1.0","voice":"demo"}"#;

    fn voice() -> LocalVoice {
        serde_json::from_str(VOICE).unwrap()
    }

    fn wav() -> Vec<u8> {
        b"RIFF\x28\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\xc0\x5d\0\0\x80\xbb\0\0\x02\0\x10\0data\x04\0\0\0\x01\0\x02\0".to_vec()
    }

    #[test]
    fn loads_only_bounded_unambiguous_local_profiles() -> Result<()> {
        let path = std::env::temp_dir().join(format!("xideng-voices-{}.json", std::process::id()));
        use std::io::Write;
        File::create_new(&path)?.write_all(format!("\u{feff}[{VOICE}]").as_bytes())?;
        assert_eq!(load(&path)?, [voice()]);
        for invalid in [
            " ".repeat(MAX_MANIFEST + 1),
            format!("[{}]", [VOICE; 65].join(",")),
            format!("[{VOICE},{VOICE}]"),
            format!("[{}]", VOICE.replace("8772", "80")),
            format!("[{}]", VOICE.replace("zh-CN", "unknown")),
            format!("[{}]", VOICE.replace("本机演示", " ")),
            format!("[{}]", VOICE.replace("demo", "../remote")),
            format!("[{}]", VOICE.replace("my/tts-1.0", "../model")),
            format!(
                "[{}]",
                VOICE.replace("\"voice\":\"demo\"", "\"voice\":\"\"")
            ),
            format!(
                "[{}]",
                VOICE.replace("8772", "8772,\"url\":\"http://example.org\"")
            ),
        ] {
            fs::write(&path, invalid)?;
            assert!(load(&path).is_err());
        }
        fs::remove_file(&path)?;
        assert!(load(&path)?.is_empty());
        Ok(())
    }

    #[test]
    fn rejects_incomplete_or_incompatible_wav() {
        let data = wav();
        for size in 0..data.len() {
            assert!(validate_wav(&data[..size]).is_err());
        }
        for (offset, value) in [
            (0, 0),
            (8, 0),
            (16, 0xff),
            (22, 2),
            (25, 0),
            (28, 0),
            (34, 8),
            (36, 0),
            (40, 3),
            (40, 0xff),
        ] {
            let mut broken = data.clone();
            broken[offset] = value;
            assert!(validate_wav(&broken).is_err(), "offset {offset}");
        }
        let mut tagged = data;
        tagged.splice(12..12, *b"JUNK\x01\0\0\0a\0");
        tagged[4] += 10;
        validate_wav(&tagged).unwrap();
    }

    async fn serve(router: Router) -> LocalVoice {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        task::spawn(async move { axum::serve(listener, router).await.unwrap() });
        LocalVoice { port, ..voice() }
    }

    #[tokio::test]
    async fn sends_only_fixed_speech_fields_and_accepts_complete_wav() {
        let handler = |Json(body): Json<serde_json::Value>| async move {
            let expected = json!({
                "model":"my/tts-1.0", "voice":"demo", "input":"你好", "response_format":"wav"
            });
            assert_eq!(body, expected);
            wav()
        };
        let speaker = serve(Router::new().route("/v1/audio/speech", post(handler))).await;
        let result =
            task::spawn_blocking(move || speaker.synthesize("你好", &AtomicBool::new(false)))
                .await
                .unwrap()
                .unwrap();
        assert_eq!(result, wav());
    }

    #[tokio::test]
    async fn redirects_never_receive_text_and_errors_hide_response_bodies() {
        let speaker = serve(
            Router::new()
                .route(
                    "/v1/audio/speech",
                    post(|Json(body): Json<serde_json::Value>| async move {
                        use axum::response::IntoResponse;
                        match body["input"].as_str().unwrap() {
                            "redirect" => Redirect::temporary("/other").into_response(),
                            "huge" => (
                                [("content-length", (MAX_AUDIO + 1).to_string())],
                                axum::body::Body::from_stream(futures_util::stream::pending::<
                                    Result<String, std::io::Error>,
                                >()),
                            )
                                .into_response(),
                            _ => (StatusCode::BAD_REQUEST, "private").into_response(),
                        }
                    }),
                )
                .route("/other", post(|| async { wav() })),
        )
        .await;
        task::spawn_blocking(move || {
            let call = |text| {
                speaker
                    .synthesize(text, &AtomicBool::new(false))
                    .unwrap_err()
                    .to_string()
            };
            assert!(call("redirect").contains("307"));
            assert!(call("huge").contains("过大"));
            assert!(!call("error").contains("private"));
            assert!(call("").contains("为空"));
            assert!(call(&"爱".repeat(351)).contains("350"));
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn interrupts_stalled_service_without_waiting_for_headers() {
        let cancel = Arc::new(AtomicBool::new(false));
        let signal = cancel.clone();
        let speaker = serve(Router::new().route(
            "/v1/audio/speech",
            post(move || async move {
                signal.store(true, Ordering::Relaxed);
                std::future::pending::<()>().await
            }),
        ))
        .await;
        task::spawn_blocking(move || {
            let start = time::Instant::now();
            for _ in 0..2 {
                let error = speaker.synthesize("你好", &cancel).unwrap_err();
                assert!(error.to_string().contains("取消"));
            }
            assert!(start.elapsed() < Duration::from_secs(2));
        })
        .await
        .unwrap();
    }
}
