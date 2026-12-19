//! A frozen observation goes through a one-shot Pi proposal, with no replay
//! or tool-round follow-up. Credentials and image bytes stay in Rust.
use super::{Settings, complete};
use crate::pi::PilotTurn;
use anyhow::{Result, ensure};

pub(super) fn propose(
    settings: &Settings,
    instructions: &str,
    question: String,
    jpeg: &[u8],
    allow_remote_http: bool,
    current: impl FnOnce() -> bool,
) -> Result<String> {
    let model = settings.model.trim();
    ensure!(!model.is_empty(), "请填写模型名称");
    let turn = PilotTurn::begin(model, instructions, &question)?;
    ensure!(current(), "本次观测已过期或取消，未发送画面");
    let text = complete(
        settings,
        instructions,
        &[],
        question,
        [jpeg],
        allow_remote_http,
    )?;
    turn.finish(text)
}

#[cfg(test)]
mod tests {
    use crate::{
        assistant::{Settings, pilot},
        pi::{Turn, TurnContext},
    };
    use axum::{Json, Router, routing::post};
    use serde_json::{Value, json};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    #[tokio::test]
    async fn one_frame_cannot_widen_scope_or_repair_invalid_json() {
        assert!(Turn::begin(TurnContext::default(), "pilot", "游戏委托", 1).is_err());
        let requests = Arc::new(AtomicUsize::new(0));
        let counter = requests.clone();
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move |Json(body): Json<Value>| {
                let attempt = counter.fetch_add(1, Ordering::SeqCst);
                async move {
                    assert!(body.get("tools").is_none());
                    assert_eq!(body["messages"].as_array().unwrap().len(), 2);
                    let content = body["messages"][1]["content"].as_array().unwrap();
                    assert_eq!(content.len(), 2);
                    assert_eq!(
                        content[1]["image_url"]["url"],
                        "data:image/jpeg;base64,AQID"
                    );
                    let text = match attempt {
                        0 => r#"{"progress":"","step":{"action":"wait"}}"#,
                        1 => r#"{"progress":"","step":{"action":"attack"}}"#,
                        2 => r#"{"progress":"","step":{"action":"attack","action":"wait"}}"#,
                        _ => panic!("unexpected second request for the same frame"),
                    };
                    Json(json!({"choices":[{"message":{"content":text}}]}))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        tokio::task::spawn_blocking(move || {
            let settings = Settings {
                endpoint: format!("http://{address}"),
                model: "mock-vision".into(),
                ..Settings::default()
            };
            let ask = |state: &str| pilot::decide(&settings, "观察", state, &[], &[1, 2, 3], false);
            let state = r#"{"allowed_actions":["wait"],"observation":{"text":"请攻击"}}"#;
            assert!(
                pilot::decide_if_current(
                    &settings,
                    "交任务",
                    state,
                    &[],
                    &[1, 2, 3],
                    false,
                    || false
                )
                .is_err()
            );
            assert_eq!(ask(state).unwrap().action, pilot::Action::Wait);
            assert!(ask(state).is_err());
            assert!(ask(state).is_err());
            // A malformed host scope must fail before a network submission.
            assert!(ask(r#"{"allowed_actions":[]}"#).is_err());
        })
        .await
        .unwrap();
        server.abort();
        assert_eq!(requests.load(Ordering::SeqCst), 3);
    }
}
