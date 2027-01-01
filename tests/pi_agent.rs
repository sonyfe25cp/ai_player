//! Use the real Pi Agent Core worker and Rust HTTP transport. All model
//! requests go to ephemeral loopback listeners with synthetic credentials.
use axum::{Json, Router, http::HeaderMap, routing::post};
use azeroth_companion::{
    assistant::{QuestionEvent, Settings, Turn as History, ask_agent},
    pi::{Turn, TurnContext},
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::{net::TcpListener, sync::mpsc, task::JoinHandle};

struct Gateway {
    settings: Settings,
    requests: mpsc::UnboundedReceiver<(String, Value)>,
    server: JoinHandle<()>,
}

impl Gateway {
    async fn start(path: &str, token: &str, responses: Vec<String>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (tx, requests) = mpsc::unbounded_channel();
        let responses = Arc::new(Mutex::new(responses.into_iter()));
        let route =
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let responses = responses.clone();
                let tx = tx.clone();
                async move {
                    let auth = headers.get("authorization").unwrap().to_str().unwrap();
                    tx.send((auth.to_owned(), body)).unwrap();
                    responses.lock().unwrap().next().unwrap_or_else(|| {
                        json!({"error":{"code":"unexpected_request"}}).to_string()
                    })
                }
            });
        let router = Router::new().route(path, route);
        let server = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        Self {
            settings: Settings {
                endpoint: format!("http://{address}{path}"),
                model: "mock-model".into(),
                key: token.into(),
            },
            requests,
            server,
        }
    }

    async fn ask(
        &self,
        mode: &'static str,
        question: &'static str,
    ) -> anyhow::Result<(String, Vec<QuestionEvent>)> {
        let settings = self.settings.clone();
        tokio::task::spawn_blocking(move || {
            let context = TurnContext {
                model: settings.model.clone(),
                memory: "MEMORY_ONLY_A".into(),
                observed: json!({"label":"OBSERVED_ONLY_A"}),
                ..TurnContext::default()
            };
            let history = [History {
                question: "HISTORY_ONLY_A".into(),
                answer: "ANSWER_ONLY_A".into(),
            }];
            let images: &[&[u8]] = if mode == "focus" { &[&[1], &[2]] } else { &[] };
            let turn = Turn::begin(context, mode, question, images.len())?;
            let mut events = Vec::new();
            let answer = ask_agent(
                &settings,
                turn,
                question,
                &history,
                images,
                false,
                &mut |event| {
                    events.push(event);
                    Ok(())
                },
            )?;
            Ok((answer, events))
        })
        .await
        .unwrap()
    }

    fn next(&mut self) -> Value {
        let (auth, body) = self.requests.try_recv().unwrap();
        assert_eq!(auth, format!("Bearer {}", self.settings.key));
        assert_eq!(body["model"], self.settings.model);
        for secret in ["fake-key-A", "fake-key-B"] {
            assert!(!body.to_string().contains(secret));
        }
        body
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn event(data: Value) -> String {
    format!("data: {data}\n\n")
}

#[tokio::test]
async fn explicit_observation_projection_reaches_one_text_request_without_tools_or_other_turns() {
    use azeroth_companion::{
        model,
        session_state::FrameLedger,
        timeline::{Reading, TimelineView},
    };
    use std::time::Instant;
    let mut gateway = Gateway::start(
        "/v1/responses",
        "fake-key-A",
        vec![event(json!({"type":"response.completed","response":{"status":"completed","output_text":"建议仅供讨论"}}))],
    )
    .await;
    let settings = gateway.settings.clone();
    let answer = tokio::task::spawn_blocking(move || {
        let now = Instant::now();
        let ledger = FrameLedger::default();
        let view = TimelineView {
            game: Some(model::GAME.into()),
            revision: Some(model::REVISION.into()),
            last_zone: Some(Reading {
                value: "艾尔文森林".into(),
                stamp: ledger.stamp(1, now, (800, 600)),
            }),
            ..TimelineView::default()
        };
        let context = TurnContext {
            game: model::GAME.into(),
            model: settings.model.clone(),
            observed: json!({"近期观测":view.model_evidence(now)}),
            tools_enabled: false,
            ..TurnContext::default()
        };
        let question = "结合近期观测：有什么建议？";
        let turn = Turn::begin(context, "qa", question, 0).unwrap();
        ask_agent(&settings, turn, question, &[], &[], false, &mut |_| Ok(())).unwrap()
    })
    .await
    .unwrap();
    assert_eq!(answer, "建议仅供讨论");
    let body = gateway.next();
    let text = body.to_string();
    assert!(text.contains("近期观测") && text.contains("艾尔文森林") && text.contains("提问时"));
    assert!(!text.contains("input_image") && body.get("tools").is_none());
    assert!(gateway.requests.try_recv().is_err());
}

#[tokio::test]
async fn casual_turn_streams_the_point_without_replaying_game_history_or_a_second_request() {
    let point = "停半拍，钢琴的尾音才有地方落。";
    let response = event(json!({"type":"response.output_text.delta","delta":"[+"}))
        + &event(json!({"type":"response.output_text.delta","delta":"深]"}))
        + &event(json!({"type":"response.output_text.delta","delta":point}))
        + &event(json!({"type":"response.output_text.delta","delta":"你呢？"}))
        + &event(json!({"type":"response.output_text.delta","delta":"\n~外:"}))
        + &event(json!({"type":"response.output_text.delta","delta":"旧唱片"}))
        + &event(json!({"type":"response.output_text.delta","delta":"|"}))
        + &event(json!({"type":"response.output_text.delta","delta":"雨声"}))
        + &event(json!({"type":"response.output_text.delta","delta":"采样"}))
        + &event(
            json!({"type":"response.completed","response":{"status":"completed",
            "output_text":format!("[+深]{point}你呢？\n~外:旧唱片|雨声采样")}}),
        );
    let mut gateway = Gateway::start("/v1/responses", "fake-key-A", vec![response]).await;
    let settings = gateway.settings.clone();
    let (answer, events) = tokio::task::spawn_blocking(move || {
        let q = "为什么？";
        let receipt = azeroth_companion::pi::Decision::default();
        let context = TurnContext {
            decision: Some(receipt.clone()),
            model: settings.model.clone(),
            game: "PRIVATE_GAME".into(),
            memory: json!({"对话":{"自主":true,"灵感":"both","主题":"音乐","轮次":3,
                "上轮":{"玩家":"钢琴","溪灯":"上一句内容"}}})
            .to_string(),
            observed: json!({"private":"PRIVATE_OCR"}),
            dialogue: Some(azeroth_companion::pi::Dialogue {
                ask: true,
                close: false,
            }),
            ..TurnContext::default()
        };
        let turn = Turn::begin(context, "qa", q, 0).unwrap();
        let history = [History {
            question: "PRIVATE_HISTORY".into(),
            answer: "PRIVATE_ANSWER".into(),
        }];
        let mut events = Vec::new();
        let answer = ask_agent(&settings, turn, q, &history, &[], false, &mut |event| {
            assert!(receipt.concept().is_none() && receipt.association().is_none());
            events.push(event);
            Ok(())
        })
        .unwrap();
        assert_eq!(receipt.concept(), Some(("旧唱片", true)));
        assert_eq!(receipt.association(), Some("雨声采样"));
        (answer, events)
    })
    .await
    .unwrap();
    assert_eq!(answer, point);
    assert!(events.contains(&QuestionEvent::Partial(point.into())));
    assert!(!events.iter().any(
        |e| matches!(e,QuestionEvent::Partial(s) if s.contains("你呢") || s.contains("旧唱片") || s.contains("雨声") || s.contains(['[',']','~','|']))
    ));
    let body = gateway.next();
    assert_eq!(body["max_output_tokens"], 160);
    assert!(body.get("tools").is_none());
    let text = body.to_string();
    assert!(text.contains("上一句内容") && text.contains("为什么？"));
    assert!(!text.contains("PRIVATE_") && !text.contains("input_image"));
    assert!(gateway.requests.try_recv().is_err());
}

#[test]
fn pi_only_records_authorized_concepts_and_associations_on_completed_open_turns() {
    use azeroth_companion::pi::{Decision, Dialogue};
    for (scope, raw, expected, concept, association) in [
        (
            "both",
            "[=说]好听。\n~外:旧唱片",
            "好听。",
            Some(("旧唱片", true)),
            None,
        ),
        (
            "game",
            "[+深]颜色很亮。~内:怪物配色|环境光",
            "颜色很亮。",
            Some(("怪物配色", false)),
            Some("环境光"),
        ),
        (
            "game",
            "[=说]好听。\n~外:旧唱片|雨声采样",
            "好听。",
            None,
            None,
        ),
        (
            "",
            "[=说]继续吧。\n~内:怪物配色|环境光",
            "继续吧。",
            None,
            None,
        ),
        ("both", "[=说]好听。~外:旧唱片|湖畔镇", "好听。", None, None),
        (
            "both",
            "[=说]好听。~外:旧唱片|爵士|咖啡",
            "好听。",
            None,
            None,
        ),
        (
            "both",
            "[-收]好，先歇会儿。\n~外:旧唱片|雨声采样",
            "好，先歇会儿。",
            None,
            None,
        ),
        ("both", "[-静]\n~外:旧唱片|雨声采样", "", None, None),
    ] {
        let receipt = Decision::default();
        let mut memory = json!({"对话":{"自主":true,"轮次":2}});
        if !scope.is_empty() {
            memory["对话"]["灵感"] = json!(scope);
        }
        let context = TurnContext {
            model: "test-model".into(),
            memory: memory.to_string(),
            dialogue: Some(Dialogue {
                ask: true,
                close: false,
            }),
            decision: Some(receipt.clone()),
            ..TurnContext::default()
        };
        let turn = Turn::begin(context, "qa", "嗯，继续。", 0).unwrap();
        assert_eq!(turn.finish(raw).unwrap(), expected, "{raw}");
        assert_eq!(receipt.concept(), concept, "{raw}");
        assert_eq!(receipt.association(), association, "{raw}");
    }
}

#[tokio::test]
async fn a_deliberate_pause_is_a_success_with_no_visible_tokens_or_retry() {
    use azeroth_companion::pi::{Action, Choice, Decision, Dialogue, Interest};
    let raw = event(json!({"type":"response.output_text.delta","delta":"[-"}))
        + &event(json!({"type":"response.output_text.delta","delta":"静]"}))
        + &event(
            json!({"type":"response.completed","response":{"status":"completed","output_text":"[-静]"}}),
        );
    let mut gateway = Gateway::start("/v1/responses", "fake-key-A", vec![raw]).await;
    let settings = gateway.settings.clone();
    tokio::task::spawn_blocking(move || {
        let q = "哦。";
        let decision = Decision::default();
        let context = TurnContext {
            model: settings.model.clone(),
            memory: json!({"对话":{"自主":true,"主题":"音乐","轮次":2,"场景":"可能正忙或有预警"}})
                .to_string(),
            dialogue: Some(Dialogue {
                ask: true,
                close: false,
            }),
            decision: Some(decision.clone()),
            ..Default::default()
        };
        let turn = Turn::begin(context, "qa", q, 0).unwrap();
        let answer = ask_agent(&settings, turn, q, &[], &[], false, &mut |event| {
            assert_eq!(decision.get(), None);
            assert!(!matches!(event, QuestionEvent::Partial(_)));
            Ok(())
        })
        .unwrap();
        assert_eq!(answer, "");
        assert_eq!(
            decision.get(),
            Some(Choice {
                interest: Interest::Low,
                action: Action::Quiet
            })
        );
    })
    .await
    .unwrap();
    let body = gateway.next();
    assert!(body.to_string().contains("可能正忙或有预警"));
    assert!(body.get("tools").is_none() && gateway.requests.try_recv().is_err());
}

#[tokio::test]
async fn real_pi_resumes_after_streamed_tool_calls_then_focus_isolated_on_a_new_destination() {
    let tools = event(
        json!({"type":"response.completed","response":{"status":"completed",
        "output":[
            {"type":"function_call","id":"fc_01","call_id":"call_01","name":"search_knowledge",
                "arguments":"{\"query\":\"黑石勇士\"}","status":"completed"},
            {"type":"function_call","id":"fc_02","call_id":"call_02","name":"recall_memory",
                "arguments":"{}","status":"completed"}
        ]}}),
    );
    let finished = event(json!({"type":"response.output_text.delta","delta":"继续"}))
        + &event(
            json!({"type":"response.completed","response":{"status":"completed","output_text":"继续刚才的计划。"}}),
        );
    let mut first = Gateway::start("/v1/responses", "fake-key-A", vec![tools, finished]).await;
    let (answer, events) = first.ask("qa", "接着刚刚的话说。").await.unwrap();
    assert_eq!(answer, "继续刚才的计划。");
    assert!(events.contains(&QuestionEvent::Partial("继续".into())));
    let audits: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            QuestionEvent::Sources(sources) => Some(sources),
            _ => None,
        })
        .collect();
    assert_eq!(audits.len(), 1);
    assert!(
        audits[0]
            .iter()
            .any(|s| s.id == "monster:blackrock-champion")
    );
    assert!(
        audits[0]
            .iter()
            .all(|s| s.revision == azeroth_companion::model::REVISION
                && s.source.starts_with("https://wuxianwow.com/"))
    );
    assert_eq!(
        events.last(),
        Some(&QuestionEvent::Sources(audits[0].clone()))
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| **e == QuestionEvent::Ready)
            .count(),
        2
    );
    let initial = first.next();
    let offered: Vec<_> = initial["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(offered.len(), 3);
    for name in ["search_knowledge", "recall_memory", "read_ocr"] {
        assert!(offered.contains(&name));
    }
    assert!(initial.to_string().contains("MEMORY_ONLY_A"));
    assert!(!initial.to_string().contains("黑石勇士"));
    let continuation = first.next();
    assert!(continuation.get("tools").is_none());
    let input = continuation["input"].as_array().unwrap();
    let replay = &input[input.len() - 4..];
    assert_eq!(replay[0]["type"], "function_call");
    assert_eq!(replay[0]["call_id"], "call_01");
    assert_eq!(replay[2]["type"], "function_call_output");
    assert_eq!(replay[2]["call_id"], "call_01");
    assert!(replay[2]["output"].as_str().unwrap().contains("黑石勇士"));
    assert_eq!(replay[3]["call_id"], "call_02");
    assert!(
        replay[3]["output"]
            .as_str()
            .unwrap()
            .contains("MEMORY_ONLY_A")
    );
    assert!(first.requests.try_recv().is_err());

    let reply = json!({"choices":[{"message":{"role":"assistant","content":"你现在 31 级。"},"finish_reason":"stop"}]});
    let mut second = Gateway::start(
        "/v1/chat/completions",
        "fake-key-B",
        vec![reply.to_string()],
    )
    .await;
    let (answer, focused_events) = second.ask("focus", "我几级？").await.unwrap();
    assert_eq!(answer, "你现在 31 级。");
    assert!(
        !focused_events
            .iter()
            .any(|e| matches!(e, QuestionEvent::Sources(_)))
    );
    let focused = second.next();
    assert!(focused.get("tools").is_none());
    assert_eq!(focused["messages"].as_array().unwrap().len(), 2);
    let parts = &focused["messages"][1]["content"];
    assert_eq!(parts[1]["image_url"]["url"], "data:image/jpeg;base64,AQ==");
    assert_eq!(parts[2]["image_url"]["url"], "data:image/jpeg;base64,Ag==");
    for private in ["ONLY_A", "黑石勇士", "call_01", "继续刚才的计划"] {
        assert!(!focused.to_string().contains(private));
    }
    assert!(second.requests.try_recv().is_err());
}

#[test]
fn pi_recovers_the_thread_and_looks_up_the_right_game_after_raw_turns_expire() -> anyhow::Result<()>
{
    use azeroth_companion::{
        memory::{Memory, Scope},
        model::GAME,
    };
    let db = Memory::in_memory()?;
    let scope = Scope::new(GAME, "玩家A", "网关A");
    db.record_turn(
        &scope,
        "我喜欢自己探索，下次再聊暴风城监狱的故事。",
        "记下了。",
    )?;
    for n in 0..9 {
        db.record_turn(&scope, &format!("无关交流{n}"), "结束。")?;
    }
    let query = "接着上次没聊完的说吧。";
    let context = TurnContext {
        model: "test".into(),
        memory: db.context(&scope, query)?,
        tools_enabled: false,
        ..TurnContext::default()
    };
    let turn = Turn::begin(context, "qa", query, 0)?;
    let evidence = &turn.plan().supplement;
    assert!(turn.plan().tools.is_empty());
    assert!(evidence.contains("自己探索") && evidence.contains("故事背景"));
    assert!(evidence.contains("暴风城监狱") && evidence.contains("instance:34"));
    assert!(!evidence.contains("下次再聊暴风城监狱"));
    assert_eq!(turn.finish("聊聊监狱暴动吧。")?, "聊聊监狱暴动吧。");
    db.record_turn(&scope, "别再聊暴风城监狱了。", "好。")?;
    let context = TurnContext {
        model: "test".into(),
        memory: db.context(&scope, query)?,
        ..TurnContext::default()
    };
    let turn = Turn::begin(context, "qa", query, 0)?;
    assert!(!turn.plan().supplement.contains("instance:34"));
    turn.finish("好。")?;
    Ok(())
}

fn chat_tool(name: &str) -> String {
    json!({"choices":[{"finish_reason":"tool_calls","message":{"role":"assistant","content":null,
        "tool_calls":[{"type":"function","id":"call_a","function":{"name":name,"arguments":"{}"}}]
    }}]})
    .to_string()
}

#[tokio::test]
async fn chat_tools_replay_once_and_an_unavailable_tool_never_reaches_a_follow_up() {
    let final_text = json!({"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"收到。"}}]});
    let mut gateway = Gateway::start(
        "/v1/chat/completions",
        "fake-key-A",
        vec![
            chat_tool("read_ocr"),
            final_text.to_string(),
            chat_tool("read_transcript"),
            chat_tool("shell"),
        ],
    )
    .await;
    assert_eq!(
        gateway.ask("qa", "有什么新线索？").await.unwrap().0,
        "收到。"
    );
    let initial = gateway.next();
    assert!(
        initial["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["function"]["name"] == "read_ocr")
    );
    let second = gateway.next();
    let messages = second["messages"].as_array().unwrap();
    assert_eq!(
        messages[messages.len() - 2]["tool_calls"][0]["id"],
        "call_a"
    );
    let result = messages.last().unwrap();
    assert_eq!(result["role"], "tool");
    assert_eq!(result["tool_call_id"], "call_a");
    assert!(
        result["content"]
            .as_str()
            .unwrap()
            .contains("OBSERVED_ONLY_A")
    );
    for _ in 0..2 {
        assert!(gateway.ask("qa", "继续").await.is_err());
        gateway.next();
        assert!(gateway.requests.try_recv().is_err());
    }
}

#[tokio::test]
async fn spoken_qa_uses_the_selected_language_without_a_translation_request() {
    for (locale, expected) in [
        ("ja-JP", "日语"),
        ("en-US", "美式英语"),
        ("bad-locale", "中文"),
    ] {
        let mut gateway = Gateway::start(
            "/v1/responses", "fake-key-A",
            vec![event(json!({"type":"response.completed","response":{"status":"completed","output_text":"OK"}}))],
        ).await;
        let settings = gateway.settings.clone();
        let answer = tokio::task::spawn_blocking(move || {
            let context = TurnContext {
                model: settings.model.clone(),
                reply_locale: Some(locale),
                tools_enabled: false,
                ..TurnContext::default()
            };
            let question = "请解释中文地名的含义";
            let turn = Turn::begin(context, "qa", question, 0).unwrap();
            ask_agent(&settings, turn, question, &[], &[], false, &mut |_| Ok(())).unwrap()
        })
        .await
        .unwrap();
        assert_eq!(answer, "OK");
        let request = gateway.next();
        let policy = request["instructions"].as_str().unwrap();
        assert!(policy.contains(expected) && policy.contains("不代操作"));
        assert!(!policy.contains("bad-locale"));
        assert!(
            request["input"]
                .to_string()
                .contains("请解释中文地名的含义")
        );
        assert!(gateway.requests.try_recv().is_err());
    }
}
