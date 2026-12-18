//! A TCP handshake alone does not establish that the Polar gateway can
//! return HTTP headers. Warm the same connection pool with empty HEADs,
//! never concurrent copies of the billed question.
use super::{Settings, endpoint_for, model_client};
use reqwest::{Url, blocking::Client};
use std::{
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

fn affected(url: &Url) -> bool {
    matches!(
        (url.scheme(), url.port()),
        ("https", Some(8543)) | ("http", Some(8000))
    ) && url.path() == "/openai/v1/responses"
        && url
            .host_str()
            .is_some_and(|host| host.ends_with(".polardbaigateway.singapore.rds.aliyuncs.com"))
}

pub fn prepare(settings: &Settings, allow_http: bool) -> Option<String> {
    let url = endpoint_for(&settings.endpoint, allow_http).ok()?;
    if !affected(&url) {
        return None;
    }
    Some(warm(model_client().ok()?, &url))
}

fn warm(client: &Client, url: &Url) -> String {
    const STAGGER: Duration = Duration::from_millis(270);
    const LIMIT: Duration = Duration::from_millis(850);
    let start = Instant::now();
    let (tx, rx) = mpsc::channel();
    for n in 1..=3 {
        let client = client.clone();
        let url = url.clone();
        let sender = tx.clone();
        thread::spawn(move || {
            // A 404/405 is expected for HEAD on a POST-only endpoint. We
            // care about the return path, not authorization or model access.
            if let Ok(response) = client.head(url).timeout(LIMIT).send() {
                let close = response
                    .headers()
                    .get(reqwest::header::CONNECTION)
                    .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"close"));
                drop(response);
                let _ = sender.send(close);
            }
        });
        let timeout = if n == 3 { LIMIT } else { STAGGER };
        if let Ok(close) = rx.recv_timeout(timeout) {
            let state = if close {
                "返回后关闭"
            } else {
                "已收到响应头"
            };
            return format!(
                "连接检查 · 发出 {n} 次空请求 · {state} · {} ms",
                start.elapsed().as_millis()
            );
        }
    }
    format!(
        "连接检查 · 3 次空请求未及时响应 · {} ms · 继续正常提问",
        start.elapsed().as_millis()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
    };

    #[test]
    fn only_the_affected_gateway_is_checked() {
        for (endpoint, yes) in [
            (
                "https://test.polardbaigateway.singapore.rds.aliyuncs.com:8543/openai/v1/responses",
                true,
            ),
            (
                "https://test.polardbaigateway.singapore.rds.aliyuncs.com:8000/openai/v1/responses",
                false,
            ),
            (
                "http://test.polardbaigateway.singapore.rds.aliyuncs.com:8000/openai/v1/responses",
                true,
            ),
            ("http://127.0.0.1:1234/v1/responses", false),
            ("https://api.example.org/v1/responses", false),
            (
                "http://test.polardbaigateway.singapore.rds.aliyuncs.com.example.org:8000/openai/v1/responses",
                false,
            ),
        ] {
            assert_eq!(affected(&Url::parse(endpoint).unwrap()), yes);
        }
    }

    #[test]
    fn a_stalled_handshake_only_gets_a_head_the_working_socket_gets_one_post() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = Url::parse(&format!(
            "http://{}/responses",
            listener.local_addr().unwrap()
        ))
        .unwrap();
        let server = thread::spawn(move || {
            let headers = |r: &mut BufReader<std::net::TcpStream>| {
                let mut message = String::new();
                while !message.ends_with("\r\n\r\n") {
                    assert!(r.read_line(&mut message).unwrap() > 0);
                }
                message.to_lowercase()
            };
            let mut stalled = BufReader::new(listener.accept().unwrap().0);
            let mut ready = BufReader::new(listener.accept().unwrap().0);
            for reader in [&mut stalled, &mut ready] {
                reader
                    .get_ref()
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let head = headers(reader);
                assert!(head.starts_with("head /responses "));
                assert!(!head.contains("authorization") && !head.contains("payload"));
            }
            ready
                .get_mut()
                .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                .unwrap();
            let post = headers(&mut ready);
            assert!(post.starts_with("post /responses ") && post.contains("bearer test"));
            ready
                .get_mut()
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                .unwrap();
        });
        let client = super::super::client(4).unwrap();
        let report = warm(&client, &url);
        assert!(report.contains("已收到响应头"), "{report}");
        assert!(
            client
                .post(url)
                .bearer_auth("test")
                .body("payload")
                .send()
                .unwrap()
                .status()
                .is_success()
        );
        server.join().unwrap();
    }
}
