use azeroth_companion::{
    assistant::Settings,
    realtime::{Event, Live, VideoFrame},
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
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let settings = Settings {
        endpoint: format!("ws://{}/v1/realtime", listener.local_addr().unwrap()),
        model: "demo".into(),
        key: "test".into(),
    };
    let frames = Arc::new(Mutex::new(frame(1, [255, 0, 0, 255])));
    let source = frames.clone();
    let live = Live::start(&settings, move || Some(source.lock().unwrap().clone())).unwrap();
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
