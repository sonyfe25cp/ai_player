use azeroth_companion::{
    assistant::Settings,
    pi::{Action, Decision, Dialogue, Interest, SharedContext, TurnContext},
    realtime::{Event, Live, VideoFrame, VoiceSample},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::{SinkExt, StreamExt};
use image::{Rgba, RgbaImage};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    net::{TcpListener, TcpStream},
    time::{sleep, timeout},
};
use tokio_tungstenite::{WebSocketStream, accept_async, tungstenite::Message};

type Socket = WebSocketStream<TcpStream>;

fn frame(seq: u64, color: [u8; 4]) -> Arc<VideoFrame> {
    Arc::new(VideoFrame {
        seq,
        time: Instant::now(),
        preview: RgbaImage::from_pixel(320, 180, Rgba(color)),
    })
}

async fn emit(ws: &mut Socket, event: Value) {
    ws.send(Message::text(event.to_string())).await.unwrap();
}

async fn receive(ws: &mut Socket) -> Value {
    loop {
        let message = ws.next().await.unwrap().unwrap();
        if message.is_ping() || message.is_pong() {
            continue;
        }
        let event: Value = serde_json::from_str(message.to_text().unwrap()).unwrap();
        if event["type"] == "conversation.item.create" {
            let mut item = event["item"].clone();
            if item["id"].is_null() {
                item["id"] = json!("mock_item");
            }
            for kind in ["conversation.item.added", "conversation.item.done"] {
                emit(ws, json!({"type":kind, "item":item})).await;
            }
        }
        return event;
    }
}

async fn private_request(ws: &mut Socket) -> Value {
    loop {
        let event = receive(ws).await;
        match event["type"].as_str() {
            Some("conversation.item.delete") => {}
            Some("response.create") => return event,
            other => panic!("unexpected packet before private request: {other:?}"),
        }
    }
}

async fn visual_request(ws: &mut Socket) -> Value {
    // After a private epoch a visual response must reference a new item,
    // never a skipped queued image or a deleted previous-epoch image.
    let mut fresh = Vec::new();
    loop {
        let event = receive(ws).await;
        match event["type"].as_str() {
            Some("conversation.item.create") => {
                image_bytes(&event);
                fresh.push(event["item"]["id"].clone());
            }
            Some("conversation.item.delete") => {
                fresh.retain(|id| id != &event["item_id"]);
            }
            Some("response.create") => {
                let references: Vec<_> = event["response"]["input"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|part| part["type"] == "item_reference")
                    .collect();
                assert!(!references.is_empty());
                assert!(references.iter().all(|p| fresh.contains(&p["id"])));
                return event;
            }
            other => panic!("unexpected visual packet: {other:?}"),
        }
    }
}

fn image_bytes(event: &Value) -> Vec<u8> {
    assert_eq!(event["type"], "conversation.item.create");
    let content = event["item"]["content"].as_array().unwrap();
    assert!(content.iter().any(|part| part["type"] == "input_text"));
    let url = content
        .iter()
        .find(|part| part["type"] == "input_image")
        .unwrap()["image_url"]
        .as_str()
        .unwrap();
    let bytes = STANDARD
        .decode(url.strip_prefix("data:image/jpeg;base64,").unwrap())
        .unwrap();
    image::load_from_memory(&bytes).unwrap();
    bytes
}

async fn begin(ws: &mut Socket, request: &Value, id: &str, delta: &str) {
    assert_eq!(request["type"], "response.create");
    emit(
        ws,
        json!({"type":"response.created", "response":{
            "id":id, "status":"in_progress", "metadata":request["response"]["metadata"]
        }}),
    )
    .await;
    emit(
        ws,
        json!({"type":"response.output_text.delta", "response_id":id, "delta":delta}),
    )
    .await;
}

async fn complete(ws: &mut Socket, id: &str, text: &str) {
    emit(
        ws,
        json!({"type":"response.done", "response":{
            "id":id, "status":"completed", "output":[{"type":"message","role":"assistant",
            "content":[{"type":"output_text","text":text}]}]
        }}),
    )
    .await;
}

async fn connect() -> (Live, Socket, Arc<Mutex<Arc<VideoFrame>>>) {
    connect_with(None).await
}

async fn connect_with(
    context: Option<SharedContext>,
) -> (Live, Socket, Arc<Mutex<Arc<VideoFrame>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let settings = Settings {
        endpoint: format!("ws://{}/v1/realtime", listener.local_addr().unwrap()),
        model: "demo".into(),
        key: "test".into(),
    };
    let frames = Arc::new(Mutex::new(frame(1, [255, 0, 0, 255])));
    let source = frames.clone();
    let feed = move || Some(source.lock().unwrap().clone());
    let live = match context {
        Some(agent) => Live::start_with_agent(&settings, feed, agent),
        None => Live::start(&settings, feed),
    }
    .unwrap();
    let mut ws = accept_async(listener.accept().await.unwrap().0)
        .await
        .unwrap();
    emit(&mut ws, json!({"type":"session.created"})).await;
    assert_eq!(receive(&mut ws).await["type"], "session.update");
    (live, ws, frames)
}

async fn start() -> (Live, Socket, Arc<Mutex<Arc<VideoFrame>>>, Vec<u8>) {
    let (live, mut ws, frames) = connect().await;
    emit(&mut ws, json!({"type":"session.updated"})).await;
    let first = image_bytes(&receive(&mut ws).await);
    let request = receive(&mut ws).await;
    begin(&mut ws, &request, "r1", "目标").await;
    expect_text(&live, false, "目标").await;
    (live, ws, frames, first)
}

#[tokio::test]
async fn realtime_sources_arrive_only_with_their_completed_player_reply() {
    timeout(Duration::from_secs(8), async {
        let context = SharedContext::new(TurnContext {
            model: "demo".into(),
            ..Default::default()
        });
        context.manage_automatic();
        let (live, mut ws, frames) = connect_with(Some(context)).await;
        emit(&mut ws, json!({"type":"session.updated"})).await;
        image_bytes(&receive(&mut ws).await);
        *frames.lock().unwrap() = frame(70, [0, 255, 0, 255]);
        live.ask("悬赏黑石氏族任务怎么做？".into()).unwrap();
        let request = loop {
            let packet = receive(&mut ws).await;
            if packet["type"] == "response.create" {
                break packet;
            }
        };
        begin(&mut ws, &request, "cited", "先核对任务。").await;
        loop {
            match live.poll_with_sources() {
                Some((Event::Partial(_), sources)) => {
                    assert!(sources.is_empty());
                    break;
                }
                Some((_, sources)) => assert!(sources.is_empty()),
                None => sleep(Duration::from_millis(5)).await,
            }
        }
        complete(&mut ws, "cited", "先核对任务。").await;
        loop {
            match live.poll_with_sources() {
                Some((Event::Final(text), sources)) => {
                    assert_eq!(text, "先核对任务。");
                    assert!(
                        sources.iter().any(|s| s.id == "quest:128"
                            && s.source == "https://wuxianwow.com/quest/128")
                    );
                    assert!(
                        sources
                            .iter()
                            .all(|s| s.revision == azeroth_companion::model::REVISION)
                    );
                    break;
                }
                Some((_, sources)) => assert!(sources.is_empty()),
                None => sleep(Duration::from_millis(5)).await,
            }
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn confirmed_speech_anchors_openai_visual_turn_and_restores_fresh_stream() {
    timeout(Duration::from_secs(8), async {
        let context = SharedContext::new(TurnContext {
            model: "demo".into(),
            observed: json!({"ocr":"later-frame-ocr"}),
            reply_locale: Some("ko-KR"),
            ..TurnContext::default()
        });
        context.manage_automatic();
        let (live, mut ws, frames) = connect_with(Some(context.clone())).await;
        emit(&mut ws, json!({"type":"session.updated"})).await;
        let original = receive(&mut ws).await;
        image_bytes(&original);
        let spoken = frame(21, [0, 255, 0, 255]);
        let sample = VoiceSample::new(spoken.clone(), spoken.time, || true).unwrap();
        *frames.lock().unwrap() = frame(22, [0, 0, 255, 255]);
        live.ask_with_sample("刚才发生了什么变化？".into(), Some(sample))
            .unwrap();
        let deletion = receive(&mut ws).await;
        assert_eq!(deletion["type"], "conversation.item.delete");
        assert_eq!(deletion["item_id"], original["item"]["id"]);
        let anchored = receive(&mut ws).await;
        assert!(
            anchored["item"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("#21")
        );
        let rgb = image::load_from_memory(&image_bytes(&anchored))
            .unwrap()
            .to_rgb8();
        assert!(rgb.get_pixel(0, 0)[1] > 220);
        let question = receive(&mut ws).await;
        let input = question["response"]["input"].as_array().unwrap();
        assert_eq!(input.len(), 2);
        assert_eq!(input[0]["id"], anchored["item"]["id"]);
        assert!(question.to_string().contains("玩家说完附近"));
        let policy = question["response"]["instructions"].as_str().unwrap();
        assert!(policy.contains("韩语") && policy.contains("「略」"));
        assert!(!policy.contains("中文游戏陪玩"));
        assert!(!question.to_string().contains("later-frame-ocr"));
        begin(&mut ws, &question, "anchor", "有一个绿色目标。").await;
        expect_text(&live, false, "有一个绿色目标。").await;
        *frames.lock().unwrap() = frame(23, [0, 0, 255, 255]);
        assert!(
            timeout(Duration::from_millis(1200), receive(&mut ws))
                .await
                .is_err()
        );
        complete(&mut ws, "anchor", "有一个绿色目标。").await;
        expect_text(&live, true, "有一个绿色目标。").await;
        let deletion = receive(&mut ws).await;
        assert_eq!(deletion["type"], "conversation.item.delete");
        assert_eq!(deletion["item_id"], anchored["item"]["id"]);
        let fresh = receive(&mut ws).await;
        assert!(
            fresh["item"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("#23")
        );
        let rgb = image::load_from_memory(&image_bytes(&fresh))
            .unwrap()
            .to_rgb8();
        assert!(rgb.get_pixel(0, 0)[2] > 220);

        // Revocation after the utterance but before sampling falls back to
        // the current authorized frame, never the invalid historical image.
        let stale = frame(24, [0, 255, 0, 255]);
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let guard = calls.clone();
        let sample = VoiceSample::new(stale.clone(), stale.time, move || {
            guard.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 2
        })
        .unwrap();
        *frames.lock().unwrap() = frame(25, [255, 0, 0, 255]);
        live.ask_with_sample("这个是什么？".into(), Some(sample))
            .unwrap();
        let deletion = receive(&mut ws).await;
        assert_eq!(deletion["type"], "conversation.item.delete");
        let current = receive(&mut ws).await;
        assert!(
            current["item"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("#25")
        );
        let request = receive(&mut ws).await;
        assert_eq!(request["response"]["input"][0]["id"], current["item"]["id"]);
        assert!(!request.to_string().contains("玩家说完附近"));
        begin(&mut ws, &request, "fallback", "").await;
        complete(&mut ws, "fallback", "当前画面。").await;
        expect_text(&live, true, "当前画面。").await;
    })
    .await
    .expect("voice-frame binding did not finish");
}

#[tokio::test]
async fn visual_question_upgrades_the_overview_and_references_only_the_detail() {
    timeout(Duration::from_secs(8), async {
        let context = SharedContext::new(TurnContext {
            model: "demo".into(),
            ..TurnContext::default()
        });
        context.manage_automatic();
        let (live, mut ws, frames) = connect_with(Some(context.clone())).await;
        *frames.lock().unwrap() = Arc::new(VideoFrame {
            seq: 42,
            time: Instant::now(),
            preview: RgbaImage::from_pixel(960, 540, Rgba([45, 66, 10, 255])),
        });
        emit(&mut ws, json!({"type":"session.updated"})).await;
        let overview = receive(&mut ws).await;
        assert_eq!(overview["item"]["content"][1]["detail"], "low");
        assert_eq!(
            image::load_from_memory(&image_bytes(&overview))
                .unwrap()
                .width(),
            768
        );
        live.ask("读一下任务列表".into()).unwrap();
        let full = receive(&mut ws).await;
        assert_eq!(full["item"]["content"][1]["detail"], "high");
        assert_eq!(
            image::load_from_memory(&image_bytes(&full))
                .unwrap()
                .width(),
            960
        );
        let delete = receive(&mut ws).await;
        assert_eq!(delete["type"], "conversation.item.delete");
        assert_eq!(delete["item_id"], overview["item"]["id"]);
        assert_ne!(delete["item_id"], full["item"]["id"]);
        let request = receive(&mut ws).await;
        let input = request["response"]["input"].as_array().unwrap();
        assert_eq!(input.len(), 2);
        assert_eq!(input[0]["id"], full["item"]["id"]);
        assert_eq!(request["response"]["max_output_tokens"], 512);
        assert_eq!(context.automatic_requests(), 0);
    })
    .await
    .expect("question failed to refresh the overview");
}

#[tokio::test]
async fn dialogue_pauses_new_frames_until_delivered_then_normal_questions_continue() {
    timeout(Duration::from_secs(10), async {
        let normal = TurnContext {
            model: "demo".into(),
            ..TurnContext::default()
        };
        let context = SharedContext::new(normal.clone());
        context.manage_automatic();
        let (live, mut ws, frames) = connect_with(Some(context.clone())).await;
        emit(&mut ws, json!({"type":"session.updated"})).await;
        image_bytes(&receive(&mut ws).await);
        for (id, question, answer) in [
            ("prior", "之前的游戏问题", "之前的游戏回答"),
            ("event", "【溪灯事件】地图变化", "旧画面解说"),
        ] {
            live.ask(question.into()).unwrap();
            let request = receive(&mut ws).await;
            begin(&mut ws, &request, id, "").await;
            complete(&mut ws, id, answer).await;
            expect_text(&live, true, answer).await;
        }
        let dialogue = Dialogue {
            ask: false,
            close: false,
        };
        let choice = Decision::default();
        context.replace(TurnContext {
            dialogue: Some(dialogue),
            decision: Some(choice.clone()),
            memory: json!({"对话":{"自主":true,"主题":"旋律","轮次":3}}).to_string(),
            observed: json!({"marker":"不相关的画面识别"}),
            voice: true,
            ..normal.clone()
        });
        live.ask("这段低音挺好听的".into()).unwrap();
        let request = private_request(&mut ws).await;
        let response = &request["response"];
        assert_eq!(response["conversation"], "none");
        assert_eq!(response["max_output_tokens"], dialogue.max_tokens());
        assert_eq!(response["input"].as_array().unwrap().len(), 1);
        assert_eq!(response["input"][0]["content"][0]["type"], "input_text");
        assert!(response.to_string().contains("这段低音挺好听的"));
        assert!(response.to_string().contains("旋律"));
        for marker in [
            "item_reference",
            "input_image",
            "旧画面解说",
            "之前的游戏",
            "不相关的画面识别",
            "上次解说",
            "上一轮玩家问答",
        ] {
            assert!(!response.to_string().contains(marker));
        }
        begin(&mut ws, &request, "chat", "[").await;
        emit(&mut ws, json!({"type":"response.output_text.delta","response_id":"chat","delta":"+深"})).await;
        sleep(Duration::from_millis(75)).await;
        while let Some(event) = live.poll() {
            assert!(matches!(event, Event::Ready | Event::Uploaded(_)), "{event:?}");
        }
        emit(&mut ws, json!({"type":"response.output_text.delta","response_id":"chat","delta":"]低音让节奏更稳。你平时听"})).await;
        expect_text(&live, false, "低音让节奏更稳。").await;
        assert!(choice.get().is_none());
        *frames.lock().unwrap() = frame(2, [0, 255, 0, 255]);
        assert!(timeout(Duration::from_millis(1200), ws.next()).await.is_err(), "private reply sent a new frame");
        complete(&mut ws, "chat", "[+深]低音让节奏更稳。你平时听什么？").await;
        expect_text(&live, true, "低音让节奏更稳。").await;
        let choice = choice.get().unwrap();
        assert_eq!(choice.action, Action::Deepen);
        assert_eq!(choice.interest, Interest::High);

        // An event cannot inherit the text-only marker or its private context.
        *frames.lock().unwrap() = frame(3, [0, 255, 0, 255]);
        live.ask("【溪灯事件】现在升级了".into()).unwrap();
        let event = visual_request(&mut ws).await;
        assert_eq!(event["response"]["max_output_tokens"], 512);
        assert_eq!(event["response"]["input"][0]["type"], "item_reference");
        assert!(event.to_string().contains("之前的游戏回答"));
        for marker in ["旋律", "低音", "节奏更稳"] {
            assert!(!event.to_string().contains(marker));
        }
        begin(&mut ws, &event, "event2", "").await;
        complete(&mut ws, "event2", "恭喜升级。").await;
        expect_text(&live, true, "恭喜升级。").await;

        let cancelled = Decision::default();
        context.replace(TurnContext {
            decision: Some(cancelled.clone()),
            ..context.snapshot()
        });
        live.ask("刚才那段再说说".into()).unwrap();
        let chat = private_request(&mut ws).await;
        begin(&mut ws, &chat, "interrupted", "[-").await;
        context.replace(normal);
        *frames.lock().unwrap() = frame(4, [0, 0, 255, 255]);
        live.ask("看看我的任务".into()).unwrap();
        assert_eq!(receive(&mut ws).await["type"], "response.cancel");
        complete(&mut ws, "interrupted", "[-静]").await;
        let question = visual_request(&mut ws).await;
        assert_eq!(question["response"]["input"][0]["type"], "item_reference");
        assert!(!question.to_string().contains("私人话题"));
        begin(&mut ws, &question, "last", "现在").await;
        expect_text(&live, false, "现在").await;
        complete(&mut ws, "last", "现在看任务。你呢？").await;
        expect_text(&live, true, "现在看任务。你呢？").await;
        assert!(cancelled.get().is_none());
        assert_eq!(context.automatic_requests(), 0);
    })
    .await
    .expect("text chat blocked frames or interruptions");
}

#[tokio::test]
async fn streamed_silence_completes_the_question_without_caption_or_visual_history() {
    timeout(Duration::from_secs(8), async {
        let decision = Decision::default();
        let normal = TurnContext {
            model: "demo".into(),
            ..TurnContext::default()
        };
        let context = SharedContext::new(TurnContext {
            dialogue: Some(Dialogue {
                ask: true,
                close: false,
            }),
            decision: Some(decision.clone()),
            memory: json!({"对话":{"自主":true,"主题":"音乐","轮次":2}}).to_string(),
            ..normal.clone()
        });
        context.manage_automatic();
        let (live, mut ws, _) = connect_with(Some(context.clone())).await;
        emit(&mut ws, json!({"type":"session.updated"})).await;
        image_bytes(&receive(&mut ws).await);
        let spoken = frame(99, [255, 255, 0, 255]);
        let sample = VoiceSample::new(spoken.clone(), spoken.time, || true).unwrap();
        live.ask_with_sample("音乐先不聊了".into(), Some(sample))
            .unwrap();
        let request = private_request(&mut ws).await;
        assert!(!request.to_string().contains("item_reference"));
        begin(&mut ws, &request, "silent", "[-").await;
        emit(
            &mut ws,
            json!({"type":"response.output_text.delta","response_id":"silent","delta":"静]"}),
        )
        .await;
        // Gateways may send only deltas and a final status without output.
        emit(
            &mut ws,
            json!({"type":"response.done","response":{"id":"silent","status":"completed"}}),
        )
        .await;
        expect_text(&live, true, "").await;
        let choice = decision.get().unwrap();
        assert_eq!(choice.action, Action::Quiet);
        assert_eq!(choice.interest, Interest::Low);

        context.replace(normal);
        live.ask("这里有什么？".into()).unwrap();
        let next = visual_request(&mut ws).await;
        assert_eq!(next["response"]["input"][0]["type"], "item_reference");
        assert!(!next.to_string().contains("音乐先不聊了"));
        assert!(!next.to_string().contains("[-静]"));
        begin(&mut ws, &next, "after", "").await;
        complete(&mut ws, "after", "有一座桥。").await;
        expect_text(&live, true, "有一座桥。").await;
    })
    .await
    .expect("silence did not complete the dialogue");
}

#[tokio::test]
async fn managed_updates_keep_streaming_and_revoke_only_unsolicited_inference() {
    timeout(Duration::from_secs(10), async {
        let context = SharedContext::new(TurnContext {
            model: "demo".into(),
            ..TurnContext::default()
        });
        context.manage_automatic();
        let (live, mut ws, frames) = connect_with(Some(context.clone())).await;
        emit(&mut ws, json!({"type":"session.updated"})).await;
        image_bytes(&receive(&mut ws).await);
        *frames.lock().unwrap() = frame(2, [0, 255, 0, 255]);
        image_bytes(&receive(&mut ws).await);
        assert_eq!(context.automatic_requests(), 0);
        context.set_automatic(true);
        let request = receive(&mut ws).await;
        begin(&mut ws, &request, "automatic", "已撤销的自动解说").await;
        assert_eq!(context.automatic_requests(), 1);
        context.set_automatic(false);
        let cancel = receive(&mut ws).await;
        assert_eq!(
            cancel,
            json!({"type":"response.cancel","response_id":"automatic"})
        );
        complete(&mut ws, "automatic", "已撤销的自动解说").await;
        *frames.lock().unwrap() = frame(3, [0, 0, 255, 255]);
        image_bytes(&receive(&mut ws).await);
        assert_eq!(
            receive(&mut ws).await,
            json!({"type":"conversation.item.delete","item_id":"view_1"})
        );
        while let Some(event) = live.poll() {
            assert!(
                matches!(event, Event::Ready | Event::Uploaded(_)),
                "{event:?}"
            );
        }
        for (id, question) in [("q", "我现在在哪？"), ("event", "【溪灯事件】换地图")]
        {
            live.ask(question.into()).unwrap();
            let request = receive(&mut ws).await;
            assert!(!request.to_string().contains("已撤销的自动解说"));
            begin(&mut ws, &request, id, "回答").await;
            if id == "q" {
                expect_text(&live, false, "回答").await;
            }
            complete(&mut ws, id, "当前回答").await;
            expect_text(&live, true, "当前回答").await;
        }
        assert_eq!(context.automatic_requests(), 1);
    })
    .await
    .expect("a paused automatic turn must not block frames or questions");
}

#[tokio::test]
async fn deferred_scene_refreshes_before_reenabled_automatic_turn_and_is_charged_once() {
    timeout(Duration::from_secs(12), async {
        let context = SharedContext::new(TurnContext {
            model: "demo".into(),
            ..TurnContext::default()
        });
        context.manage_automatic();
        let (live, mut ws, frames) = connect_with(Some(context.clone())).await;
        emit(&mut ws, json!({"type":"session.updated"})).await;
        image_bytes(&receive(&mut ws).await);
        *frames.lock().unwrap() = frame(2, [0, 255, 0, 255]);
        image_bytes(&receive(&mut ws).await);
        *frames.lock().unwrap() = frame(3, [0, 0, 255, 255]);
        assert!(
            timeout(Duration::from_millis(1350), receive(&mut ws))
                .await
                .is_err()
        );
        assert_eq!(context.automatic_requests(), 0);
        context.set_automatic(true);
        let latest = receive(&mut ws).await;
        *frames.lock().unwrap() = frame(3, [0, 0, 255, 255]);
        let image = image::load_from_memory(&image_bytes(&latest))
            .unwrap()
            .to_rgb8();
        assert!(image.get_pixel(0, 0)[2] > 245);
        assert_eq!(receive(&mut ws).await["type"], "conversation.item.delete");
        let request = receive(&mut ws).await;
        assert_eq!(request["response"]["input"][1]["id"], latest["item"]["id"]);
        assert_eq!(context.automatic_requests(), 1);
        begin(&mut ws, &request, "auto", "").await;
        complete(&mut ws, "auto", "略").await;
        loop {
            match live.poll() {
                Some(Event::Quiet) => break,
                Some(Event::Ready | Event::Uploaded(_)) => {}
                None => sleep(Duration::from_millis(5)).await,
                other => panic!("unexpected reply {other:?}"),
            }
        }
        live.ask("现在几级？".into()).unwrap();
        let current = receive(&mut ws).await;
        let input = current["response"]["input"].as_array().unwrap();
        assert_eq!(input.len(), 2);
        assert_eq!(input[0]["id"], latest["item"]["id"]);
        assert_eq!(context.automatic_requests(), 1);
    })
    .await
    .expect("managed resumption used a stale frame or stalled");
}

#[tokio::test]
async fn live_agent_respects_interruptions_and_keeps_events_out_of_player_history() {
    timeout(Duration::from_secs(12), async {
        let context = SharedContext::new(TurnContext {
            model: "demo".into(),
            memory: "只想钓鱼".into(),
            observed: json!({"目标":"任务甲"}),
            ..TurnContext::default()
        });
        let (live, mut ws, frames) = connect_with(Some(context.clone())).await;
        emit(&mut ws, json!({"type":"session.updated"})).await;
        image_bytes(&receive(&mut ws).await);
        let request = receive(&mut ws).await;
        let prompt = request["response"]["input"][1]["content"][0]["text"]
            .as_str()
            .unwrap();
        assert!(prompt.contains("只想钓鱼") && prompt.contains("任务甲"));
        assert!(request["response"].get("tools").is_none());
        let instructions = request["response"]["instructions"].as_str().unwrap();
        assert!(instructions.contains("只答玩家所问"));
        assert!(!instructions.contains("魔兽世界"));
        assert!(!instructions.contains("第二行以"));
        begin(&mut ws, &request, "automatic", "旧解说").await;

        // The bridge is still waiting for its model result. Both directions
        // of the socket must keep working, including frame uploads.
        *frames.lock().unwrap() = frame(2, [0, 255, 0, 255]);
        image_bytes(&receive(&mut ws).await);
        while let Some(event) = live.poll() {
            assert!(
                matches!(event, Event::Ready | Event::Uploaded(_)),
                "{event:?}"
            );
        }
        context.replace(TurnContext {
            model: "demo".into(),
            memory: "新计划是采矿".into(),
            ..TurnContext::default()
        });
        live.ask("还记得计划吗？".into()).unwrap();
        assert_eq!(receive(&mut ws).await["type"], "response.cancel");
        complete(&mut ws, "automatic", "旧解说").await;
        let question = receive(&mut ws).await;
        assert!(question.to_string().contains("新计划是采矿"));
        assert!(!question.to_string().contains("任务甲"));
        begin(&mut ws, &question, "q", "记得").await;
        expect_text(&live, false, "记得").await;
        complete(&mut ws, "q", "记得，你想采矿。").await;
        expect_text(&live, true, "记得，你想采矿。").await;

        *frames.lock().unwrap() = frame(2, [0, 255, 0, 255]);
        live.ask("【溪灯事件】升到27级".into()).unwrap();
        let moment = receive(&mut ws).await;
        begin(&mut ws, &moment, "event", "升").await;
        complete(&mut ws, "event", "升级啦！").await;
        expect_text(&live, true, "升级啦！").await;
        live.ask("我刚才问了什么？".into()).unwrap();
        let next = receive(&mut ws).await;
        let prompt: Value = serde_json::from_str(
            next["response"]["input"][2]["content"][0]["text"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(prompt["上一轮玩家问答（上下文）"][0], "还记得计划吗？");
        assert_eq!(prompt["上次解说（仅用于去重）"], "升级啦！");
        begin(&mut ws, &next, "last", "略").await;
        complete(&mut ws, "last", "略").await;
    })
    .await
    .expect("Pi blocked the realtime connection");
}

#[tokio::test]
async fn rejected_session_never_uploads_a_frame_or_displays_the_server_payload() {
    timeout(Duration::from_secs(5), async {
        let (live, mut ws, _) = connect().await;
        emit(
            &mut ws,
            json!({"type":"error","error":{
                "type":"invalid_request_error","code":"invalid_value","message":"private-payload"
            }}),
        )
        .await;
        loop {
            match live.poll() {
                Some(Event::Failed(error)) => {
                    assert!(!error.contains("private-payload"));
                    break;
                }
                Some(Event::Ready) => panic!("session was rejected"),
                _ => sleep(Duration::from_millis(10)).await,
            }
        }
        drop(live);
        while let Some(Ok(message)) = ws.next().await {
            assert!(!message.is_text() && !message.is_binary());
        }
    })
    .await
    .expect("rejected session did not shut down");
}

async fn expect_text(live: &Live, final_text: bool, expected: &str) {
    let received = loop {
        match live.poll() {
            Some(Event::Failed(error)) => panic!("{error}"),
            Some(Event::Partial(text)) => break (false, text),
            Some(Event::Final(text)) => break (true, text),
            Some(_) => continue,
            None => sleep(Duration::from_millis(10)).await,
        }
    };
    assert_eq!(received, (final_text, expected.to_owned()));
}

#[tokio::test]
async fn disconnect_stops_frame_delivery_even_mid_response() {
    timeout(Duration::from_secs(5), async {
        let (live, mut ws, frames, _) = start().await;
        drop(live);
        *frames.lock().unwrap() = frame(2, [0, 0, 255, 255]);
        while let Some(Ok(message)) = ws.next().await {
            assert!(!message.is_text() && !message.is_binary());
        }
    })
    .await
    .expect("connection still open after stopping");
}

#[tokio::test]
async fn uploads_a_new_frame_while_the_first_answer_is_streaming() {
    timeout(Duration::from_secs(8), async {
        let (live, mut ws, frames, first) = start().await;
        // The second frame only exists after the client has rendered a partial reply.
        *frames.lock().unwrap() = frame(2, [0, 255, 0, 255]);
        assert_ne!(image_bytes(&receive(&mut ws).await), first);
        complete(&mut ws, "r1", "目标变了。先核对任务。").await;
        expect_text(&live, true, "目标变了。先核对任务。").await;
    })
    .await
    .expect("frame upload waited for the answer to finish");
}

#[tokio::test]
async fn a_question_interrupts_commentary_and_discards_its_late_completion() {
    timeout(Duration::from_secs(8), async {
        let (live, mut ws, _, _) = start().await;
        let question = "先做哪个任务？";
        live.ask(question.into()).unwrap();
        let mut sent_question = false;
        let mut cancelled = false;
        let request = loop {
            let event = receive(&mut ws).await;
            sent_question |= event.to_string().contains(question);
            if event["type"] == "response.cancel" {
                cancelled = true;
                // Simulate a completion already in flight when cancellation was requested.
                complete(&mut ws, "r1", "目标已经过期。").await;
            }
            if event["type"] == "response.create" {
                break event;
            }
        };
        assert!(cancelled && sent_question);
        begin(&mut ws, &request, "r2", "先核对").await;
        expect_text(&live, false, "先核对").await;
        complete(&mut ws, "r2", "先核对任务追踪。").await;
        expect_text(&live, true, "先核对任务追踪。").await;
    })
    .await
    .expect("new question did not supersede the old response");
}
