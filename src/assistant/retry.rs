//! Bounded retries for an identical, buffered request, before any answer text.
use super::{Delivery, QuestionEvent};
use anyhow::{Context, Result, anyhow};
use reqwest::{
    StatusCode,
    blocking::{Request, RequestBuilder, Response},
};
use std::{
    error::Error,
    fmt, io, thread,
    time::{Duration, Instant},
};

/// Never retain the original error, its debug representation or any HTTP
/// metadata. A reqwest error can contain the full URL or server-provided text.
#[derive(Debug)]
pub(super) struct Cause {
    label: &'static str,
    code: Option<i32>,
}

impl Cause {
    fn inspect(error: &(dyn Error + 'static), fallback: &'static str) -> Self {
        let mut current = Some(error);
        let mut label = fallback;
        let mut code = None;
        // reqwest's blocking response may wrap another reqwest error in an
        // io::Error. source() skips that wrapper, so inspect get_ref() first.
        for _ in 0..24 {
            let Some(err) = current else { break };
            if let Some(io) = err.downcast_ref::<io::Error>() {
                code = io.raw_os_error();
                label = match io.kind() {
                    io::ErrorKind::ConnectionReset => "连接被重置",
                    io::ErrorKind::ConnectionAborted => "连接被中止",
                    io::ErrorKind::ConnectionRefused => "连接被拒绝",
                    io::ErrorKind::BrokenPipe => "连接已断开",
                    io::ErrorKind::UnexpectedEof => "数据提前结束",
                    io::ErrorKind::TimedOut => "网络超时",
                    io::ErrorKind::NetworkUnreachable => "网络不可达",
                    io::ErrorKind::HostUnreachable => "主机不可达",
                    _ if code == Some(11001) => "域名解析失败",
                    _ => label,
                };
                if code.is_some() {
                    break;
                }
                if let Some(inner) = io.get_ref() {
                    current = Some(inner);
                    continue;
                }
            } else if err
                .downcast_ref::<reqwest::Error>()
                .is_some_and(|e| e.is_timeout())
            {
                label = "网络超时";
            }
            current = err.source();
        }
        Self { label, code }
    }
}

impl fmt::Display for Cause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label)?;
        if let Some(code) = self.code {
            write!(f, "（系统错误 {code}）")?;
        }
        Ok(())
    }
}

#[derive(Debug)]
pub(super) enum Transient {
    Connect(Cause),
    Timeout(Cause),
    Interrupted { started: bool, cause: Cause },
    Gateway(StatusCode),
}

impl Transient {
    fn diagnostic(&self, number: u8, elapsed: Duration, bytes: usize) -> String {
        let detail = match self {
            Self::Connect(cause) | Self::Timeout(cause) => format!("未收到 HTTP 响应头 · {cause}"),
            Self::Interrupted {
                started: false,
                cause,
            } => format!("已收响应头，未收到正文 · {cause}"),
            Self::Interrupted {
                started: true,
                cause,
            } => format!("首字前断流 · {cause}"),
            Self::Gateway(status) => format!("HTTP 网关 · {}", status.as_u16()),
        };
        format!(
            "第 {number} 次 · {} ms · {detail} · 请求体 {:.1} KB",
            elapsed.as_millis(),
            bytes as f64 / 1024.0
        )
    }
}

impl fmt::Display for Transient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connect(_) => f.write_str("无法连接模型服务，请检查网络或服务地址"),
            Self::Timeout(_) => f.write_str("模型响应超时"),
            Self::Interrupted { .. } => f.write_str("模型连接在返回答案前中断"),
            Self::Gateway(status) => write!(f, "模型网关暂时不可用（HTTP {}）", status.as_u16()),
        }
    }
}

impl std::error::Error for Transient {}

fn send_error(error: reqwest::Error) -> anyhow::Error {
    // A peer reset (WSAECONNRESET, 10054) can occur after the TCP handshake.
    // reqwest then reports a request failure, not a connect failure.
    if error.is_timeout() {
        Transient::Timeout(Cause::inspect(&error, "请求超时")).into()
    } else if error.is_connect() || error.is_request() || error.is_body() {
        let label = if error.is_connect() {
            "建连失败"
        } else if error.is_body() {
            "请求体传输失败"
        } else {
            "请求中断"
        };
        Transient::Connect(Cause::inspect(&error, label)).into()
    } else {
        anyhow!("无法发送模型请求，请检查服务地址或密钥格式")
    }
}

pub(super) fn read_error(error: io::Error, can_retry: bool, started: bool) -> anyhow::Error {
    if error.kind() == io::ErrorKind::InvalidData {
        anyhow!("模型回复不是有效的 UTF-8 文本")
    } else if can_retry {
        Transient::Interrupted {
            started,
            cause: Cause::inspect(&error, "读取连接中断"),
        }
        .into()
    } else {
        anyhow!("读取模型回复时连接中断，未重新发送")
    }
}

pub(super) fn early_eof(started: bool) -> anyhow::Error {
    Transient::Interrupted {
        started,
        cause: Cause {
            label: "服务端提前结束（EOF）",
            code: None,
        },
    }
    .into()
}

pub(super) fn send(
    request: RequestBuilder,
    mut delivery: Delivery<'_>,
    parse: impl Fn(Response, &mut Delivery<'_>) -> Result<String>,
) -> Result<String> {
    const ATTEMPT: Duration = Duration::from_secs(28);
    let (client, request) = request.build_split();
    let request = request.map_err(|_| anyhow!("无法构建模型请求，请检查服务地址或密钥格式"))?;
    let bytes = request
        .body()
        .and_then(|body| body.as_bytes())
        .map_or(0, <[u8]>::len);
    // Only replayable questions need a copy of the frozen request while the
    // server is generating. One-shot observations can release it after upload.
    let clone_request = |request: &Request| {
        request
            .try_clone()
            .context("无法构建模型请求，请检查服务地址或密钥格式")
    };
    let template = if !matches!(
        delivery,
        Delivery::Once | Delivery::Pilot | Delivery::Timed { .. }
    ) && delivery.dialogue().is_none()
    {
        Some(clone_request(&request)?)
    } else {
        None
    };
    let attempt =
        |mut outgoing: Request, number: u8, budget: Duration, delivery: &mut Delivery<'_>| {
            *outgoing.timeout_mut() = Some(budget.min(ATTEMPT));
            let started = Instant::now();
            let result = client
                .execute(outgoing)
                .map_err(send_error)
                .and_then(|response| parse(response, delivery));
            if let Err(error) = &result
                && let Some(failure) = error.downcast_ref::<Transient>()
            {
                delivery.emit(QuestionEvent::Failure(failure.diagnostic(
                    number,
                    started.elapsed(),
                    bytes,
                )))?;
            }
            result
        };
    delivery.emit(QuestionEvent::Ready)?;
    let deadline = Instant::now() + Duration::from_secs(40);
    let mut result = attempt(request, 1, ATTEMPT, &mut delivery);
    if let Some(template) = template {
        for (i, ms) in [250, 750].into_iter().enumerate() {
            let delay = Duration::from_millis(ms);
            if !result.as_ref().is_err_and(|e| e.is::<Transient>())
                || deadline.saturating_duration_since(Instant::now())
                    < delay + Duration::from_secs(1)
            {
                break;
            }
            thread::sleep(delay);
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining < Duration::from_secs(1) {
                break;
            }
            // The UI may have cancelled the request during backoff.
            delivery.emit(QuestionEvent::Retry(i as u8 + 1))?;
            // A bounded link check in the callback is part of the same deadline.
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining < Duration::from_secs(1) {
                break;
            }
            result = attempt(
                clone_request(&template)?,
                i as u8 + 2,
                remaining,
                &mut delivery,
            );
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::{
        Settings, ask_frames, ask_streaming, ask_with_images, pilot, read_answer, vision_probe,
    };
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
    };

    // Raw loopback HTTP lets us force a real reset and disconnect after headers.
    // A None reply sends RST (WSAECONNRESET on Windows).
    async fn run(
        replies: Vec<Option<&'static str>>,
        check: impl FnOnce(Settings) + Send + 'static,
    ) -> Vec<Vec<u8>> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let settings = Settings {
            endpoint: format!("http://{}/v1/responses", listener.local_addr().unwrap()),
            model: "demo".into(),
            key: "test-secret".into(),
        };
        let task = tokio::task::spawn_blocking(move || check(settings));
        let serve = async move {
            let mut requests = Vec::new();
            for reply in replies {
                let (socket, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(socket);
                let mut size = 0;
                loop {
                    let mut line = String::new();
                    assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(length) = line.to_ascii_lowercase().strip_prefix("content-length:")
                    {
                        size = length.trim().parse().unwrap();
                    }
                }
                assert!(size > 0);
                let mut body = vec![0; size];
                reader.read_exact(&mut body).await.unwrap();
                requests.push(body);
                let mut socket = reader.into_inner();
                if let Some(reply) = reply {
                    socket.write_all(reply.as_bytes()).await.unwrap();
                    socket.shutdown().await.unwrap();
                } else {
                    socket.set_zero_linger().unwrap();
                }
            }
            requests
        };
        let (result, requests) =
            tokio::time::timeout(Duration::from_secs(6), async { tokio::join!(task, serve) })
                .await
                .unwrap();
        result.unwrap();
        requests
    }

    const GATEWAY: &str = "HTTP/1.1 503 Unavailable\r\nConnection: close\r\n\r\nprivate";
    const STARTED: &str = "HTTP/1.1 200 OK\r\nContent-Length: 9999\r\n\r\ndata: {\"type\":\"response.created\",\"response\":{\"error\":null}}\n\n";
    const DONE: &str = "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\ndata: {\"type\":\"response.completed\",\"response\":{\"output_text\":\"ok\"}}\n\n";

    #[test]
    fn cancelled_after_serialization_never_opens_a_connection() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let settings = Settings {
            endpoint: format!("http://{}/v1/responses", listener.local_addr().unwrap()),
            model: "demo".into(),
            key: String::new(),
        };
        let err = ask_streaming(
            &settings,
            "看画面",
            None,
            &[],
            &[&[1], &[2]],
            false,
            &mut |event| {
                assert_eq!(event, QuestionEvent::Ready);
                Err(anyhow!("提问已取消"))
            },
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "提问已取消");
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }

    #[tokio::test]
    async fn reconnects_before_output_with_the_identical_frozen_frame() {
        let (tx, rx) = std::sync::mpsc::channel();
        let requests = run(vec![None, Some(STARTED), Some(DONE)], move |settings| {
            let mut notifications = Vec::new();
            let answer = ask_streaming(
                &settings,
                "private-question",
                None,
                &[],
                &[&[1], &[2]],
                false,
                &mut |event| {
                    notifications.push(event);
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(answer, "ok");
            tx.send(notifications).unwrap();
        })
        .await;
        assert!(requests.windows(2).all(|pair| pair[0] == pair[1]));
        let events = rx.recv().unwrap();
        use QuestionEvent::{Failure, Headers, Retry};
        let [
            QuestionEvent::Ready,
            Failure(first),
            Retry(1),
            Headers,
            Failure(second),
            Retry(2),
            Headers,
        ] = events.as_slice()
        else {
            panic!("unexpected diagnostic event order")
        };
        assert!(first.contains("第 1 次") && first.contains("未收到 HTTP 响应头"));
        assert!(second.contains("第 2 次") && second.contains("首字前断流"));
        let expected_size = format!("{:.1} KB", requests[0].len() as f64 / 1024.0);
        for diagnostic in [first, second] {
            assert!(diagnostic.contains(" ms") && diagnostic.contains(&expected_size));
            for private in [
                "test-secret",
                "private-question",
                "127.0.0.1",
                "/v1/responses",
            ] {
                assert!(!diagnostic.contains(private));
            }
        }
    }

    #[test]
    fn numeric_io_diagnostics_discard_private_error_text_and_distinguish_eof() {
        let nested = io::Error::other(io::Error::from_raw_os_error(10054));
        let error = read_error(nested, true, false);
        let failure = error.downcast_ref::<Transient>().unwrap();
        let info = failure.diagnostic(2, Duration::from_millis(412), 1024);
        for expected in ["第 2 次", "412 ms", "未收到正文", "10054", "1.0 KB"] {
            assert!(info.contains(expected));
        }
        let err = read_error(io::Error::other("private"), true, true);
        assert!(!format!("{err:?}").contains("private"));
        let eof = early_eof(false);
        let info = eof
            .downcast_ref::<Transient>()
            .unwrap()
            .diagnostic(1, Duration::ZERO, 10);
        assert!(info.contains("EOF") && !info.contains("系统错误"));
    }

    #[tokio::test]
    async fn retries_stop_at_two_and_a_cancelled_retry_never_goes_out() {
        let bad = "HTTP/1.1 502 Bad Gateway\r\nConnection: close\r\n\r\nprivate";
        let timeout = "HTTP/1.1 504 Gateway Timeout\r\nConnection: close\r\n\r\nprivate";
        run(vec![Some(bad), Some(timeout), Some(GATEWAY)], |settings| {
            let mut notifications = Vec::new();
            let error = ask_streaming(&settings, "问题", None, &[], &[], false, &mut |event| {
                notifications.push(event);
                Ok(())
            })
            .unwrap_err();
            use QuestionEvent::{Failure, Retry};
            let [
                QuestionEvent::Ready,
                Failure(first),
                Retry(1),
                Failure(second),
                Retry(2),
                Failure(last),
            ] = notifications.as_slice()
            else {
                panic!("terminal failure diagnostic was lost")
            };
            assert!(first.contains("502") && second.contains("504"));
            assert!(last.contains("第 3 次") && last.contains("HTTP 网关") && last.contains("503"));
            assert!(!last.contains("private"));
            assert!(error.to_string().contains("503"));
            assert!(!format!("{error:#}").contains("private"));
        })
        .await;
        run(vec![Some(GATEWAY)], |settings| {
            let error = ask_with_images(&settings, "问题", None, &[], &[], false, &mut |_| {
                Err(anyhow!("已取消"))
            })
            .unwrap_err();
            assert_eq!(error.to_string(), "已取消");
        })
        .await;
    }

    #[tokio::test]
    async fn does_not_retry_permanent_failures_or_ignore_retry_after() {
        run(
            vec![
                Some("HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\nprivate"),
                Some("HTTP/1.1 401 Unauthorized\r\nConnection: close\r\n\r\nprivate"),
                Some("HTTP/1.1 429 Too Many Requests\r\nConnection: close\r\n\r\nprivate"),
                Some("HTTP/1.1 503 Unavailable\r\nConnection: close\r\nRetry-After: 60\r\n\r\nprivate"),
            ],
            |settings| {
                for reason in ["400", "认证", "限流", "稍后再试"] {
                    let err = ask_with_images(&settings, "问题", None, &[], &[], false, &mut |_| {
                        panic!("permanent failure retried")
                    }).unwrap_err();
                    assert!(err.to_string().contains(reason));
                    assert!(!format!("{err:#}").contains("private"));
                }
            },
        ).await;
    }

    #[tokio::test]
    async fn never_replays_actions_observations_or_partial_answers() {
        let partial = "HTTP/1.1 200 OK\r\nContent-Length: 9999\r\n\r\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"private\"}\n\n";
        run(
            vec![Some(GATEWAY), Some(GATEWAY), Some(partial)],
            |settings| {
                let err =
                    pilot::decide(&settings, "游戏指令", "状态", &[], &[1], false).unwrap_err();
                assert!(err.to_string().contains("503"));
                let err = ask_frames(&settings, "", &[(&[1], 0)], "", false).unwrap_err();
                assert!(err.to_string().contains("503"));
                let err = ask_with_images(&settings, "问题", None, &[], &[], false, &mut |_| {
                    panic!("partial answer replayed")
                })
                .unwrap_err();
                assert!(!format!("{err:#}").contains("private"));
                assert!(!err.is::<Transient>());
            },
        )
        .await;
    }

    #[tokio::test]
    async fn probe_reuses_the_synthetic_challenge_but_does_not_replay_a_rejection() {
        let reject = "HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\nThis model does not support images";
        let requests = run(vec![Some(GATEWAY), Some(reject)], |settings| {
            let err = vision_probe::probe_image(&settings, false).unwrap_err();
            assert!(vision_probe::is_unsupported(&err));
        })
        .await;
        assert_eq!(requests[0], requests[1]);
    }

    #[test]
    fn clean_eof_before_an_answer_is_distinct_from_a_failed_or_partial_stream() {
        let metadata = "data: {\"type\":\"response.in_progress\"}\n\n";
        assert!(
            read_answer(metadata.as_bytes(), true, false)
                .unwrap_err()
                .is::<Transient>()
        );
        for line in [
            "data: {\"type\":\"response.failed\"}\n\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"x\"}\n",
            "<html>invalid provider</html>",
        ] {
            assert!(
                !read_answer(line.as_bytes(), true, false)
                    .unwrap_err()
                    .is::<Transient>()
            );
        }
    }
}
