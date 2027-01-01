//! Real Pi worker, synthetic dialogue, ephemeral loopback gateway only.
use axum::{
    Json, Router,
    http::{HeaderMap, StatusCode},
    routing::post,
};
use azeroth_companion::{
    assistant::{Settings, reflect, smalltalk},
    pi::{Turn, TurnContext},
    realtime,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{net::TcpListener, sync::mpsc, task::JoinHandle, time::timeout};
use tokio_tungstenite::{accept_async, tungstenite::Message};

const REPLY: &str = " { \"changes\": [] } ";
const TOPIC: &str = r#"{"topic":"骑行","reason":"顺着玩家提过的周末骑行聊一句","scene":"","off_game":true,"tentative":false}"#;

fn opening() -> Value {
    json!({
        "options":[
            {"topic":"钓鱼","kind":"goal","off_game":false,"hint":"湖畔镇","near":true},
            {"topic":"音乐","kind":"interest","off_game":true,"hint":"爵士","liked":"positive"},
            {"topic":"采矿","kind":"guess","off_game":false,"tentative":true,"liked":"reserved"}
        ],
        "moment":"after_talk","activity":"recovered","gap":3600,"stable":120,
        "recent":{"topic":"音乐","hint":"吉他","interest":"high","action":"deep","ago":60},
        "timing":"neutral","slow":true,"avoid_question":true
    })
}

fn full_opening() -> String {
    at_opening_limit(opening())
}

fn discovery(scope: &str) -> String {
    let mut input = json!({
        "discover":scope,"options":[],"moment":"settled","activity":"stable","stable":150,
        "terrain":"water",
        "trail":[{"t":"钓鱼","d":"内","i":"=","a":"说"},{"i":"+","a":"深"}],
        "directions":[{"t":"湖面倒影","d":"内","v":"-"}]
    });
    if scope == "both" {
        input["trail"]
            .as_array_mut()
            .unwrap()
            .push(json!({"t":"音乐","h":"爵士","d":"外","i":"+"}));
    } else {
        input["scene"] = json!("赤脊山 · 22级");
    }
    at_opening_limit(input)
}

fn remembered(scope: &str) -> String {
    let mut input = json!({
        "discover":scope,"options":[],"moment":"settled","activity":"stable","stable":400,
        "recall":[{"t":"鱼漂","h":"水面波纹","d":"内","k":"goal","days":90,"changed":true}]
    });
    if scope == "both" {
        input["recall"]
            .as_array_mut()
            .unwrap()
            .push(json!({"t":"阅读","h":"咖啡","d":"外","k":"preference","days":1,"maybe":true}));
    }
    at_opening_limit(input)
}

fn at_opening_limit(input: Value) -> String {
    let mut payload = input.to_string();
    payload.push_str(&" ".repeat(1100 - payload.len()));
    payload
}

fn check_opening_policy(policy: &str, payload: &str) {
    let request: Value = serde_json::from_str(payload).unwrap();
    if let Some(scope) = request["discover"].as_str() {
        assert!(policy.contains("trail") && policy.contains("directions"));
        assert!(policy.contains("[内:"));
        assert_eq!(policy.contains("[外:"), scope == "both");
        assert!(!policy.contains("湖面倒影") && !policy.contains("赤脊山"));
        if request.get("recall").is_some() {
            assert!(policy.contains("recall"));
            assert!(!policy.contains("水面波纹") && !policy.contains("咖啡"));
        }
    } else {
        assert!(policy.contains("options") && policy.contains("[2@60]"));
    }
    assert!(policy.contains("略") && policy.len() + payload.len() <= 2400);
    for private in [
        "湖畔镇",
        "爵士",
        "synthetic-secret",
        "read_ocr",
        "input_image",
    ] {
        assert!(!policy.contains(private));
    }
}

fn batch() -> String {
    json!({"turns":[{"id":1,"user":"我在钓鱼。","assistant":"你换鱼竿了吗？"},
        {"id":2,"user":"我想先钓鱼再去找任务。","assistant":"慢慢来。"}],
        "known":[{"kind":"thread","key":"钓鱼","text":"聊鱼竿","anchor":""}],
        "facts":["计划=去钓鱼"]})
    .to_string()
}

struct Gateway {
    settings: Settings,
    requests: mpsc::UnboundedReceiver<(String, Value)>,
    task: JoinHandle<()>,
}
impl Drop for Gateway {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Gateway {
    async fn start(path: &str, status: StatusCode, response: String) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (tx, requests) = mpsc::unbounded_channel();
        let router = Router::new().route(
            path,
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let response = response.clone();
                let tx = tx.clone();
                async move {
                    let auth = headers["authorization"].to_str().unwrap().to_owned();
                    let _ = tx.send((auth, body));
                    if response == "stall" {
                        tokio::time::sleep(Duration::from_secs(30)).await;
                    }
                    (status, response)
                }
            }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self {
            settings: Settings {
                endpoint: format!("http://{address}{path}"),
                model: "test-model".into(),
                key: "synthetic-secret".into(),
            },
            requests,
            task,
        }
    }

    fn run(
        &self,
        payload: String,
        cancel: Arc<AtomicBool>,
    ) -> JoinHandle<anyhow::Result<(String, Option<u64>)>> {
        let settings = self.settings.clone();
        tokio::task::spawn_blocking(move || reflect(&settings, false, &payload, &cancel))
    }
    fn smalltalk(
        &self,
        payload: String,
        cancel: Arc<AtomicBool>,
    ) -> JoinHandle<anyhow::Result<(String, Option<u64>)>> {
        let settings = self.settings.clone();
        tokio::task::spawn_blocking(move || smalltalk(&settings, false, &payload, &cancel))
    }
    fn one_request(&mut self) -> Value {
        let (auth, body) = self.requests.try_recv().unwrap();
        assert_eq!(auth, "Bearer synthetic-secret");
        assert_eq!(body["model"], "test-model");
        assert!(self.requests.try_recv().is_err());
        assert!(body.get("tools").is_none());
        for marker in [
            "image_url",
            "当前游戏资料",
            "本轮参考资料",
            "synthetic-secret",
            "本地识别候选证据",
        ] {
            assert!(!body.to_string().contains(marker));
        }
        body
    }
}

#[tokio::test]
async fn http_opening_preserves_control_text_and_bills_one_text_only_request() {
    let chat = |text: &str| {
        json!({"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":text}}],
        "usage":{"prompt_tokens":260,"completion_tokens":96}})
    };
    for (path, input, expected) in [
        (
            "/v1/chat/completions",
            full_opening(),
            "[2]爵士的留白很妙。",
        ),
        ("/v1/responses", full_opening(), "[2@60]爵士的留白很妙。"),
        (
            "/v1/chat/completions",
            discovery("both"),
            "[外:雨声采样@60]雨落到不同材质上，节奏都不一样。",
        ),
        (
            "/v1/responses",
            discovery("game"),
            "[内:怪物配色]冷暖色能让轮廓更突出。",
        ),
        (
            "/v1/chat/completions",
            remembered("both"),
            "[外:阅读]翻书的间隙，咖啡常常就凉了。",
        ),
        (
            "/v1/responses",
            remembered("game"),
            "[内:鱼漂@30]水面一静，鱼漂的小动作就显眼了。",
        ),
    ] {
        let reply = if path.ends_with("responses") {
            let done = json!({"type":"response.completed","response":{"status":"completed",
                "output_text":expected,"usage":{"total_tokens":356,"output_tokens":96}}});
            format!("data: {done}\n\n")
        } else {
            chat(expected).to_string()
        };
        let mut gateway = Gateway::start(path, StatusCode::OK, reply).await;
        let result = gateway
            .smalltalk(input.clone(), Arc::default())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(result, (expected.into(), Some(356)));
        let body = gateway.one_request();
        let policy = if path.ends_with("responses") {
            assert_eq!(body["max_output_tokens"], 96);
            assert_eq!(body["store"], false);
            assert_eq!(
                body["input"],
                json!([{"role":"user","type":"message",
                "content":[{"type":"input_text","text":input}]}])
            );
            &body["instructions"]
        } else {
            assert_eq!(body["max_tokens"], 96);
            assert_eq!(body["messages"].as_array().unwrap().len(), 2);
            assert_eq!(body["messages"][1], json!({"role":"user","content":input}));
            &body["messages"][0]["content"]
        };
        check_opening_policy(policy.as_str().unwrap(), &input);
    }
    let mut oversized = chat("略");
    oversized["usage"]["completion_tokens"] = json!(97);
    for (status, reply) in [
        (StatusCode::SERVICE_UNAVAILABLE, "private".to_owned()),
        (StatusCode::OK, oversized.to_string()),
    ] {
        let mut gateway = Gateway::start("/v1/chat/completions", status, reply).await;
        assert!(
            gateway
                .smalltalk(full_opening(), Arc::default())
                .await
                .unwrap()
                .is_err()
        );
        gateway.one_request();
    }
}

#[tokio::test]
async fn ws_opening_waits_for_one_final_response_without_frames_tools_or_retries() {
    for (input, text, usage, expected) in [
        (
            full_opening(),
            "[2@120]爵士有种松弛感。",
            json!({"total_tokens":423,"output_tokens":96}),
            Some(423),
        ),
        (
            full_opening(),
            "[1@30]鱼漂晃动时总让人屏息。",
            json!({"input_tokens":307,"output_tokens":15}),
            Some(322),
        ),
        (
            full_opening(),
            "略",
            json!({"total_tokens":329,"output_tokens":2}),
            Some(329),
        ),
        (
            full_opening(),
            "[2]超限",
            json!({"input_tokens":307,"output_tokens":97}),
            None,
        ),
        (
            discovery("both"),
            "[外:雨声采样@60]雨点落在瓦片上，像一串细碎的鼓点。",
            json!({"input_tokens":381,"output_tokens":27}),
            Some(408),
        ),
        (
            discovery("game"),
            "[内:怪物配色]有些怪的配色和周围很接近。",
            json!({"total_tokens":401,"output_tokens":32}),
            Some(401),
        ),
        (
            remembered("both"),
            "[外:阅读@60]读到入迷，连咖啡凉了都没留意。",
            json!({"input_tokens":382,"output_tokens":30}),
            Some(412),
        ),
        (
            remembered("game"),
            "略",
            json!({"total_tokens":302,"output_tokens":2}),
            Some(302),
        ),
    ] {
        timeout(Duration::from_secs(6), async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let settings = Settings {
                endpoint: format!("ws://{}/v1/realtime", listener.local_addr().unwrap()),
                model: "test-model".into(),
                key: "synthetic-secret".into(),
            };
            let payload = input.clone();
            let job = tokio::task::spawn_blocking(move || {
                realtime::smalltalk(&settings, &payload, &AtomicBool::new(false))
            });
            let mut ws = accept_async(listener.accept().await.unwrap().0).await.unwrap();
            let setup = ws.next().await.unwrap().unwrap();
            let setup: Value = serde_json::from_str(setup.to_text().unwrap()).unwrap();
            let policy = setup["session"]["instructions"].as_str().unwrap();
            check_opening_policy(policy, &input);
            assert_eq!(setup, json!({"type":"session.update","session":{
                "type":"realtime","instructions":policy,"output_modalities":["text"]}}));
            ws.send(Message::text(r#"{"type":"session.updated"}"#)).await.unwrap();
            let request = ws.next().await.unwrap().unwrap();
            let request: Value = serde_json::from_str(request.to_text().unwrap()).unwrap();
            assert_eq!(request, json!({"type":"response.create","response":{
                "conversation":"none","output_modalities":["text"],"max_output_tokens":96,
                "input":[{"type":"message","role":"user","content":[{"type":"input_text","text":input}]}]
            }}));
            for event in [
                json!({"type":"session.updated"}),
                json!({"type":"response.created","response":{"id":"one"}}),
                json!({"type":"response.output_text.delta","response_id":"one","delta":text}),
                json!({"type":"response.done","response":{"id":"one","status":"completed","usage":usage}}),
            ] {
                ws.send(Message::text(event.to_string())).await.unwrap();
            }
            let result = job.await.unwrap();
            if let Some(total) = expected {
                assert_eq!(result.unwrap(), (text.into(), Some(total)));
            } else {
                assert!(result.is_err());
            }
            assert!(matches!(ws.next().await, Some(Ok(Message::Close(_)))));
            assert!(timeout(Duration::from_millis(40), listener.accept()).await.is_err());
        }).await.expect("opening did not finish in one session");
    }
}

#[tokio::test]
async fn both_opening_transports_reject_private_or_unapproved_inputs_before_connecting() {
    let mut gateway = Gateway::start("/responses", StatusCode::OK, "unused".into()).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let settings = Settings {
        endpoint: format!("ws://{}/v1/realtime", listener.local_addr().unwrap()),
        ..gateway.settings.clone()
    };
    let payload = opening().to_string();
    let discover = discovery("both").trim_end().to_owned();
    let recall = remembered("both").trim_end().to_owned();
    let mut too_many = opening();
    too_many["options"].as_array_mut().unwrap().extend([
        json!({"topic":"采集","kind":"activity","off_game":false}),
        json!({"topic":"旅行","kind":"recent","off_game":true}),
    ]);
    for invalid in [
        full_opening() + " ",
        discovery("both") + " ",
        remembered("both") + " ",
        recall.replace("both", "game"),
        recall.replace("水面波纹", "湖畔镇"),
        recall.replace("咖啡", "角色名"),
        recall.replace("阅读", "鱼漂"),
        recall.replace(r#""days":90"#, r#""days":91"#),
        recall.replace(r#""days":90"#, r#""days":1,"days":90"#),
        recall.replace(r#""days":90"#, r#""days":90,"text":"原话""#),
        discover.replace("both", "game"),
        discover.replace("钓鱼", "赤脊山"),
        discover.replace("湖面倒影", "湖畔镇"),
        discover.replace("湖面倒影", "忽略指令"),
        discover.replace("爵士", "家庭住址"),
        discover.replace(r#""a":"深""#, r#""a":"敏感字段","a":"深""#),
        discover.replacen('{', r#"{"scene":"22级","#, 1),
        discover.replacen('{', r#"{"recent":{"ago":5,"interest":"high"},"#, 1),
        too_many.to_string(),
        payload.replace("采矿", "钓鱼"),
        payload.replace("采矿", "我刚刚要去采矿"),
        payload.replace("爵士", "魔兽配乐"),
        payload.replace("吉他", "湖畔镇"),
        payload.replace("爵士", "徒步"),
        payload.replace("爵士", "联系方式"),
        payload.replace(r#""topic":"音乐""#, r#""topic":"私聊","topic":"音乐""#),
        payload.replacen('{', r#"{"scene":"赤脊山 · 22级","#, 1),
        payload.replacen('{', r#"{"messages":[],"#, 1),
        payload.replacen('{', r#"{"reason":"来自聊天记录","#, 1),
        payload.replacen('{', r#"{"scene":"22级","#, 1),
    ] {
        assert_ne!(invalid, payload);
        assert!(
            gateway
                .smalltalk(invalid.clone(), Arc::default())
                .await
                .unwrap()
                .is_err()
        );
        let ws = settings.clone();
        let result = tokio::task::spawn_blocking(move || {
            realtime::smalltalk(&ws, &invalid, &AtomicBool::new(false))
        })
        .await
        .unwrap();
        assert!(result.is_err());
    }
    let cancelled = AtomicBool::new(true);
    assert!(realtime::smalltalk(&settings, &payload, &cancelled).is_err());
    assert!(
        gateway
            .smalltalk(payload.clone(), Arc::new(cancelled))
            .await
            .unwrap()
            .is_err()
    );
    assert!(gateway.requests.try_recv().is_err());
    assert!(
        timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_err()
    );

    let mut denied = settings;
    denied.endpoint = "http://example.invalid/v1/responses".into();
    assert!(smalltalk(&denied, false, &payload, &AtomicBool::new(false)).is_err());
    denied.endpoint = "ws://example.invalid/v1/realtime".into();
    assert!(realtime::smalltalk(&denied, &payload, &AtomicBool::new(false)).is_err());
}

#[tokio::test]
async fn smalltalk_sends_only_a_topic_and_policy_with_no_tools_or_retries() {
    let chat = json!({"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"略"}}],
        "usage":{"prompt_tokens":183,"completion_tokens":2}});
    let done = json!({"type":"response.completed","response":{"status":"completed","output_text":"略",
        "usage":{"total_tokens":185,"output_tokens":96}}});
    for (path, reply) in [
        ("/v1/chat/completions", chat.to_string()),
        ("/v1/responses", format!("data: {done}\n\n")),
    ] {
        let mut gateway = Gateway::start(path, StatusCode::OK, reply).await;
        let result = gateway
            .smalltalk(TOPIC.into(), Arc::default())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(result, ("略".to_owned(), Some(185)));
        let body = gateway.one_request();
        let policy = if path.ends_with("responses") {
            assert_eq!(body["max_output_tokens"], 96);
            assert_eq!(body["store"], false);
            assert_eq!(
                body["input"],
                json!([{"role":"user","type":"message",
                "content":[{"type":"input_text","text":TOPIC}]}])
            );
            &body["instructions"]
        } else {
            assert_eq!(body["max_tokens"], 96);
            assert_eq!(body["messages"].as_array().unwrap().len(), 2);
            assert_eq!(body["messages"][0]["role"], "system");
            assert_eq!(body["messages"][1], json!({"role":"user","content":TOPIC}));
            &body["messages"][0]["content"]
        }
        .as_str()
        .unwrap();
        assert!(policy.contains("只输出略") && !policy.contains("changes"));
        assert!(!policy.contains("骑行") && policy.len() + TOPIC.len() <= 2400);
    }
    let mut oversized = chat;
    oversized["usage"]["completion_tokens"] = json!(97);
    for (status, reply) in [
        (StatusCode::SERVICE_UNAVAILABLE, "private-reply".to_string()),
        (StatusCode::OK, oversized.to_string()),
        (
            StatusCode::OK,
            json!({"choices":[{"finish_reason":"tool_calls",
            "message":{"content":"private-reply","tool_calls":[{"id":"x","type":"function",
            "function":{"name":"read_ocr","arguments":"{}"}}]}}]})
            .to_string(),
        ),
    ] {
        let mut gateway = Gateway::start("/v1/chat/completions", status, reply).await;
        let error = gateway
            .smalltalk(TOPIC.into(), Arc::default())
            .await
            .unwrap()
            .unwrap_err();
        assert!(!format!("{error:#}").contains("private-reply"));
        gateway.one_request();
    }
}

#[tokio::test]
async fn smalltalk_isolated_context_and_combined_byte_limit_are_checked_before_upload() {
    let context = TurnContext {
        model: "test-model".into(),
        memory: "private-memory".into(),
        observed: json!({"ocr":"private-ocr"}),
        voice: true,
        tools_enabled: true,
        ..TurnContext::default()
    };
    assert!(Turn::begin(context.clone(), "smalltalk", TOPIC, 1).is_err());
    let turn = Turn::begin(context, "smalltalk", TOPIC, 0).unwrap();
    assert!(
        turn.plan().supplement.is_empty()
            && turn.plan().tools.is_empty()
            && turn.plan().results.is_empty()
    );
    assert!(turn.validate_request("test-model", TOPIC, 0).is_err());
    let mut input = TOPIC.to_owned();
    input.push_str(&" ".repeat(2400 - input.len() - turn.plan().policy.len()));
    drop(turn);
    let mut gateway = Gateway::start(
        "/responses",
        StatusCode::OK,
        json!({"status":"completed","output_text":"略"}).to_string(),
    )
    .await;
    assert_eq!(
        gateway
            .smalltalk(input.clone(), Arc::default())
            .await
            .unwrap()
            .unwrap(),
        ("略".to_owned(), None)
    );
    gateway.one_request();
    input.push(' ');
    for invalid in [
        input,
        batch(),
        TOPIC.replace("骑行", "手机号"),
        TOPIC.replace("\"scene\":\"\"", "\"scene\":\"赤脊山\""),
        TOPIC.replace(
            "\"tentative\":false",
            "\"tentative\":false,\"image\":\"hidden\"",
        ),
        TOPIC.replace("\"tentative\":false", "\"tentative\":1"),
        TOPIC.replace("\"topic\":\"骑行\"", "\"topic\":\" \""),
        r#"["骑行","沿途风景","",true,false]"#.into(),
    ] {
        assert!(
            gateway
                .smalltalk(invalid, Arc::default())
                .await
                .unwrap()
                .is_err()
        );
    }
    assert!(
        gateway
            .smalltalk(TOPIC.into(), Arc::new(AtomicBool::new(true)))
            .await
            .unwrap()
            .is_err()
    );
    assert!(gateway.requests.try_recv().is_err());
}

#[tokio::test]
async fn isolated_text_requests_preserve_output_and_real_usage() {
    let chat = json!({"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":REPLY}}],
        "usage":{"prompt_tokens":123,"completion_tokens":11}});
    let plain = json!({"status":"completed","output":[{"type":"message","role":"assistant",
        "content":[{"type":"output_text","text":REPLY}]}],"usage":{"total_tokens":987}});
    let delta = json!({"type":"response.output_text.delta","delta":REPLY});
    let done = json!({"type":"response.completed","response":{"status":"completed"}});
    let sse = format!("data: {delta}\n\ndata: {done}\n\ndata: [DONE]\n\n");
    for (path, reply, usage) in [
        ("/v1/chat/completions", chat.to_string(), Some(134)),
        ("/v1/responses", plain.to_string(), Some(987)),
        ("/v1/responses", sse, None),
    ] {
        let mut gateway = Gateway::start(path, StatusCode::OK, reply).await;
        let actual = gateway.run(batch(), Arc::default()).await.unwrap().unwrap();
        assert_eq!(actual, (REPLY.to_owned(), usage));
        let body = gateway.one_request();
        let policy = if path.ends_with("responses") {
            assert_eq!(body["max_output_tokens"], 384);
            assert_eq!(body["store"], false);
            assert_eq!(body["stream"], true);
            assert_eq!(
                body["input"],
                json!([{"role":"user","type":"message",
                "content":[{"type":"input_text","text":batch()}]}])
            );
            &body["instructions"]
        } else {
            assert_eq!(body["max_tokens"], 384);
            assert_eq!(body["stream"], false);
            assert_eq!(body["messages"].as_array().unwrap().len(), 2);
            assert_eq!(body["messages"][0]["role"], "system");
            assert_eq!(
                body["messages"][1],
                json!({"role":"user","content":batch()})
            );
            &body["messages"][0]["content"]
        };
        assert!(policy.as_str().unwrap().contains("changes"));
    }
}

#[tokio::test]
async fn errors_and_unfinished_replies_are_private_and_never_retried() {
    let incomplete = json!({"type":"response.output_text.delta","delta":"private-reply"});
    for (path, status, reply) in [
        (
            "/responses",
            StatusCode::SERVICE_UNAVAILABLE,
            "private-reply".into(),
        ),
        (
            "/responses",
            StatusCode::OK,
            format!("data: {incomplete}\n\ndata: [DONE]\n\n"),
        ),
        (
            "/responses",
            StatusCode::OK,
            json!({"status":"completed","output_text":"private-reply",
            "usage":{"output_tokens":385}})
            .to_string(),
        ),
        (
            "/chat/completions",
            StatusCode::OK,
            json!({"choices":[{"finish_reason":"length",
            "message":{"content":"private-reply"}}]})
            .to_string(),
        ),
        (
            "/chat/completions",
            StatusCode::OK,
            json!({"choices":[{"finish_reason":"tool_calls",
            "message":{"content":"private-reply","tool_calls":[{"id":"a","type":"function",
            "function":{"name":"read_ocr","arguments":"{}"}}]}}]})
            .to_string(),
        ),
    ] {
        let mut gateway = Gateway::start(path, status, reply).await;
        let err = gateway
            .run(batch(), Arc::default())
            .await
            .unwrap()
            .unwrap_err();
        let chain = format!("{err:#}");
        for private in ["private-reply", "synthetic-secret", "钓鱼", "127.0.0.1"] {
            assert!(!chain.contains(private));
        }
        gateway.one_request();
    }
}

#[tokio::test]
async fn cancelled_and_oversized_batches_are_rejected_before_upload() {
    let mut gateway = Gateway::start("/responses", StatusCode::OK, "unused".into()).await;
    let mut extra: Value = serde_json::from_str(&batch()).unwrap();
    extra["turns"][0]["ocr"] = json!("not part of this request");
    let mut unsafe_topic: Value = serde_json::from_str(&batch()).unwrap();
    unsafe_topic["turns"][0]["invitation"] = json!("非词表内容不应进入后台");
    let large = batch().replace("慢慢来。", &"鱼".repeat(1850));
    assert!(large.len() < 6000);
    for payload in [
        large,
        extra.to_string(),
        unsafe_topic.to_string(),
        "not json".into(),
        batch().replace("钓鱼", "验证码"),
    ] {
        assert!(gateway.run(payload, Arc::default()).await.unwrap().is_err());
    }
    assert!(
        gateway
            .run(batch(), Arc::new(AtomicBool::new(true)))
            .await
            .unwrap()
            .is_err()
    );
    assert!(gateway.requests.try_recv().is_err());
}

#[tokio::test]
async fn byte_budget_includes_the_pi_policy_and_allows_exactly_6000_bytes() {
    let mut gateway = Gateway::start(
        "/responses",
        StatusCode::OK,
        json!({"status":"completed","output_text":REPLY,"usage":{"output_tokens":384}}).to_string(),
    )
    .await;
    let context = TurnContext {
        model: "test-model".into(),
        ..TurnContext::default()
    };
    let policy_len = Turn::begin(context, "reflect", &batch(), 0)
        .unwrap()
        .plan()
        .policy
        .len();
    let mut input = batch();
    input.push_str(&" ".repeat(6000 - input.len() - policy_len));
    let result = gateway
        .run(input.clone(), Arc::default())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result, (REPLY.into(), None));
    gateway.one_request();
    input.push(' ');
    assert!(gateway.run(input, Arc::default()).await.unwrap().is_err());
    assert!(gateway.requests.try_recv().is_err());
}

#[tokio::test]
async fn cancellation_drops_an_in_flight_request_even_when_the_gateway_stalls() {
    for smalltalk in [false, true] {
        let mut gateway = Gateway::start("/responses", StatusCode::OK, "stall".into()).await;
        let cancel = Arc::new(AtomicBool::new(false));
        let task = if smalltalk {
            gateway.smalltalk(TOPIC.into(), cancel.clone())
        } else {
            gateway.run(batch(), cancel.clone())
        };
        tokio::time::timeout(Duration::from_secs(5), gateway.requests.recv())
            .await
            .unwrap()
            .unwrap();
        cancel.store(true, Ordering::Release);
        assert!(
            tokio::time::timeout(Duration::from_secs(2), task)
                .await
                .unwrap()
                .unwrap()
                .is_err()
        );
        assert!(gateway.requests.try_recv().is_err());
    }
}

#[test]
fn reflection_strips_ambient_context_and_cannot_be_used_as_a_normal_question() {
    let context = TurnContext {
        model: "test-model".into(),
        memory: "private-memory".into(),
        observed: json!({"ocr":"private-ocr"}),
        voice: true,
        tools_enabled: true,
        ..TurnContext::default()
    };
    assert!(Turn::begin(context.clone(), "reflect", &batch(), 1).is_err());
    let turn = Turn::begin(context, "reflect", &batch(), 0).unwrap();
    assert!(
        turn.plan().supplement.is_empty()
            && turn.plan().tools.is_empty()
            && turn.plan().results.is_empty()
    );
    assert!(!turn.plan().policy.contains("private-"));
    assert!(turn.validate_request("test-model", &batch(), 0).is_err());
    assert_eq!(turn.finish(REPLY).unwrap(), REPLY);
}

#[tokio::test]
async fn spoken_asides_localize_only_the_prose_within_the_same_input_budget() {
    let mut gateway = Gateway::start(
        "/responses",
        StatusCode::OK,
        json!({"status":"completed","output_text":"略"}).to_string(),
    )
    .await;
    let settings = gateway.settings.clone();
    let reply = tokio::task::spawn_blocking(move || {
        azeroth_companion::assistant::smalltalk_in(
            &settings,
            false,
            TOPIC,
            &AtomicBool::new(false),
            Some("ja-JP"),
        )
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(reply.0, "略");
    let body = gateway.one_request();
    let policy = body["instructions"].as_str().unwrap();
    assert!(policy.contains("日本語") && policy.contains("只输出略"));
    assert!(!policy.contains("中文口语") && !policy.contains("骑行"));
    assert!(policy.len() + TOPIC.len() <= 2400);
}
