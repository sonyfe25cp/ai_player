//! LM Studio only. No provider settings, remote credentials or model-loading
//! requests are used here. Inference always targets a live instance ID.
use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::{
    StatusCode,
    blocking::{Client, RequestBuilder, Response},
    redirect::Policy,
};
use serde_json::{Value, json};
use std::{
    io::Read,
    sync::OnceLock,
    time::{Duration, Instant},
};

const PORT: u16 = 1234;
pub const MODEL_ID: &str = "xideng-qwen3-vl-4b";
const ALLOWED_IDS: &[&str] = &[
    MODEL_ID,
    "qwen3-vl-4b-instruct",
    "qwen/qwen3-vl-4b-instruct",
];
const CATALOG_TIMEOUT: Duration = Duration::from_millis(750);
const READ_TIMEOUT: Duration = Duration::from_secs(4);

fn client() -> Result<&'static Client> {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(client);
    }
    let client = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_millis(250))
        .timeout(READ_TIMEOUT)
        .build()
        .map_err(|_| anyhow!("无法启动本机看图连接"))?;
    Ok(CLIENT.get_or_init(|| client))
}

fn send(request: RequestBuilder) -> Result<Response> {
    request.send().map_err(|error| {
        if error.is_timeout() {
            anyhow!("LM Studio 响应超时")
        } else {
            anyhow!("无法连接本机 LM Studio")
        }
    })
}

fn decode(response: Response, limit: u64) -> Result<Value> {
    let status = response.status();
    ensure!(
        status.is_success(),
        "LM Studio 返回 HTTP {}",
        status.as_u16()
    );
    let mut body = response.take(limit + 1);
    let mut bytes = Vec::new();
    body.read_to_end(&mut bytes)
        .map_err(|_| anyhow!("LM Studio 返回途中连接中断"))?;
    ensure!(body.limit() > 0, "LM Studio 回复过大");
    serde_json::from_slice(&bytes).map_err(|_| anyhow!("LM Studio 未返回完整 JSON"))
}

fn has_vision(entry: &Value) -> bool {
    let capabilities = &entry["capabilities"];
    capabilities["vision"] == true
        || capabilities
            .as_array()
            .is_some_and(|list| list.iter().any(|v| v == "vision"))
}

fn loaded(catalog: &Value, requested: Option<&str>) -> Option<&'static str> {
    // A catalog key can refer to an installed but unloaded file. The v1
    // instance ID, which may be different, is what the chat endpoint needs.
    ALLOWED_IDS.iter().copied().find(|&id| {
        if requested.is_some_and(|wanted| id != wanted) {
            return false;
        }
        if let Some(models) = catalog["models"].as_array() {
            return models.iter().any(|model| {
                has_vision(model)
                    && model["loaded_instances"]
                        .as_array()
                        .is_some_and(|instances| instances.iter().any(|item| item["id"] == id))
            });
        }
        catalog["data"].as_array().is_some_and(|items| {
            items
                .iter()
                .any(|entry| entry["id"] == id && entry["state"] == "loaded" && has_vision(entry))
        })
    })
}

fn active(port: u16, requested: Option<&str>) -> Result<String> {
    let get = |version: &str| {
        send(
            client()?
                .get(format!("http://127.0.0.1:{port}/api/{version}/models"))
                .timeout(CATALOG_TIMEOUT),
        )
    };
    let response = get("v1")?;
    let catalog = match response.status() {
        StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED | StatusCode::NOT_IMPLEMENTED => {
            decode(get("v0")?, 1024 * 1024)?
        }
        _ => decode(response, 1024 * 1024)?,
    };
    loaded(&catalog, requested)
        .map(str::to_owned)
        .context("LM Studio 中未找到已加载的指定视觉模型")
}

pub fn detect() -> Result<String> {
    active(PORT, None)
}

pub fn read(model: &str, instructions: &str, question: &str, images: &[&[u8]]) -> Result<String> {
    read_at(PORT, model, instructions, question, images)
}

fn read_at(
    port: u16,
    model: &str,
    instructions: &str,
    question: &str,
    images: &[&[u8]],
) -> Result<String> {
    let started = Instant::now();
    ensure!(ALLOWED_IDS.contains(&model), "未选择受支持的本机视觉模型");
    ensure!((1..=2).contains(&images.len()), "本机看图需要一至两张 JPEG");
    let mut remaining = 8 * 1024 * 1024;
    let mut parts = vec![json!({"type":"text","text":question})];
    for bytes in images {
        ensure!(
            bytes.starts_with(&[0xff, 0xd8, 0xff]) && bytes.len() <= remaining,
            "本机看图需要有效 JPEG，合计最多 8 MiB"
        );
        remaining -= bytes.len();
        let url = format!("data:image/jpeg;base64,{}", STANDARD.encode(bytes));
        parts.push(json!({"type":"image_url","image_url":{"url":url}}));
    }
    let body = json!({
        "model":model, "stream":false, "temperature":0, "max_tokens":120,
        "messages":[
            {"role":"system","content":instructions},
            {"role":"user","content":parts}
        ]
    });
    let request = client()?
        .post(format!("http://127.0.0.1:{port}/v1/chat/completions"))
        .json(&body);
    // Detection may have happened much earlier. Recheck the same instance
    // immediately before posting so we do not ask LM Studio to JIT-load a file.
    active(port, Some(model))?;
    let remaining = READ_TIMEOUT
        .checked_sub(started.elapsed())
        .context("本机看图超时")?;
    let response = send(request.timeout(remaining))?;
    let reply = decode(response, 64 * 1024)?;
    answer(&reply)
}

fn answer(reply: &Value) -> Result<String> {
    let choice = &reply["choices"][0];
    if !reply["error"].is_null()
        || choice["finish_reason"] != "stop"
        || !choice["message"]["refusal"].is_null()
    {
        bail!("本机视觉模型未完成回答");
    }
    let text = choice["message"]["content"]
        .as_str()
        .unwrap_or_default()
        .trim();
    ensure!(
        !text.is_empty() && text.chars().count() <= 1500,
        "本机视觉模型没有返回有效文字"
    );
    Ok(text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Json, Router,
        http::HeaderMap,
        response::Redirect,
        routing::{get, post},
    };
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    fn catalog(online: bool) -> Value {
        let instances = if online {
            json!([{"id":MODEL_ID}])
        } else {
            json!([])
        };
        json!({"models":[
            {"capabilities":{"vision":true},"loaded_instances":[{"id":"other-vision-model"}]},
            {"key":"qwen3-vl-4b-instruct","capabilities":{"vision":true},"loaded_instances":[{"id":"qwen3-vl-4b-instruct"}]},
            {"key":"qwen3-vl-4b-instruct","capabilities":{"vision":true},"loaded_instances":instances}
        ]})
    }

    #[test]
    fn requires_explicit_vision_and_an_allowed_live_instance() {
        let actual = json!({"models":[{"key":"qwen3-vl-4b-instruct",
            "capabilities":{"vision":true},"loaded_instances":[{"id":"xideng-qwen3-vl-4b"}]}]});
        assert_eq!(loaded(&actual, None), Some(MODEL_ID));
        assert_eq!(loaded(&actual, Some("qwen3-vl-4b-instruct")), None);
        assert_eq!(loaded(&catalog(true), None), Some(MODEL_ID));
        assert_eq!(loaded(&catalog(false), None), Some("qwen3-vl-4b-instruct"));
        assert_eq!(loaded(&catalog(false), Some(MODEL_ID)), None);
        assert_eq!(loaded(&catalog(true), Some("other-vision-model")), None);
        for capabilities in [
            json!(null),
            json!({"vision":false}),
            json!({"vision":"true"}),
            json!(["tool_use"]),
        ] {
            let entry = json!({"capabilities":capabilities,"loaded_instances":[{"id":MODEL_ID}]});
            assert_eq!(loaded(&json!({"models":[entry]}), None), None);
        }
        let mut old = json!({"data":[{"id":MODEL_ID,"state":"loaded","capabilities":["vision"]}]});
        assert_eq!(loaded(&old, None), Some(MODEL_ID));
        old["data"][0]["state"] = json!("not-loaded");
        assert_eq!(loaded(&old, None), None);
    }

    async fn serve(app: Router) -> (u16, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (port, task)
    }

    #[tokio::test]
    async fn posts_only_when_same_instance_is_still_loaded_without_remote_auth() {
        let online = Arc::new(AtomicBool::new(true));
        let available = online.clone();
        let posts = Arc::new(AtomicUsize::new(0));
        let counter = posts.clone();
        let app = Router::new()
            .route("/api/v1/models", get(move |headers: HeaderMap| async move {
                assert!(!headers.contains_key("authorization"));
                Json(catalog(available.load(Ordering::SeqCst)))
            }))
            .route("/v1/chat/completions", post(move |headers: HeaderMap, Json(body):Json<Value>| async move {
                counter.fetch_add(1, Ordering::SeqCst);
                assert!(!headers.contains_key("authorization"));
                assert_eq!(body["model"], MODEL_ID);
                assert_eq!(body["stream"], false);
                assert_eq!(body["temperature"], 0);
                assert_eq!(body["max_tokens"], 120);
                let messages = &body["messages"];
                assert_eq!(messages.as_array().unwrap().len(), 2);
                assert_eq!(messages[0], json!({"role":"system","content":"读图"}));
                let parts = messages[1]["content"].as_array().unwrap();
                assert_eq!(parts[0]["text"], "读出颜色");
                assert!((2..=3).contains(&parts.len()));
                for image in &parts[1..] {
                    assert_eq!(image["type"], "image_url");
                    assert!(image["image_url"]["url"].as_str().unwrap().starts_with("data:image/jpeg;base64,/9j/"));
                }
                Json(json!({"choices":[{"message":{"content":"  红色  "},"finish_reason":"stop"}]}))
            }));
        let (port, task) = serve(app).await;
        tokio::task::spawn_blocking(move || {
            let model = active(port, None).unwrap();
            let (jpeg, _) = crate::assistant::vision_probe::challenge().unwrap();
            let images: [&[u8]; 2] = [&jpeg, &jpeg];
            for n in [1, 2] {
                assert_eq!(
                    read_at(port, &model, "读图", "读出颜色", &images[..n]).unwrap(),
                    "红色"
                );
            }
            online.store(false, Ordering::SeqCst);
            assert!(read_at(port, &model, "读图", "读出颜色", &images).is_err());
            assert!(read_at(port, "other-vision-model", "读图", "读出颜色", &images).is_err());
        })
        .await
        .unwrap();
        assert_eq!(posts.load(Ordering::SeqCst), 2);
        task.abort();
    }

    #[tokio::test]
    async fn never_follows_redirects_and_falls_back_only_for_an_absent_route() {
        for redirect in [true, false] {
            let mut app = Router::new().route("/api/v0/models", get(|| async {
                Json(json!({"data":[{"id":MODEL_ID,"state":"loaded","capabilities":["vision"]}]}))
            }));
            if redirect {
                app = app.route(
                    "/api/v1/models",
                    get(|| async { Redirect::temporary("/api/v0/models") }),
                );
            }
            let (port, task) = serve(app).await;
            let result = tokio::task::spawn_blocking(move || active(port, None))
                .await
                .unwrap();
            assert_eq!(result.is_err(), redirect);
            task.abort();
        }
    }

    #[test]
    fn incomplete_and_empty_answers_are_not_returned() {
        for (reason, content) in [
            ("length", "partial"),
            ("stop", " "),
            ("error", "private"),
            ("", "private"),
        ] {
            let err = answer(
                &json!({"choices":[{"finish_reason":reason,"message":{"content":content}}]}),
            )
            .unwrap_err();
            assert!(!format!("{err:#}").contains("private"));
        }
    }

    #[tokio::test]
    async fn short_body_even_with_valid_json_is_not_a_completed_response() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::task::spawn_blocking(move || active(port, None));
        let mut socket = BufReader::new(listener.accept().await.unwrap().0);
        loop {
            let mut line = String::new();
            assert!(socket.read_line(&mut line).await.unwrap() > 0);
            if line == "\r\n" {
                break;
            }
        }
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: 99999\r\n\r\n{}",
            catalog(true)
        );
        socket.get_mut().write_all(reply.as_bytes()).await.unwrap();
        socket.get_mut().shutdown().await.unwrap();
        let err = task.await.unwrap().unwrap_err();
        assert!(err.to_string().contains("中断"));
    }
}
