use azeroth_companion::{
    assistant::Settings,
    pi::{SharedContext, TurnContext},
    realtime::{Event, Live, Provider, VideoFrame, probe_frames_with_provider},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::{SinkExt, StreamExt};
use image::{ImageFormat, Rgba, RgbaImage};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    net::{TcpListener, TcpStream},
    time::{sleep, timeout},
};
use tokio_tungstenite::{
    WebSocketStream, accept_hdr_async,
    tungstenite::{
        Message,
        handshake::server::{Request, Response},
    },
};

type Socket = WebSocketStream<TcpStream>;
const MODEL: &str = "qwen3.8-omni-flash-realtime";
const PROVIDER: Provider = Provider::BailianPayAsYouGo;

async fn gateway() -> (TcpListener, Settings) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let settings = Settings {
        endpoint: format!("ws://{}/api-ws/v1/realtime", listener.local_addr().unwrap()),
        model: MODEL.into(),
        key: "mock".into(),
    };
    (listener, settings)
}

async fn emit(ws: &mut Socket, event: Value) {
    ws.send(Message::text(event.to_string())).await.unwrap();
}

async fn receive(ws: &mut Socket) -> Value {
    loop {
        let message = ws.next().await.unwrap().unwrap();
        if !message.is_ping() && !message.is_pong() {
            return serde_json::from_str(message.to_text().unwrap()).unwrap();
        }
    }
}

#[expect(
    clippy::result_large_err,
    reason = "tungstenite fixes the handshake callback's HTTP error type"
)]
async fn handshake(listener: TcpListener) -> Socket {
    let (tcp, _) = listener.accept().await.unwrap();
    let mut ws = accept_hdr_async(tcp, |request: &Request, response: Response| {
        assert_eq!(request.uri().path(), "/api-ws/v1/realtime");
        assert_eq!(request.uri().query().unwrap(), format!("model={MODEL}"));
        assert_eq!(request.headers()["authorization"], "Bearer mock");
        Ok(response)
    })
    .await
    .unwrap();
    emit(&mut ws, json!({"type":"session.created"})).await;
    let update = receive(&mut ws).await;
    assert_eq!(update["type"], "session.update");
    let session = &update["session"];
    assert_eq!(session.get("turn_detection"), Some(&Value::Null));
    assert_eq!(session["modalities"], json!(["text"]));
    emit(&mut ws, json!({"type":"session.updated","session":session})).await;
    ws
}

async fn read_frame(ws: &mut Socket) -> Vec<u8> {
    let audio = receive(ws).await;
    assert_eq!(audio["type"], "input_audio_buffer.append");
    let pcm = STANDARD.decode(audio["audio"].as_str().unwrap()).unwrap();
    assert_eq!(pcm.len(), 16_000 * 2);
    assert!(pcm.iter().all(|&byte| byte == 0));
    let image = receive(ws).await;
    assert_eq!(image["type"], "input_image_buffer.append");
    let encoded = image["image"].as_str().unwrap();
    assert!(encoded.len() <= 256 * 1024);
    let jpeg = STANDARD.decode(encoded).unwrap();
    image::load_from_memory_with_format(&jpeg, ImageFormat::Jpeg).unwrap();
    jpeg
}

async fn acknowledge_commit(ws: &mut Socket) -> String {
    assert_eq!(receive(ws).await["type"], "input_audio_buffer.commit");
    // A delayed acknowledgement must not start inference prematurely.
    assert!(
        timeout(Duration::from_millis(100), receive(ws))
            .await
            .is_err()
    );
    emit(
        ws,
        json!({"type":"input_audio_buffer.committed","item_id":"turn1"}),
    )
    .await;
    let request = receive(ws).await;
    assert_eq!(request["type"], "response.create");
    assert_eq!(request["response"]["modalities"], json!(["text"]));
    request["response"]["instructions"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn manual_mode_streams_while_paused_then_dispatches_one_pi_turn() {
    timeout(Duration::from_secs(12), async {
        let (listener, settings) = gateway().await;
        let shared = SharedContext::new(TurnContext {
            model: MODEL.into(),
            observed: json!({"任务":"核对湖边的旗帜"}),
            ..TurnContext::default()
        });
        shared.manage_automatic();
        shared.set_automatic(false);
        let changed = Arc::new(AtomicBool::new(false));
        let second = changed.clone();
        let sequence = AtomicU64::new(1);
        let source = move || {
            let red = if second.load(Ordering::Relaxed) { 0 } else { 255 };
            Some(Arc::new(VideoFrame {
                time: Instant::now(),
                seq: sequence.fetch_add(1, Ordering::Relaxed),
                preview: RgbaImage::from_pixel(320, 180, Rgba([red, 0, 255 - red, 255])),
            }))
        };
        let live = Live::start_with_provider(PROVIDER, &settings, source, shared.clone()).unwrap();
        let mut ws = handshake(listener).await;
        let start = Instant::now();
        let first = read_frame(&mut ws).await;
        changed.store(true, Ordering::Relaxed);
        let second = read_frame(&mut ws).await;
        assert_ne!(first, second);
        assert!(start.elapsed() >= Duration::from_millis(700));
        assert!(timeout(Duration::from_millis(100), receive(&mut ws)).await.is_err());
        assert_eq!(shared.automatic_requests(), 0);

        shared.set_automatic(true);
        let instructions = acknowledge_commit(&mut ws).await;
        assert!(instructions.contains("核对湖边的旗帜"));
        let answer = "湖边出现了一面蓝旗。";
        for event in [
            json!({"type":"response.created","response":{"id":"r1","status":"in_progress"}}),
            json!({"type":"response.text.delta","response_id":"r1","delta":"湖边"}),
            json!({"type":"response.text.done","response_id":"r1","text":answer}),
            json!({"type":"response.done","response":{"id":"r1","status":"completed",
                "output":[{"type":"message","role":"assistant","content":[{"type":"text","text":answer}]}]}}),
        ] {
            emit(&mut ws, event).await;
        }
        loop {
            match live.poll() {
                Some(Event::Final(text)) => {
                    assert_eq!(text, answer);
                    break;
                }
                Some(Event::Failed(error)) => panic!("{error}"),
                Some(Event::Quiet) => panic!("automatic text was dropped"),
                Some(_) => continue,
                None => sleep(Duration::from_millis(10)).await,
            }
        }
        assert_eq!(shared.automatic_requests(), 1);
    })
    .await
    .expect("Bailian automatic turn did not complete");
}

#[tokio::test]
async fn probe_sends_two_synthetic_frames_and_redacts_rejections() {
    timeout(Duration::from_secs(8), async {
        let (listener, settings) = gateway().await;
        let client = tokio::task::spawn_blocking(move || {
            probe_frames_with_provider(PROVIDER, &settings)
        });
        let mut ws = handshake(listener).await;
        let first = read_frame(&mut ws).await;
        let second = read_frame(&mut ws).await;
        assert_ne!(first, second);
        let instructions = acknowledge_commit(&mut ws).await;
        assert!(!instructions.is_empty());
        emit(
            &mut ws,
            json!({"type":"error","error":{"code":"invalid_api_key","message":"private-payload Bearer mock"}}),
        )
        .await;
        let error = client.await.unwrap().unwrap_err();
        let diagnostic = format!("{error:#}");
        assert!(!diagnostic.contains("mock") && !diagnostic.contains("private-payload"));
    })
    .await
    .expect("Bailian image probe did not stop on a server error");
}
