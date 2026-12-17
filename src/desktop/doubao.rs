//! Volcengine Seed-TTS 2.0. Only the text to be spoken leaves the device.
use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::{
    Client, RequestBuilder, Response, StatusCode, header::HeaderValue, redirect::Policy,
};
use serde::Deserialize;
use serde_json::json;
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use tokio::{runtime::Builder, time};
use windows::core::GUID;

pub(super) const VOICES: &[(&str, &str)] = &[
    ("zh_female_qinqienv_uranus_bigtts", "亲切女声"),
    ("zh_female_wenroushunv_uranus_bigtts", "温柔淑女"),
    ("zh_female_vv_uranus_bigtts", "Vivi"),
    ("zh_female_xiaohe_uranus_bigtts", "小何"),
    ("zh_female_qingxinnvsheng_uranus_bigtts", "清新女声"),
    ("zh_female_tianmeitaozi_uranus_bigtts", "甜美桃子"),
    ("zh_male_m191_uranus_bigtts", "云舟"),
    ("zh_male_cixingjieshuonan_uranus_bigtts", "磁性解说男声"),
];

const ENDPOINT: &str = "https://openspeech.bytedance.com/api/v3/tts/unidirectional";
const MAX_RESPONSE: usize = 8 * 1024 * 1024;
const MAX_PCM: usize = 120 * 24_000 * 2;

pub(super) fn synthesize(
    key: &str,
    speaker: &str,
    text: &str,
    cancel: &AtomicBool,
) -> Result<Vec<u8>> {
    run(cancel, async {
        let response = request(key, speaker, text)?
            .send()
            .await
            .map_err(|_| anyhow!("无法连接豆包语音，请检查网络"))?;
        read_audio(response, cancel).await
    })
}

fn run(cancel: &AtomicBool, task: impl Future<Output = Result<Vec<u8>>>) -> Result<Vec<u8>> {
    let runtime = Builder::new_current_thread().enable_all().build()?;
    let result = runtime.block_on(async {
        tokio::select! {
            biased;
            _ = async {
                while !cancel.load(Ordering::Relaxed) {
                    time::sleep(Duration::from_millis(20)).await;
                }
            } => bail!("语音已取消"),
            result = time::timeout(Duration::from_secs(30), task) =>
                result.context("豆包语音合成超时，请重试")?,
        }
    });
    // The UI joins this worker on interruption. Never wait for blocked DNS.
    runtime.shutdown_background();
    result
}

fn request(key: &str, speaker: &str, text: &str) -> Result<RequestBuilder> {
    ensure!(!key.trim().is_empty(), "请填写豆包语音 API Key");
    ensure!(
        VOICES.iter().any(|&(id, _)| id == speaker),
        "请重新选择豆包音色"
    );
    ensure!(!text.trim().is_empty(), "没有可播报的文字");
    let mut key = HeaderValue::from_str(key.trim()).context("豆包语音 API Key 格式无效")?;
    key.set_sensitive(true);
    let client = Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .build()?;
    Ok(client
        .post(ENDPOINT)
        .header("X-Api-Key", key)
        .header("X-Api-Resource-Id", "seed-tts-2.0")
        .header("X-Api-Request-Id", format!("{:?}", GUID::new()?))
        .json(&json!({"req_params": {
            "speaker": speaker,
            "text": text.chars().take(350).collect::<String>(),
            "audio_params": {"format": "pcm", "sample_rate": 24000}
        }})))
}

#[derive(Deserialize)]
struct Packet {
    code: i64,
    data: Option<String>,
}

async fn read_audio(mut response: Response, cancel: &AtomicBool) -> Result<Vec<u8>> {
    match response.status() {
        StatusCode::OK => {}
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
            bail!("请检查豆包语音 API Key 和语音合成 2.0 权限")
        }
        StatusCode::TOO_MANY_REQUESTS => bail!("豆包语音请求过于频繁，请稍后再试"),
        status => bail!("豆包语音返回 HTTP {}", status.as_u16()),
    }

    // HTTP chunk boundaries can split or combine the JSON packets. Only play
    // audio after receiving the service's successful completion packet.
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.context("豆包语音传输中断")? {
        ensure!(!cancel.load(Ordering::Relaxed), "语音已取消");
        ensure!(body.len() + chunk.len() <= MAX_RESPONSE, "豆包语音响应过大");
        body.extend_from_slice(&chunk);
    }
    let mut pcm = Vec::new();
    let mut done = false;
    for packet in serde_json::Deserializer::from_slice(&body).into_iter::<Packet>() {
        ensure!(!cancel.load(Ordering::Relaxed), "语音已取消");
        ensure!(!done, "豆包语音返回多余数据");
        let packet = packet.map_err(|_| anyhow!("豆包语音返回格式错误"))?;
        match packet.code {
            0 => {
                if let Some(data) = packet.data {
                    STANDARD
                        .decode_vec(data, &mut pcm)
                        .context("豆包音频编码无效")?;
                    ensure!(pcm.len() <= MAX_PCM, "豆包音频过长");
                }
            }
            20_000_000 => done = true,
            45_000_000 => bail!("请检查当前豆包音色的使用权限"),
            code => bail!("豆包语音合成失败（{code}），请检查服务状态和额度"),
        }
    }
    ensure!(done, "豆包语音合成未完成");
    ensure!(
        !pcm.is_empty() && pcm.len().is_multiple_of(2),
        "豆包音频无效"
    );
    Ok(pcm)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_uses_selected_speaker_and_a_separate_sensitive_key() {
        let speaker = VOICES[1].0;
        let req = request(" test-key ", speaker, "你好")
            .unwrap()
            .build()
            .unwrap();
        assert_eq!(req.url().as_str(), ENDPOINT);
        assert_eq!(req.headers()["X-Api-Key"], "test-key");
        assert!(req.headers()["X-Api-Key"].is_sensitive());
        assert_eq!(req.headers()["X-Api-Resource-Id"], "seed-tts-2.0");
        assert!(GUID::try_from(req.headers()["X-Api-Request-Id"].to_str().unwrap()).is_ok());
        let body = req.body().unwrap().as_bytes().unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(body).unwrap(),
            json!({
                "req_params": {"speaker": speaker, "text": "你好",
                    "audio_params": {"format": "pcm", "sample_rate": 24000}}
            })
        );
        assert!(request("", speaker, "你好").is_err());
        assert!(request("test-key", "unknown", "你好").is_err());
    }

    #[tokio::test]
    async fn audio_requires_complete_valid_packets_and_hides_provider_errors() {
        let cancel = AtomicBool::new(false);
        let decode =
            |body: &'static str| read_audio(axum::http::Response::new(body).into(), &cancel);
        let audio = decode(
            r#"{"code":0,"data":"AQI="}
            {"code":0,"data":null,"sentence":{}}
            {"code":0,"data":"AwQ="}{"code":20000000,"data":null}"#,
        )
        .await
        .unwrap();
        assert_eq!(audio, [1, 2, 3, 4]);
        for invalid in [
            r#"{"code":0,"data":"AQI="}"#,
            r#"{"code":0,"data":"AQI="}{"code":45000000,"message":"private"}"#,
            r#"{"code":0,"data":"AQ=="}{"code":20000000}"#,
            r#"{"code":0,"data":"?!"}{"code":20000000}"#,
            r#"{"code":20000000}"#,
            r#"{"code":"private"}"#,
        ] {
            let err = decode(invalid).await.unwrap_err();
            assert!(!format!("{err:#}").contains("private"));
        }
        let oversized = axum::http::Response::new(vec![b' '; MAX_RESPONSE + 1]);
        assert!(
            read_audio(oversized.into(), &cancel)
                .await
                .unwrap_err()
                .to_string()
                .contains("过大")
        );
    }

    #[test]
    fn cancellation_interrupts_a_stalled_request() {
        let cancel = AtomicBool::new(false);
        let started = std::time::Instant::now();
        let err = run(&cancel, async {
            cancel.store(true, Ordering::Relaxed);
            std::future::pending().await
        })
        .unwrap_err();
        assert!(err.to_string().contains("取消"));
        assert!(started.elapsed() < Duration::from_secs(1));
        // A pre-cancelled call must stop before even validating the key.
        let err = synthesize("", VOICES[0].0, "你好", &cancel).unwrap_err();
        assert!(err.to_string().contains("取消"));
    }
}
