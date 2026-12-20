//! Verify vision with a synthetic challenge. An accepted request alone does not
//! prove the gateway passed image data through to the model.
use super::{Settings, ask_frames, complete_with_retries, pilot};
use anyhow::{Context, Result, ensure};
use image::{Rgb, RgbImage, codecs::jpeg::JpegEncoder};
use serde_json::Value;
use std::{
    fmt,
    hash::{BuildHasher, RandomState},
    io::Read,
};

#[cfg(test)]
mod capability_tests;

pub const PROMPT: &str = "图中有一排六个彩色方块。请从左到右读出颜色，红色用 R，绿色用 G，蓝色用 B，黄色用 Y，紫色用 P。";

const PALETTE: [(char, [u8; 3]); 5] = [
    ('R', [225, 25, 25]),
    ('G', [20, 175, 50]),
    ('B', [25, 65, 235]),
    ('Y', [255, 222, 5]),
    ('P', [153, 30, 200]),
];

/// Only synthetic pixels leave this function. The expected answer stays local.
pub fn challenge() -> Result<(Vec<u8>, String)> {
    let mut image = RgbImage::from_pixel(600, 120, Rgb([255, 255, 255]));
    let mut expected = String::with_capacity(6);
    let random = RandomState::new();
    let mut last = None;
    for slot in 0..6 {
        // Exclude adjacent duplicates so the squares stay easy to count even
        // after resizing. There are 5 * 4^5 possible answers.
        let choices = PALETTE.len() - usize::from(last.is_some());
        let mut index = random.hash_one(slot) as usize % choices;
        if last.is_some_and(|previous| index >= previous) {
            index += 1;
        }
        last = Some(index);
        let (letter, color) = PALETTE[index];
        expected.push(letter);
        for y in 20..100 {
            for x in 10..90 {
                image.put_pixel(slot * 100 + x, y, Rgb(color));
            }
        }
    }
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, 90)
        .encode_image(&image)
        .context("无法生成看图测试图片")?;
    Ok((jpeg, expected))
}

pub fn matches(answer: &str, expected: &str) -> bool {
    !expected.is_empty()
        && answer
            .chars()
            .filter(|c| !c.is_whitespace() && !matches!(c, ',' | '，' | '-'))
            .map(|c| c.to_ascii_uppercase())
            .eq(expected.chars())
}

pub fn probe_image(settings: &Settings, allow_remote_http: bool) -> Result<()> {
    probe_image_with_retry(settings, allow_remote_http, &mut |_| Ok(()))
}

pub fn probe_image_with_retry(
    settings: &Settings,
    allow_remote_http: bool,
    on_retry: &mut dyn FnMut(u8) -> Result<()>,
) -> Result<()> {
    let (jpeg, expected) = challenge()?;
    let answer = complete_with_retries(
        settings,
        "只回复六个大写字母，不加其他文字。看不到图请回复 NONE。",
        &[],
        PROMPT.into(),
        [jpeg.as_slice()],
        allow_remote_http,
        Some(on_retry),
    )?;
    ensure!(
        matches(&answer, &expected),
        "测试图的颜色顺序未核对通过，暂时无法确认看图能力"
    );
    Ok(())
}

/// Exercise the same ordered HTTP image batch used by timed observations.
/// Check both complete rows and a change, so either a missing or swapped
/// image fails even when the gateway accepts the request.
pub fn probe_timed(settings: &Settings, allow_remote_http: bool) -> Result<()> {
    let (first, before) = challenge()?;
    for _ in 0..4 {
        let (second, after) = challenge()?;
        let Some(index) = before.bytes().zip(after.bytes()).position(|(a, b)| a != b) else {
            continue;
        };
        let prompt = format!(
            "请比较两张合成测试图。每张{PROMPT}按时间先后写出第一张的六个字母、第二张的六个字母，最后写出从左数第一个颜色发生变化的位置编号（1 至 6）。只回复这十三个字符，不加其他文字。缺图请回复 NONE。"
        );
        let answer = ask_frames(
            settings,
            &prompt,
            &[(&first, 0), (&second, 10_000)],
            "",
            allow_remote_http,
        )?;
        ensure!(
            matches(&answer, &format!("{before}{after}{}", index + 1)),
            "未能按顺序读出两张测试图并找出首个变化位置，暂时无法确认定时看图能力"
        );
        return Ok(());
    }
    anyhow::bail!("两张测试图重复，请重试")
}

/// A one-shot proposal goes through the normal Pi schema and Rust parser.
/// Only stop is in scope. No decision or input handle leaves this function.
pub fn probe_decision(settings: &Settings, allow_remote_http: bool) -> Result<()> {
    let (jpeg, expected) = challenge()?;
    let goal = format!(
        "这是合成图决策测试，没有真实游戏画面，无需任何操作。{PROMPT}把六个大写字母连续写入 progress，不加其他文字。step 只允许选择 stop，reason 写“合成测试结束”。"
    );
    let decision = pilot::decide(
        settings,
        &goal,
        r#"{"allowed_actions":["stop"]}"#,
        &[],
        &jpeg,
        allow_remote_http,
    )?;
    ensure!(
        matches!(decision.action, pilot::Action::Stop { .. }) && decision.progress == expected,
        "决策未正确报告测试图的颜色或未按要求停止，暂时无法确认游戏操作决策能力"
    );
    Ok(())
}

#[derive(Debug)]
struct Unsupported;

impl fmt::Display for Unsupported {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("当前模型或接口不支持图片输入")
    }
}

impl std::error::Error for Unsupported {}

pub(crate) fn unsupported() -> anyhow::Error {
    Unsupported.into()
}

pub fn is_unsupported(error: &anyhow::Error) -> bool {
    error.is::<Unsupported>()
}

/// Classify only explicit modality rejections, never generic parameter, file
/// format, authentication or quota failures. Do not surface provider text.
pub(crate) fn rejects_images(error: &Value) -> bool {
    if error.is_null() {
        return false;
    }
    if ["code", "type"].iter().any(|field| {
        matches!(
            error[*field].as_str(),
            Some(
                "image_input_not_supported"
                    | "unsupported_image_input"
                    | "image_not_supported"
                    | "unsupported_image_modality"
                    | "vision_not_supported"
                    | "model_does_not_support_images"
                    | "images_not_supported"
            )
        )
    }) {
        return true;
    }
    let Some(message) = error.as_str().or_else(|| error["message"].as_str()) else {
        return false;
    };
    let text = message
        .to_ascii_lowercase()
        .replace("doesn't", "does not")
        .replace(['\'', '"', '`'], "");
    // A limit on file type or number of images says nothing about whether
    // this model accepts a single JPEG.
    if [
        "multiple images",
        "image format",
        "image size",
        "image type",
        "多张",
        "图片格式",
        "图像格式",
    ]
    .iter()
    .any(|pattern| text.contains(pattern))
    {
        return false;
    }
    [
        "does not support image input",
        "does not support images",
        "does not support vision",
        "does not support image_url",
        "does not support input_image",
        "image_url is only supported by certain models",
        "image input is not supported",
        "image input not supported",
        "image inputs are not supported",
        "images are not supported",
        "images not supported",
        "input_image is not supported",
        "input_image not supported",
        "image_url is not supported",
        "image_url not supported",
        "vision is not supported",
        "only supports text",
        "only text input is supported",
        "text-only model",
        "不支持图片",
        "不支持图像",
        "不支持视觉",
        "仅支持文本",
    ]
    .iter()
    .any(|pattern| text.contains(pattern))
}

pub(super) fn rejected_request(body: impl Read) -> bool {
    let mut bytes = Vec::new();
    let mut body = body.take(16 * 1024 + 1);
    if body.read_to_end(&mut bytes).is_err() || body.limit() == 0 {
        return false;
    }
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(value) => rejects_images(value.get("error").unwrap_or(&value)),
        Err(_) => std::str::from_utf8(&bytes)
            .is_ok_and(|text| rejects_images(&Value::String(text.into()))),
    }
}

/// Mock servers read the actual JPEG instead of relying on the generator's key.
#[cfg(test)]
pub(crate) fn read_challenge(jpeg: &[u8]) -> String {
    let image = image::load_from_memory(jpeg).unwrap().to_rgb8();
    assert_eq!(image.dimensions(), (600, 120));
    (0..6)
        .map(|slot| {
            let pixel = image.get_pixel(slot * 100 + 50, 60).0;
            PALETTE
                .iter()
                .find(|(_, color)| pixel.iter().zip(color).all(|(a, b)| a.abs_diff(*b) < 10))
                .expect("unknown square color")
                .0
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::ask;
    use axum::{Json, Router, http::StatusCode, response::IntoResponse, routing::post};
    use base64::{Engine, engine::general_purpose::STANDARD};
    use serde_json::json;

    #[test]
    fn exact_order_required_even_when_a_guess_is_embedded_in_prose() {
        assert!(matches("r,g，B-y P r\n", "RGBYPR"));
        assert!(!matches("RGBYRP", "RGBYPR"));
        assert!(!matches("RGBYPR or RGBYRP", "RGBYPR"));
        assert!(!matches("NONE", "RGBYPR"));
    }

    #[test]
    fn distinguishes_image_input_from_file_and_batch_limits() {
        assert!(rejects_images(&json!({"code":"unsupported_image_input"})));
        assert!(rejects_images(&json!("当前模型不支持图片")));
        assert!(rejects_images(&json!(
            "Invalid content type. 'image_url' is only supported by certain models."
        )));
        for message in [
            "Unsupported image format",
            "Multiple images are not supported",
            "不支持图片格式",
            "invalid input_image",
            "model not found",
        ] {
            assert!(!rejects_images(&json!({"message":message})));
        }
    }

    async fn mock(Json(body): Json<Value>) -> axum::response::Response {
        let unsupported = json!({"message":"This model does not support image input. private"});
        match body["model"].as_str().unwrap() {
            "reject" => {
                return (StatusCode::BAD_REQUEST, Json(json!({"error":unsupported})))
                    .into_response();
            }
            "invalid" => {
                return (StatusCode::BAD_REQUEST, "invalid image size private").into_response();
            }
            "quota" => return (StatusCode::TOO_MANY_REQUESTS, "private").into_response(),
            "auth" => return (StatusCode::UNAUTHORIZED, Json(unsupported)).into_response(),
            "failed" => {
                let event = json!({"type":"response.failed","response":{"error":unsupported}});
                return format!("data: {event}\n\n").into_response();
            }
            _ => {}
        }
        let responses = body["input"].is_array();
        let content = if responses {
            assert_eq!(body["input"].as_array().unwrap().len(), 1);
            &body["input"][0]["content"]
        } else {
            assert_eq!(body["messages"].as_array().unwrap().len(), 2);
            &body["messages"][1]["content"]
        };
        assert_eq!(content.as_array().unwrap().len(), 2);
        assert_eq!(content[0]["text"], PROMPT);
        let url = if responses {
            assert_eq!(content[1]["type"], "input_image");
            &content[1]["image_url"]
        } else {
            assert_eq!(content[1]["type"], "image_url");
            &content[1]["image_url"]["url"]
        };
        let data = url
            .as_str()
            .unwrap()
            .strip_prefix("data:image/jpeg;base64,")
            .unwrap();
        let mut answer = read_challenge(&STANDARD.decode(data).unwrap());
        if body["model"] == "wrong" {
            // The first two colors always differ.
            answer = format!("{}{}{}", &answer[1..2], &answer[..1], &answer[2..]);
        }
        if responses {
            let event = json!({"type":"response.completed","response":{"output_text":answer}});
            format!("data: {event}\n\n").into_response()
        } else {
            Json(json!({"choices":[{"message":{"content":answer}}]})).into_response()
        }
    }

    #[tokio::test]
    async fn both_protocols_verify_pixels_and_only_classify_definite_rejections() {
        let app = Router::new()
            .route("/v1/responses", post(mock))
            .route("/v1/chat/completions", post(mock));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        tokio::task::spawn_blocking(move || {
            for route in ["responses", "chat/completions"] {
                let mut settings = Settings {
                    endpoint: format!("http://{address}/v1/{route}"),
                    model: "ok".into(),
                    key: "test-key".into(),
                };
                probe_image(&settings, false).unwrap();
                for (model, reason) in [
                    ("wrong", "颜色顺序"),
                    ("invalid", "HTTP 400"),
                    ("auth", "认证"),
                    ("quota", "限流"),
                ] {
                    settings.model = model.into();
                    let error = probe_image(&settings, false).unwrap_err();
                    assert!(!is_unsupported(&error));
                    assert!(error.to_string().contains(reason));
                    assert!(!format!("{error:#}").contains("private"));
                }
                for model in ["reject", "failed"] {
                    settings.model = model.into();
                    let error = probe_image(&settings, false).unwrap_err();
                    assert!(is_unsupported(&error));
                    assert!(!format!("{error:#}").contains("private"));
                    let error = ask(&settings, "游戏问题", None, &[], Some(&[1])).unwrap_err();
                    assert!(is_unsupported(&error));
                    let error = ask(&settings, "文字问题", None, &[], None).unwrap_err();
                    assert!(!is_unsupported(&error));
                }
            }
        })
        .await
        .unwrap();
        server.abort();
    }
}
