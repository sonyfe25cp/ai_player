//! A frozen observation goes through a one-shot Pi proposal, with no replay
//! or tool-round follow-up. Credentials and image bytes stay in Rust.
use super::{Delivery, Settings, send_completion};
use crate::pi::PilotTurn;
use anyhow::{Result, ensure};
use serde::Deserialize;
use serde_json::value::RawValue;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StepOnly<'a> {
    #[serde(borrow)]
    step: &'a RawValue,
}

// Adapt provider formatting without editing the actual step or dropping keys.
// Both the Rust decoder and the isolated Pi schema still check that step.
fn action_json(answer: &str) -> Result<String> {
    use super::pilot::{RejectedProposal, parse};
    ensure!(
        answer.chars().count() < 1500,
        RejectedProposal("模型动作回复达到长度上限")
    );
    let text = answer
        .strip_prefix("```json\n")
        .or_else(|| answer.strip_prefix("```\n"))
        .and_then(|fenced| fenced.strip_suffix("\n```"))
        .unwrap_or(answer)
        .trim();
    if parse(text).is_ok() {
        return Ok(text.to_owned());
    }
    let unwrapped = serde_json::from_str::<StepOnly<'_>>(text);
    let raw = unwrapped.as_ref().map_or(text, |step| step.step.get());
    let envelope = format!(r#"{{"progress":"","step":{raw}}}"#);
    if parse(&envelope).is_ok() {
        return Ok(envelope);
    }
    let reason = if serde_json::from_str::<serde_json::Value>(text).is_err() {
        "模型动作不是有效的 JSON"
    } else {
        "模型动作缺少必填字段或参数超出范围"
    };
    Err(RejectedProposal(reason).into())
}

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
    let scope: serde_json::Value = serde_json::from_str(&question)?;
    let text = send_completion(
        settings,
        instructions,
        &[],
        question,
        [jpeg],
        allow_remote_http,
        Delivery::Pilot,
    )?;
    // Distinguish an unusable model answer from a broken Pi worker or
    // transport so the desktop can request a proposal for a new frame.
    let text = action_json(&text)?;
    let action = super::pilot::parse(&text)?;
    if let Some(names) = scope["state"]
        .as_str()
        .and_then(|state| serde_json::from_str::<serde_json::Value>(state).ok())
        .and_then(|state| state["allowed_actions"].as_array().cloned())
    {
        ensure!(
            names.iter().any(|name| name == action.action.name()),
            super::pilot::RejectedProposal("模型选择了当前阶段没有开放的动作")
        );
    }
    turn.finish(text)
}

#[cfg(test)]
mod tests {
    use super::action_json;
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

    #[test]
    fn provider_wrappers_preserve_single_step_and_strict_arguments() {
        let step = r#"{"action":"move","key":"W","ms":400}"#;
        let expected = format!(r#"{{"progress":"","step":{step}}}"#);
        for reply in [
            expected.clone(),
            step.to_owned(),
            format!(r#"{{"step":{step}}}"#),
            format!("```json\n{expected}\n```"),
        ] {
            assert_eq!(action_json(&reply).unwrap(), expected);
        }
        for reply in [
            r#"{"action":"move","key":"W","ms":400,"ms":600}"#,
            r#"{"step":{"action":"wait"},"step":{"action":"attack"}}"#,
            r#"{"step":{"action":"wait"},"extra":true}"#,
            r#"{"action":"move","key":"W","ms":1200}"#,
            r#"[{"action":"wait"},{"action":"attack"}]"#,
        ] {
            assert!(action_json(reply).is_err(), "{reply}");
        }
    }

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
                    assert_eq!(body["enable_thinking"], false);
                    assert_eq!(body["max_tokens"], 256);
                    assert_eq!(body["response_format"]["type"], "json_object");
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
                model: "qwen3.8-flash".into(),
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
