use super::{Settings, is_unsupported, probe_decision, probe_timed, read_challenge};
use axum::{
    Json, Router,
    extract::OriginalUri,
    http::HeaderMap,
    response::{IntoResponse, Response},
    routing::post,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::time::Duration;

fn row(part: &Value, responses: bool) -> String {
    let url = if responses {
        assert_eq!(part["type"], "input_image");
        &part["image_url"]
    } else {
        assert_eq!(part["type"], "image_url");
        &part["image_url"]["url"]
    };
    let data = url
        .as_str()
        .unwrap()
        .strip_prefix("data:image/jpeg;base64,")
        .unwrap();
    read_challenge(&STANDARD.decode(data).unwrap())
}

async fn mock(
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    assert_eq!(headers["authorization"], "Bearer local-test-credential");
    assert!(!body.to_string().contains("local-test-credential"));
    assert!(body.get("tools").is_none());
    let responses = uri.path() == "/v1/responses";
    let message = if responses {
        assert_eq!(body["store"], false);
        assert_eq!(body["input"].as_array().unwrap().len(), 1);
        &body["input"][0]
    } else {
        assert_eq!(body["messages"].as_array().unwrap().len(), 2);
        assert_eq!(body["messages"][0]["role"], "system");
        &body["messages"][1]
    };
    assert_eq!(message["role"], "user");
    let parts = message["content"].as_array().unwrap();
    let prompt = parts[0]["text"].as_str().unwrap();
    let model = body["model"].as_str().unwrap();
    let first = row(&parts[1], responses);
    let answer = if model.starts_with("timed") {
        assert_eq!(parts.len(), 3);
        assert!(prompt.contains("[0, 10000]"));
        let second = row(&parts[2], responses);
        let index = (0..6)
            .find(|&i| first.as_bytes()[i] != second.as_bytes()[i])
            .unwrap()
            + 1;
        match model {
            "timed" => format!("{first}{second}{index}"),
            "timed-reversed" => format!("{second}{first}{index}"),
            "timed-wrong-position" => format!("{first}{second}{}", index % 6 + 1),
            _ => unreachable!(),
        }
    } else {
        assert_eq!(parts.len(), 2);
        let task: Value = serde_json::from_str(prompt).unwrap();
        assert_eq!(task["history"], json!([]));
        let state: Value = serde_json::from_str(task["state"].as_str().unwrap()).unwrap();
        assert_eq!(state, json!({"allowed_actions":["stop"]}));
        let stop = json!({"action":"stop","reason":"合成测试结束"});
        match model {
            "decision" => json!({"progress":first,"step":stop}).to_string(),
            "decision-wrong-image" => json!({"progress":"private-payload","step":stop}).to_string(),
            "decision-out-of-scope" => {
                json!({"progress":first,"step":{"action":"jump"}}).to_string()
            }
            // Pi's JSON.parse sees a valid last field. The Rust parser must
            // still receive the original text and reject the duplicate key.
            "decision-duplicate" => {
                format!(r#"{{"progress":"private-payload","progress":"{first}","step":{stop}}}"#)
            }
            _ => unreachable!(),
        }
    };
    if responses {
        let event = json!({"type":"response.completed","response":{"status":"completed","output_text":answer}});
        format!("data: {event}\n\n").into_response()
    } else {
        Json(json!({"choices":[{"message":{"content":answer}}]})).into_response()
    }
}

#[tokio::test]
async fn timed_and_decision_probes_validate_synthetic_pixels_and_scoped_output() {
    let app = Router::new()
        .route("/v1/chat/completions", post(mock))
        .route("/v1/responses", post(mock));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = tokio::task::spawn_blocking(move || {
        for route in ["responses", "chat/completions"] {
            let mut settings = Settings {
                endpoint: format!("http://{address}/v1/{route}"),
                model: "timed".into(),
                key: "local-test-credential".into(),
            };
            probe_timed(&settings, false).unwrap();
            for model in ["timed-reversed", "timed-wrong-position"] {
                settings.model = model.into();
                let error = probe_timed(&settings, false).unwrap_err();
                assert!(error.to_string().contains("首个变化位置"));
                assert!(!is_unsupported(&error));
            }
            settings.model = "decision".into();
            probe_decision(&settings, false).unwrap();
            for model in [
                "decision-wrong-image",
                "decision-out-of-scope",
                "decision-duplicate",
            ] {
                settings.model = model.into();
                let error = probe_decision(&settings, false).unwrap_err();
                assert!(!is_unsupported(&error));
                assert!(!format!("{error:#}").contains("private-payload"));
                if model == "decision-duplicate" {
                    assert!(
                        error
                            .downcast_ref::<crate::assistant::pilot::RejectedProposal>()
                            .is_some()
                    );
                    assert!(
                        error
                            .to_string()
                            .contains("模型动作缺少必填字段或参数超出范围")
                    );
                }
            }
        }
    });
    tokio::time::timeout(Duration::from_secs(35), client)
        .await
        .unwrap()
        .unwrap();
    server.abort();
}
