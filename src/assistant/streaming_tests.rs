use super::*;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::mpsc,
    time::timeout,
};

async fn request(socket: &mut BufReader<TcpStream>, expected_key: Option<&str>) -> Value {
    let mut auth = None;
    let mut length = 0;
    loop {
        let mut line = String::new();
        assert!(socket.read_line(&mut line).await.unwrap() > 0);
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            match name.to_ascii_lowercase().as_str() {
                "authorization" => auth = Some(value.trim().to_owned()),
                "content-length" => length = value.trim().parse().unwrap(),
                _ => {}
            }
        }
    }
    assert_eq!(auth, expected_key.map(|key| format!("Bearer {key}")));
    let mut bytes = vec![0; length];
    socket.read_exact(&mut bytes).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn headers_and_first_character_precede_completion_and_auth_is_per_request() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/v1/responses", listener.local_addr().unwrap());
    let (tx, mut rx) = mpsc::unbounded_channel();
    let client = tokio::task::spawn_blocking(move || {
        let mut settings = Settings {
            endpoint,
            model: "demo".into(),
            key: "first-test-key".into(),
        };
        let mut report = |event| {
            tx.send(event).unwrap();
            Ok(())
        };
        let answer =
            ask_streaming(&settings, "哪个角色", None, &[], &[], false, &mut report).unwrap();
        assert_eq!(answer, "你好！");
        settings.key.clear();
        let history = [Turn {
            question: "previous-question".into(),
            answer: "previous-answer".into(),
        }];
        let recognition = Recognition {
            revision: "private-local-evidence".into(),
            matches: Vec::new(),
        };
        let answer = ask_focused_streaming(
            &settings,
            "我几级",
            Some(&recognition),
            &history,
            &[&[1], &[2]],
            false,
            &mut report,
        )
        .unwrap();
        assert_eq!(answer, "完整 JSON");
    });
    let server = async {
        assert_eq!(rx.recv().await, Some(QuestionEvent::Ready));
        let mut socket = BufReader::new(listener.accept().await.unwrap().0);
        let first = request(&mut socket, Some("first-test-key")).await;
        assert_eq!(first["stream"], true);
        assert_eq!(first["instructions"], SYSTEM);
        assert!(!first.to_string().contains("first-test-key"));
        let start = concat!(
            "data: {\"type\":\"response.reasoning_text.delta\",\"delta\":\"private\"}\n\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"你\"}\n\n"
        );
        let end = concat!(
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"\"}\n\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"好\"}\n\n",
            "data: {\"type\":\"response.output_text.done\",\"text\":\"你好\"}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"output_text\":\"你好！\"}}\n\n"
        );
        let headers = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n",
            start.len() + end.len()
        );
        socket
            .get_mut()
            .write_all(headers.as_bytes())
            .await
            .unwrap();
        assert_eq!(rx.recv().await, Some(QuestionEvent::Headers));
        socket.get_mut().write_all(start.as_bytes()).await.unwrap();
        // Do not deliver the rest of the body until the first character is visible.
        assert_eq!(rx.recv().await, Some(QuestionEvent::Partial("你".into())));
        socket.get_mut().write_all(end.as_bytes()).await.unwrap();
        assert_eq!(rx.recv().await, Some(QuestionEvent::Partial("你好".into())));
        // Same TCP socket, no authorization header inherited from the last turn.
        assert_eq!(rx.recv().await, Some(QuestionEvent::Ready));
        let second = request(&mut socket, None).await;
        assert_eq!(second["instructions"], focus::INSTRUCTIONS);
        assert_eq!(second["input"].as_array().unwrap().len(), 1);
        let parts = &second["input"][0]["content"];
        assert_eq!(
            parts[0]["text"],
            format!("{}\n玩家问题：我几级", focus::ATTACHMENT)
        );
        assert_eq!(parts[1]["image_url"], "data:image/jpeg;base64,AQ==");
        assert_eq!(parts[2]["image_url"], "data:image/jpeg;base64,Ag==");
        for omitted in ["first-test-key", "previous-", "private-local-evidence"] {
            assert!(!second.to_string().contains(omitted));
        }
        let answer = "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{\"output_text\":\"完整 JSON\"}";
        socket.get_mut().write_all(answer.as_bytes()).await.unwrap();
        socket.get_mut().shutdown().await.unwrap();
        assert_eq!(rx.recv().await, Some(QuestionEvent::Headers));
        assert_eq!(rx.recv().await, None);
    };
    timeout(Duration::from_secs(5), server).await.unwrap();
    client.await.unwrap();
}

#[test]
fn preview_is_bounded_and_never_commits_an_interrupted_answer() {
    let delta = json!({"type":"response.output_text.delta", "delta":"界".repeat(1550)});
    let data =
        format!("data: {delta}\n\ndata: {delta}\n\ndata: {{\"type\":\"response.failed\"}}\n\n");
    let mut events = Vec::new();
    let error = read_stream(
        data.as_bytes(),
        true,
        false,
        &mut Delivery::Question(&mut |event| {
            events.push(event);
            Ok(())
        }),
    )
    .unwrap_err();
    assert_eq!(events, [QuestionEvent::Partial("界".repeat(1500))]);
    assert!(!error.is::<retry::Transient>());
    assert!(!error.to_string().contains('界'));
}

#[test]
fn callback_cancellation_stops_the_stream_and_chat_json_has_no_previews() {
    let stream = concat!(
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"你好\"}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"output_text\":\"已完成\"}}\n\n"
    );
    let error = read_stream(
        stream.as_bytes(),
        true,
        false,
        &mut Delivery::Question(&mut |_| bail!("已取消")),
    )
    .unwrap_err();
    assert_eq!(error.to_string(), "已取消");
    let answer = read_stream(
        br#"{"choices":[{"message":{"content":"ok"}}]}"#.as_slice(),
        false,
        false,
        &mut Delivery::Question(&mut |_| panic!("unexpected partial")),
    )
    .unwrap();
    assert_eq!(answer, "ok");
}
