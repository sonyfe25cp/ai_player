//! Exercise the selected live transport with synthetic frames only.
use super::*;
use crate::assistant::vision_probe::{
    PROMPT as COLORS, challenge, matches, rejects_images, unsupported,
};

const PROBE_TIMEOUT: Duration = Duration::from_secs(25);
type Challenge = (Vec<u8>, String);

fn challenges() -> Result<[Challenge; 2]> {
    let first = challenge()?;
    for _ in 0..4 {
        let second = challenge()?;
        if first.1 != second.1 {
            return Ok([first, second]);
        }
    }
    bail!("两张测试图重复，请重试")
}

/// Blocking entry point for a dedicated worker. Only synthetic JPEGs are sent.
pub fn probe_frames(settings: &Settings) -> Result<()> {
    probe_frames_with_provider(Provider::OpenAi, settings)
}

pub fn probe_frames_with_provider(provider: Provider, settings: &Settings) -> Result<()> {
    let request = provider.request(settings)?;
    let frames = challenges()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(async {
        timeout(PROBE_TIMEOUT, verify(provider, request, frames))
            .await
            .context("实时看图测试超时")?
    });
    // A cancelled DNS lookup must not hold up the worker on runtime teardown.
    runtime.shutdown_background();
    result
}

fn rejects_realtime(error: &Value) -> bool {
    if matches!(
        error["code"].as_str(),
        Some("realtime_not_supported" | "unsupported_realtime_model")
    ) {
        return true;
    }
    let Some(message) = error.as_str().or_else(|| error["message"].as_str()) else {
        return false;
    };
    let text = message.to_ascii_lowercase();
    [
        "does not support realtime",
        "is not a realtime model",
        "realtime is not supported",
        "不支持实时会话",
        "不支持 realtime",
    ]
    .iter()
    .any(|phrase| text.contains(phrase))
}

async fn verify(
    provider: Provider,
    request: Request<()>,
    [first, second]: [Challenge; 2],
) -> Result<()> {
    let mut socket = open_socket(request).await?;
    let expected = format!("{}{}", first.1, second.1);
    let mut frames = [first.0, second.0];
    let events = Events::default();
    let (tx, mut rx) = mpsc::channel(8);
    let mut session = Session::new(tx, &events);
    let instructions = format!(
        "你在做两帧图片识别测试。每张{COLORS}按图片顺序连续写出两组字母，合计十二个大写字母。只输出答案，缺图请回复 NONE。"
    );
    if provider.is_bailian() {
        session.omni = Some(bailian::Omni::new(provider, &instructions));
    } else {
        session.configure(&instructions)?;
    }
    loop {
        while let Ok(packet) = rx.try_recv() {
            let first_image = provider.is_bailian() && matches!(packet.frame, Some((1, _)));
            timeout(Duration::from_secs(3), socket.send(packet.message))
                .await
                .context("实时测试上行超时")?
                .map_err(|_| anyhow::anyhow!("实时测试写入失败"))?;
            if first_image {
                tokio::time::sleep(FRAME_PERIOD).await;
            }
        }
        let data: Value = match socket.next().await {
            Some(Ok(Message::Text(text))) => {
                serde_json::from_str(&text).context("实时模型返回了无效事件")?
            }
            Some(Ok(Message::Close(_))) | None => bail!("实时测试会话提前结束"),
            Some(Err(_)) => bail!("实时测试连接中断"),
            _ => continue,
        };
        let error = match data["type"].as_str() {
            Some("error") => Some(data.get("error").unwrap_or(&data)),
            Some("response.done") => data.pointer("/response/status_details/error"),
            _ => None,
        };
        if error.is_some_and(rejects_images) {
            return Err(unsupported());
        }
        if error.is_some_and(rejects_realtime) {
            return Err(unsupported().context("当前模型或接口不支持 Realtime 会话"));
        }
        session.receive(data)?;
        let event = events.queue.lock().unwrap().pop_front();
        match event {
            Some((_, Event::Ready, _)) => {
                for (i, jpeg) in frames.iter_mut().enumerate() {
                    session.upload(Encoded {
                        seq: i as u64 + 1,
                        time: Instant::now(),
                        jpeg: std::mem::take(jpeg),
                        detail: true,
                        scene: None,
                    })?;
                }
                session.directive.question =
                    Some("按先后顺序读出两张测试图，共十二个字母。".into());
                session.schedule()?;
            }
            Some((_, Event::Final(text), _)) if matches(&text, &expected) => {
                let _ = timeout(Duration::from_millis(250), socket.close(None)).await;
                return Ok(());
            }
            Some((_, Event::Quiet | Event::Final(_), _)) => {
                bail!("未按顺序读对两张测试图，无法确认实时看图能力")
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::vision_probe::{is_unsupported, read_challenge};
    use tokio::net::{TcpListener, TcpStream};
    use tokio_tungstenite::accept_async;

    async fn gateway() -> (TcpListener, Settings) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let settings = Settings {
            endpoint: format!("ws://{}/v1/realtime", listener.local_addr().unwrap()),
            model: "probe-test".into(),
            key: "dummy-key".into(),
        };
        (listener, settings)
    }

    async fn read(socket: &mut WebSocketStream<TcpStream>) -> Value {
        let message = socket.next().await.unwrap().unwrap();
        serde_json::from_str(message.to_text().unwrap()).unwrap()
    }

    async fn send(socket: &mut WebSocketStream<TcpStream>, value: Value) {
        socket.send(Message::text(value.to_string())).await.unwrap();
    }

    async fn round_trip(reverse: bool) -> Result<()> {
        let (listener, settings) = gateway().await;
        let client = tokio::task::spawn_blocking(move || probe_frames(&settings));
        let server = async {
            let mut ws = accept_async(listener.accept().await.unwrap().0)
                .await
                .unwrap();
            let setup = read(&mut ws).await;
            assert_eq!(setup["type"], "session.update");
            assert!(!setup.to_string().contains("魔兽世界"));
            send(&mut ws, json!({"type":"session.updated"})).await;
            let mut frames = Vec::new();
            for index in 1..=2 {
                let packet = read(&mut ws).await;
                assert_eq!(packet["type"], "conversation.item.create");
                assert_eq!(packet["item"]["id"], format!("view_{index}"));
                let content = &packet["item"]["content"];
                assert_eq!(content[1]["type"], "input_image");
                let data = content[1]["image_url"]
                    .as_str()
                    .unwrap()
                    .strip_prefix("data:image/jpeg;base64,")
                    .unwrap();
                frames.push(read_challenge(&STANDARD.decode(data).unwrap()));
            }
            assert_ne!(frames[0], frames[1]);
            let response = read(&mut ws).await;
            assert_eq!(response["type"], "response.create");
            let input = &response["response"]["input"];
            assert_eq!(input[0], json!({"type":"item_reference","id":"view_1"}));
            assert_eq!(input[1], json!({"type":"item_reference","id":"view_2"}));
            if reverse {
                frames.reverse();
            }
            let text = frames.join(" ");
            send(
                &mut ws,
                json!({"type":"response.created","response":{"id":"answer"}}),
            )
            .await;
            send(
                &mut ws,
                json!({"type":"response.output_text.delta","response_id":"answer","delta":text}),
            )
            .await;
            send(
                &mut ws,
                json!({"type":"response.done","response":{"id":"answer","status":"completed"}}),
            )
            .await;
        };
        let (result, ()) = timeout(Duration::from_secs(5), async {
            tokio::join!(client, server)
        })
        .await?;
        result?
    }

    #[tokio::test]
    async fn requires_both_realtime_image_items_in_order() {
        round_trip(false).await.unwrap();
        let wrong_order = round_trip(true).await.unwrap_err();
        assert!(!is_unsupported(&wrong_order));
        assert!(wrong_order.to_string().contains("未按顺序"));
    }

    #[tokio::test]
    async fn token_plan_probe_checks_order_and_never_sends_the_answer() {
        for reverse in [false, true] {
            let (listener, settings) = gateway().await;
            let client = tokio::task::spawn_blocking(move || {
                probe_frames_with_provider(Provider::BailianTokenPlan, &settings)
            });
            let server = async {
                let mut ws = accept_async(listener.accept().await.unwrap().0)
                    .await
                    .unwrap();
                send(&mut ws, json!({"type":"session.created"})).await;
                let setup = read(&mut ws).await;
                assert_eq!(setup["type"], "session.update");
                assert!(!setup.to_string().contains("溪灯"));
                send(
                    &mut ws,
                    json!({"type":"session.updated","session":setup["session"]}),
                )
                .await;
                let mut answers = vec![];
                for _ in 0..2 {
                    assert_eq!(read(&mut ws).await["type"], "input_audio_buffer.append");
                    let image = read(&mut ws).await;
                    let bytes = STANDARD.decode(image["image"].as_str().unwrap()).unwrap();
                    answers.push(read_challenge(&bytes));
                }
                assert_eq!(read(&mut ws).await["type"], "input_audio_buffer.commit");
                send(&mut ws, json!({"type":"input_audio_buffer.committed"})).await;
                let create = read(&mut ws).await;
                assert_eq!(create["type"], "response.create");
                assert!(!create.to_string().contains(&answers.join("")));
                if reverse {
                    answers.reverse();
                }
                send(
                    &mut ws,
                    json!({"type":"response.created","response":{"id":"test"}}),
                )
                .await;
                send(&mut ws, json!({"type":"response.text.done","response_id":"test","text":answers.join("")})).await;
                send(
                    &mut ws,
                    json!({"type":"response.done","response":{"id":"test","status":"completed"}}),
                )
                .await;
            };
            let (result, _) = timeout(Duration::from_secs(8), async {
                tokio::join!(client, server)
            })
            .await
            .unwrap();
            assert_eq!(result.unwrap().is_ok(), !reverse);
        }
    }

    #[tokio::test]
    async fn handshake_alone_does_not_confirm_support_or_expose_diagnostics() {
        for (message, unsupported) in [
            ("This model does not support image input", true),
            ("The model is not a Realtime model", true),
            ("You exceeded your current quota", false),
        ] {
            let (listener, settings) = gateway().await;
            let client = tokio::task::spawn_blocking(move || probe_frames(&settings));
            let mut ws = accept_async(listener.accept().await.unwrap().0)
                .await
                .unwrap();
            assert_eq!(read(&mut ws).await["type"], "session.update");
            send(&mut ws, json!({"type":"session.updated"})).await;
            for _ in 0..3 {
                read(&mut ws).await;
            }
            send(
                &mut ws,
                json!({"type":"error","error":{"message":format!("{message}: dummy-key")}}),
            )
            .await;
            let error = timeout(Duration::from_secs(5), client)
                .await
                .unwrap()
                .unwrap()
                .unwrap_err();
            assert_eq!(is_unsupported(&error), unsupported);
            assert!(!format!("{error:#}").contains("dummy-key"));
        }
    }

    #[tokio::test]
    async fn missing_realtime_route_is_distinct_from_auth_failure() {
        use axum::{Router, http::StatusCode};
        for (status, unsupported) in [
            (StatusCode::NOT_FOUND, true),
            (StatusCode::UNAUTHORIZED, false),
        ] {
            let (listener, settings) = gateway().await;
            let app = Router::new().fallback(move || async move { (status, "dummy-key") });
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let error = tokio::task::spawn_blocking(move || probe_frames(&settings))
                .await
                .unwrap()
                .unwrap_err();
            server.abort();
            assert_eq!(is_unsupported(&error), unsupported);
            assert!(!format!("{error:#}").contains("dummy-key"));
        }
    }
}
