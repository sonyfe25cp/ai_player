//! One isolated, text-only Realtime session per background request.
//! No Live handle, capture source, previous response or tool channel is shared.
use super::*;
use crate::assistant::BackgroundTask;

const DEADLINE: Duration = crate::pi::REFLECTION_TIMEOUT;
const MAX_TEXT: usize = 16 * 1024;

fn active(cancel: &AtomicBool, start: Instant) -> Result<()> {
    ensure!(!cancel.load(Ordering::Acquire), "后台处理已取消");
    ensure!(start.elapsed() < DEADLINE, "后台处理超时");
    Ok(())
}

async fn cancelled(cancel: &AtomicBool) {
    while !cancel.load(Ordering::Acquire) {
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

pub fn reflect(
    settings: &Settings,
    payload: &str,
    cancel: &AtomicBool,
) -> Result<(String, Option<u64>)> {
    run(BackgroundTask::Reflect, settings, payload, cancel, None)
}

/// One optional conversational aside with no access to the live connection.
pub fn smalltalk(
    settings: &Settings,
    payload: &str,
    cancel: &AtomicBool,
) -> Result<(String, Option<u64>)> {
    smalltalk_in(settings, payload, cancel, None)
}

pub fn smalltalk_in(
    settings: &Settings,
    payload: &str,
    cancel: &AtomicBool,
    locale: Option<&str>,
) -> Result<(String, Option<u64>)> {
    run(BackgroundTask::Smalltalk, settings, payload, cancel, locale)
}

/// Cancel during DNS, the handshake, a slow write or an idle read without
/// waiting for a peer.
fn run(
    task: BackgroundTask,
    settings: &Settings,
    payload: &str,
    cancel: &AtomicBool,
    locale: Option<&str>,
) -> Result<(String, Option<u64>)> {
    let start = Instant::now();
    active(cancel, start)?;
    let request = request(settings)?;
    let (turn, policy) = task.begin(settings, payload, cancel, locale)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(async {
        let operation = async {
            active(cancel, start)?;
            let mut socket = tokio::select! {
                biased;
                _ = cancelled(cancel) => bail!("后台处理已取消"),
                opened = open_socket(request) => opened?,
            };
            let reply = tokio::select! {
                biased;
                _ = cancelled(cancel) => Err(anyhow::anyhow!("后台处理已取消")),
                result = exchange(task, &mut socket, &policy, payload, cancel, start) => result,
            };
            let _ = timeout(Duration::from_millis(100), socket.close(None)).await;
            reply
        };
        timeout(DEADLINE.saturating_sub(start.elapsed()), operation)
            .await
            .context("后台处理超时")?
    });
    runtime.shutdown_background();
    let (text, tokens) = result?;
    active(cancel, start)?;
    let text = turn
        .finish(&text)
        .map_err(|_| anyhow::anyhow!("Pi 后台处理未完成"))?;
    active(cancel, start)?;
    Ok((text, tokens))
}

async fn exchange(
    task: BackgroundTask,
    socket: &mut Socket,
    policy: &str,
    payload: &str,
    cancel: &AtomicBool,
    start: Instant,
) -> Result<(String, Option<u64>)> {
    let setup = json!({"type":"session.update","session":{
        "type":"realtime","instructions":policy,"output_modalities":["text"]
    }});
    active(cancel, start)?;
    socket
        .send(Message::text(setup.to_string()))
        .await
        .map_err(|_| anyhow::anyhow!("后台处理会话配置失败"))?;
    let mut sent = false;
    let mut id = None;
    let mut text = String::new();
    let mut bytes = 0;
    loop {
        let raw = match socket.next().await {
            Some(Ok(Message::Text(data))) => data,
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
            _ => bail!("后台处理连接中断或返回了非文本消息"),
        };
        active(cancel, start)?;
        bytes += raw.len();
        ensure!(bytes <= 256 * 1024, "后台处理回复过长");
        let data: Value =
            serde_json::from_str(&raw).map_err(|_| anyhow::anyhow!("后台处理事件格式错误"))?;
        let event = data["type"].as_str().context("后台处理事件缺少类型")?;
        let response = &data["response"];
        ensure!(
            data["error"].is_null() && response["error"].is_null(),
            "后台请求未完成"
        );
        if event.starts_with("response.") && !matches!(event, "response.created" | "response.done")
        {
            ensure!(
                id.is_some() && data["response_id"].as_str() == id.as_deref(),
                "后台处理响应编号不匹配"
            );
            ensure!(
                data.get("output_index").is_none_or(|index| index == 0)
                    && data.get("content_index").is_none_or(|index| index == 0),
                "后台处理只能返回一条文本"
            );
        }
        match event {
            "session.updated" if !sent => {
                let query = json!({"type":"response.create","response":{
                    "conversation":"none","output_modalities":["text"],"max_output_tokens":task.max_tokens(),
                    "input":[{"type":"message","role":"user","content":[{"type":"input_text","text":payload}]}]
                }});
                active(cancel, start)?;
                socket
                    .send(Message::text(query.to_string()))
                    .await
                    .map_err(|_| anyhow::anyhow!("后台请求发送失败"))?;
                sent = true;
            }
            "response.created" if sent && id.is_none() => {
                id = Some(
                    response["id"]
                        .as_str()
                        .filter(|s| !s.is_empty() && s.len() <= 256)
                        .context("后台处理响应编号无效")?
                        .to_owned(),
                );
            }
            "response.output_text.delta" => {
                text.push_str(data["delta"].as_str().context("后台处理文本片段无效")?);
                ensure!(text.len() <= MAX_TEXT, "后台处理输出过长");
            }
            "response.output_text.done" => {
                text = data["text"]
                    .as_str()
                    .filter(|s| s.len() <= MAX_TEXT)
                    .context("后台处理文本无效")?
                    .to_owned();
            }
            "response.output_item.added" | "response.output_item.done" => {
                ensure!(assistant_message(&data["item"]), "后台处理返回了非文本消息");
                if event == "response.output_item.done" {
                    ensure!(
                        data["item"].get("status").is_none_or(|s| s == "completed"),
                        "后台处理输出未完成"
                    );
                }
            }
            "response.content_part.added" | "response.content_part.done" => {
                ensure!(text_part(&data["part"]), "后台处理返回了非文本内容");
            }
            "response.done" => {
                ensure!(
                    id.is_some() && response["id"].as_str() == id.as_deref(),
                    "后台处理响应编号不匹配"
                );
                return completed(task, response, text);
            }
            "error" => bail!("实时服务拒绝后台请求"),
            other if other.starts_with("response.") => bail!("后台处理返回了不支持的响应事件"),
            _ => {}
        }
    }
}

fn text_part(part: &Value) -> bool {
    matches!(part["type"].as_str(), Some("text" | "output_text"))
}

fn assistant_message(item: &Value) -> bool {
    item["type"] == "message"
        && item["role"] == "assistant"
        && item
            .get("content")
            .is_none_or(|parts| parts.as_array().is_some_and(|a| a.iter().all(text_part)))
}

fn completed(
    task: BackgroundTask,
    response: &Value,
    streamed: String,
) -> Result<(String, Option<u64>)> {
    ensure!(
        response["status"] == "completed"
            && response["status_details"].is_null()
            && response["incomplete_details"].is_null(),
        "后台处理回复未完成"
    );
    // Prefer the final message. Some gateways only include the accumulated
    // deltas and omit output from response.done.
    let text = if let Some(output) = response.get("output") {
        let items = output
            .as_array()
            .filter(|items| items.len() == 1)
            .context("后台处理缺少唯一的文本结果")?;
        let item = &items[0];
        ensure!(
            assistant_message(item) && item.get("status").is_none_or(|s| s == "completed"),
            "后台处理输出无效"
        );
        let parts = item["content"]
            .as_array()
            .filter(|a| a.len() == 1)
            .context("后台处理文本内容无效")?;
        parts[0]["text"]
            .as_str()
            .context("后台处理未返回文本")?
            .to_owned()
    } else {
        streamed
    };
    ensure!(
        !text.trim().is_empty() && text.len() <= MAX_TEXT,
        "后台处理未返回有效文本"
    );
    Ok((text, task.usage(&response["usage"])?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use BackgroundTask::{Reflect, Smalltalk};
    use tokio::net::{TcpListener, TcpStream};
    use tokio_tungstenite::accept_async;

    const BATCH: &str = r#"{"turns":[{"id":1,"user":"去湖畔镇","assistant":"沿湖走。"},{"id":2,"user":"先继续逛逛","assistant":"好。"}],"known":[],"facts":[]}"#;
    const ANSWER: &str = r#"{"changes":[]}"#;
    const TOPIC: &str = r#"{"topic":"沿湖散步","reason":"想继续聊桥边的风景","scene":"赤脊山 · 23级","off_game":false,"tentative":true}"#;
    type Peer = WebSocketStream<TcpStream>;
    type Job = tokio::task::JoinHandle<Result<(String, Option<u64>)>>;

    async fn send(ws: &mut Peer, data: Value) {
        ws.send(Message::text(data.to_string())).await.unwrap();
    }

    async fn read(ws: &mut Peer) -> Value {
        let packet = timeout(Duration::from_secs(3), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        serde_json::from_str(packet.to_text().unwrap()).unwrap()
    }

    async fn start(task: BackgroundTask, cancel: Arc<AtomicBool>) -> (Peer, Job) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let settings = Settings {
            endpoint: format!("ws://{}/v1/realtime", listener.local_addr().unwrap()),
            model: "test-reflect".into(),
            key: "synthetic-private-key".into(),
        };
        let job = tokio::task::spawn_blocking(move || match task {
            Reflect => reflect(&settings, BATCH, &cancel),
            Smalltalk => smalltalk(&settings, TOPIC, &cancel),
        });
        let mut ws = timeout(Duration::from_secs(5), async {
            accept_async(listener.accept().await.unwrap().0)
                .await
                .unwrap()
        })
        .await
        .unwrap();
        let setup = read(&mut ws).await;
        assert_eq!(setup["type"], "session.update");
        let session = &setup["session"];
        assert_eq!(session["output_modalities"], json!(["text"]));
        let policy = session["instructions"].as_str().unwrap();
        match task {
            Reflect => assert!(policy.contains("changes")),
            Smalltalk => {
                assert!(policy.contains("只输出略") && !policy.contains("changes"));
                assert!(policy.len() + TOPIC.len() <= 2400);
            }
        }
        assert_eq!(session.as_object().unwrap().len(), 3);
        for private in [
            "synthetic-private-key",
            "湖畔镇",
            "赤脊山",
            "input_image",
            "read_ocr",
        ] {
            assert!(!setup.to_string().contains(private));
        }
        (ws, job)
    }

    async fn ready(ws: &mut Peer, task: BackgroundTask) {
        let (payload, limit) = match task {
            Reflect => (BATCH, 384),
            Smalltalk => (TOPIC, 96),
        };
        send(ws, json!({"type":"session.updated"})).await;
        assert_eq!(
            read(ws).await,
            json!({"type":"response.create","response":{
                "conversation":"none","output_modalities":["text"],"max_output_tokens":limit,
                "input":[{"type":"message","role":"user","content":[{"type":"input_text","text":payload}]}]
            }})
        );
        send(
            ws,
            json!({"type":"response.created","response":{"id":"only"}}),
        )
        .await;
    }

    #[tokio::test]
    async fn smalltalk_submits_only_one_topic_and_rejects_excessive_output() {
        for output_tokens in [96, 97] {
            let (mut ws, job) = start(Smalltalk, Arc::default()).await;
            ready(&mut ws, Smalltalk).await;
            send(&mut ws, json!({"type":"response.done","response":{
                "id":"only","status":"completed","usage":{"output_tokens":output_tokens,"total_tokens":305},
                "output":[{"type":"message","role":"assistant","status":"completed",
                    "content":[{"type":"output_text","text":"略"}]}]
            }})).await;
            let result = timeout(Duration::from_secs(3), job).await.unwrap().unwrap();
            if output_tokens == 96 {
                assert_eq!(result.unwrap(), ("略".to_owned(), Some(305)));
            } else {
                assert!(result.is_err());
            }
            assert!(matches!(ws.next().await, Some(Ok(Message::Close(_)))));
        }
    }

    #[tokio::test]
    async fn isolated_text_round_commits_only_on_completion_and_reports_usage() {
        let (mut ws, mut job) = start(Reflect, Arc::default()).await;
        ready(&mut ws, Reflect).await;
        send(
            &mut ws,
            json!({"type":"response.output_text.delta","response_id":"only","delta":ANSWER}),
        )
        .await;
        send(
            &mut ws,
            json!({"type":"response.output_text.done","response_id":"only","text":ANSWER}),
        )
        .await;
        assert!(timeout(Duration::from_millis(75), &mut job).await.is_err());
        send(
            &mut ws,
            json!({"type":"response.done","response":{
                "id":"only","status":"completed","usage":{"output_tokens":6,"total_tokens":92},
                "output":[{"type":"message","role":"assistant","status":"completed",
                    "content":[{"type":"text","text":ANSWER}]}]
            }}),
        )
        .await;
        let result = timeout(Duration::from_secs(3), job)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(result, (ANSWER.into(), Some(92)));
        assert!(matches!(ws.next().await, Some(Ok(Message::Close(_)))));
    }

    #[tokio::test]
    async fn cancellation_closes_the_socket_before_the_batch_or_while_waiting() {
        for (task, submitted) in [
            (Reflect, false),
            (Reflect, true),
            (Smalltalk, false),
            (Smalltalk, true),
        ] {
            let cancel = Arc::new(AtomicBool::new(false));
            let (mut ws, job) = start(task, cancel.clone()).await;
            if submitted {
                ready(&mut ws, task).await;
            }
            cancel.store(true, Ordering::Release);
            let next = timeout(Duration::from_secs(1), ws.next()).await.unwrap();
            assert!(matches!(next, Some(Ok(Message::Close(_)))));
            let error = timeout(Duration::from_secs(2), job)
                .await
                .unwrap()
                .unwrap()
                .unwrap_err();
            assert!(error.to_string().contains("取消"));
        }
    }

    #[tokio::test]
    async fn incomplete_wrong_turn_and_private_errors_are_never_committed() {
        for packet in [
            json!({"type":"response.done","response":{"id":"only","status":"incomplete"}}),
            json!({"type":"response.done","response":{"id":"other","status":"completed"}}),
            json!({"type":"response.output_item.added","response_id":"only","item":{"type":"function_call"}}),
            json!({"type":"response.output_item.done","response_id":"only",
                "item":{"type":"message","role":"assistant","status":"incomplete"}}),
            json!({"type":"response.output_text.delta","response_id":"only","output_index":1,"delta":"unrelated"}),
            json!({"type":"error","error":{"message":"synthetic-private-key 湖畔镇"}}),
        ] {
            let (mut ws, job) = start(Reflect, Arc::default()).await;
            ready(&mut ws, Reflect).await;
            send(
                &mut ws,
                json!({"type":"response.output_text.delta","response_id":"only","delta":ANSWER}),
            )
            .await;
            send(&mut ws, packet).await;
            let error = timeout(Duration::from_secs(2), job)
                .await
                .unwrap()
                .unwrap()
                .unwrap_err();
            let diagnostic = format!("{error:#}");
            assert!(
                !diagnostic.contains("synthetic-private-key") && !diagnostic.contains("湖畔镇")
            );
        }
    }

    #[test]
    fn deltas_require_a_clean_terminal_status_and_no_extra_outputs() {
        let completed = |response: &Value, text| completed(BackgroundTask::Reflect, response, text);
        let done = json!({"status":"completed"});
        assert_eq!(
            completed(&done, ANSWER.into()).unwrap(),
            (ANSWER.into(), None)
        );
        for invalid in [
            json!({"status":"failed"}),
            json!({"status":"completed","usage":{"output_tokens":385}}),
            json!({"status":"completed","output":[{"type":"function_call"}]}),
            json!({"status":"completed","output":[{"type":"message","role":"assistant",
                "content":[{"type":"audio","text":ANSWER}]}]}),
            json!({"status":"completed","output":[{"type":"message","role":"assistant",
                "status":"incomplete","content":[{"type":"text","text":ANSWER}]}]}),
        ] {
            assert!(completed(&invalid, ANSWER.into()).is_err());
        }
        assert!(completed(&done, " ".into()).is_err());
        assert!(completed(&done, "a".repeat(MAX_TEXT + 1)).is_err());
    }
}
