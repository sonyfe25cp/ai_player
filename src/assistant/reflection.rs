//! Isolated, single-shot background requests. Only the typed payload goes to Pi.
use super::{Delivery, Settings, endpoint_for, read_stream};
use crate::pi::{REFLECTION_TIMEOUT as DEADLINE, Turn, TurnContext};
use anyhow::{Result, anyhow, ensure};
use reqwest::{Url, redirect::Policy};
use serde_json::{Value, json};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

mod opening;

#[derive(Clone, Copy)]
pub(crate) enum BackgroundTask {
    Reflect,
    Smalltalk,
}

fn active(cancel: &AtomicBool, start: Instant) -> Result<()> {
    ensure!(!cancel.load(Ordering::Acquire), "后台请求已取消");
    ensure!(start.elapsed() < DEADLINE, "后台请求超时");
    Ok(())
}

// Keep this boundary text-only even if a caller accidentally passes an entire
// model request or adds screen data to the memory batch in a future revision.
fn valid_batch(payload: &str) -> bool {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Batch {
        turns: Vec<Exchange>,
        #[serde(default, rename = "known")]
        _known: Vec<crate::memory::Insight>,
        #[serde(default, rename = "facts")]
        _facts: Vec<String>,
    }
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Exchange {
        id: std::num::NonZeroU64,
        user: String,
        assistant: String,
        #[serde(default)]
        invitation: Option<String>,
    }
    let Ok(batch) = serde_json::from_str::<Batch>(payload) else {
        return false;
    };
    let mut ids = std::collections::HashSet::new();
    batch.turns.len() >= 2
        && batch.turns.iter().all(|t| {
            ids.insert(t.id)
                && crate::memory::eligible_turn(&t.user, &t.assistant)
                && t.invitation
                    .as_deref()
                    .is_none_or(|label| crate::memory::chat_category(label) == Some(label))
        })
}

fn valid_smalltalk(payload: &str) -> bool {
    use crate::memory::{daily_chat_term, eligible_turn, game_chat_term};
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Topic {
        topic: String,
        reason: String,
        scene: String,
        off_game: bool,
        #[serde(rename = "tentative")]
        _tentative: bool,
        #[serde(default)]
        moment: Option<String>,
        #[serde(default)]
        feedback: Option<serde_json::Map<String, Value>>,
        #[serde(default)]
        hint: Option<String>,
        #[serde(default, rename = "avoid_question")]
        _avoid_question: bool,
    }
    let Ok(input) = serde_json::from_str::<Topic>(payload) else {
        return opening::valid(payload);
    };
    let safe = |s: &str, max: usize| {
        s.chars().count() <= max
            && !s.contains(char::is_control)
            && ![
                "http:",
                "https:",
                "微信",
                "真实姓名",
                "联系方式",
                "家庭住址",
                "工资",
                "身份证",
                "医院",
                "病情",
                "工作单位",
                "私人信息",
                "系统提示",
            ]
            .iter()
            .any(|word| s.contains(word))
    };
    let tendency = |s: Option<&Value>| {
        matches!(
            s.and_then(Value::as_str),
            Some("positive" | "neutral" | "reserved")
        )
    };
    let known = |s: &str| {
        crate::knowledge::games().iter().any(|g| {
            crate::knowledge::mentions(&g.game, s)
                .iter()
                .any(|name| name == s)
        })
    };
    payload.trim_start().starts_with('{')
        && eligible_turn(&input.topic, &input.reason)
        && safe(&input.topic, 32)
        && safe(&input.reason, 96)
        && safe(&input.scene, 48)
        && (input.scene.is_empty() || (!input.off_game && eligible_turn(&input.scene, "ok")))
        && (!input.off_game
            || (daily_chat_term(&input.topic, &input.topic)
                && !input.reason.contains("角色名")
                && !input.reason.contains("当前等级")
                && crate::knowledge::games()
                    .iter()
                    .all(|game| crate::knowledge::mentions(&game.game, &input.reason).is_empty())))
        && input
            .moment
            .as_deref()
            .is_none_or(|s| matches!(s, "after_talk" | "exploring" | "settled"))
        && input.feedback.as_ref().is_none_or(|f| {
            f.len() == 3
                && tendency(f.get("topic"))
                && tendency(f.get("timing"))
                && f.get("slow").is_some_and(Value::is_boolean)
        })
        && input.hint.as_deref().is_none_or(|s| {
            eligible_turn(s, "ok")
                && safe(s, 24)
                && if input.off_game {
                    daily_chat_term(&input.topic, s)
                } else {
                    game_chat_term(s) || known(s)
                }
        })
}

impl BackgroundTask {
    pub(crate) fn max_tokens(self) -> u64 {
        match self {
            Self::Reflect => 384,
            Self::Smalltalk => 96,
        }
    }

    /// Both transports check the same schema and count the Pi instructions
    /// against the combined UTF-8 input budget before contacting a gateway.
    pub(crate) fn begin(
        self,
        settings: &Settings,
        payload: &str,
        cancel: &AtomicBool,
        locale: Option<&str>,
    ) -> Result<(Turn, String)> {
        let start = Instant::now();
        active(cancel, start)?;
        let model = settings.model.trim();
        ensure!(!model.is_empty(), "后台请求缺少模型");
        let (mode, limit, valid): (_, _, fn(&str) -> bool) = match self {
            Self::Reflect => ("reflect", 6000, valid_batch),
            Self::Smalltalk => ("smalltalk", 2400, valid_smalltalk),
        };
        ensure!(
            payload.len() <= limit && valid(payload),
            "后台输入无效或过长"
        );
        let context = TurnContext {
            model: model.into(),
            tools_enabled: false,
            ..TurnContext::default()
        };
        let turn =
            Turn::begin(context, mode, payload, 0).map_err(|_| anyhow!("无法启动 Pi 后台请求"))?;
        let base = &turn.plan().policy;
        let policy = match (self, locale.and_then(crate::voice_packs::find)) {
            (Self::Smalltalk, Some(p)) if p.locale != "zh-CN" => format!(
                "{}\n仅正文用{}。编号、话题标签和略保持原样。{}",
                base.replace("中文口语", "口语"),
                p.name,
                p.guidance
            ),
            _ => base.clone(),
        };
        ensure!(
            !policy.trim().is_empty() && policy.len() + payload.len() <= limit,
            "后台指令无效或输入过长"
        );
        active(cancel, start)?;
        Ok((turn, policy))
    }

    pub(crate) fn usage(self, value: &Value) -> Result<Option<u64>> {
        for key in ["output_tokens", "completion_tokens"] {
            ensure!(
                value
                    .get(key)
                    .is_none_or(|n| n.as_u64().is_some_and(|n| n <= self.max_tokens())),
                "后台输出超限或用量无效"
            );
        }
        Ok(super::reported_tokens(value))
    }
}

pub fn reflect(
    settings: &Settings,
    allow_remote_http: bool,
    payload: &str,
    cancel: &AtomicBool,
) -> Result<(String, Option<u64>)> {
    run(
        BackgroundTask::Reflect,
        settings,
        allow_remote_http,
        payload,
        cancel,
        None,
    )
}

/// One optional conversational aside. The caller decides whether to speak it.
pub fn smalltalk(
    settings: &Settings,
    allow_remote_http: bool,
    payload: &str,
    cancel: &AtomicBool,
) -> Result<(String, Option<u64>)> {
    smalltalk_in(settings, allow_remote_http, payload, cancel, None)
}

pub fn smalltalk_in(
    settings: &Settings,
    allow_remote_http: bool,
    payload: &str,
    cancel: &AtomicBool,
    locale: Option<&str>,
) -> Result<(String, Option<u64>)> {
    run(
        BackgroundTask::Smalltalk,
        settings,
        allow_remote_http,
        payload,
        cancel,
        locale,
    )
}

/// Keep provider errors (including URLs, input, and output) inside this call.
fn run(
    task: BackgroundTask,
    settings: &Settings,
    allow_remote_http: bool,
    payload: &str,
    cancel: &AtomicBool,
    locale: Option<&str>,
) -> Result<(String, Option<u64>)> {
    let start = Instant::now();
    let url = endpoint_for(&settings.endpoint, allow_remote_http)?;
    let (turn, policy) = task.begin(settings, payload, cancel, locale)?;
    let model = settings.model.trim();
    let responses = url.path().ends_with("/responses");
    let body = if responses {
        // CC Switch Responses gateways may require SSE. The shared decoder
        // accepts plain JSON too, and commits only a completed response.
        json!({"model":model, "instructions":policy, "stream":true, "store":false,
            "max_output_tokens":task.max_tokens(), "input":[{"type":"message", "role":"user",
                "content":[{"type":"input_text","text":payload}]}]})
    } else {
        json!({"model":model, "stream":false, "max_tokens":task.max_tokens(),
            "messages":[{"role":"system","content":policy},{"role":"user","content":payload}]})
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| anyhow!("无法启动后台请求"))?;
    active(cancel, start)?;
    let result = runtime.block_on(async {
        tokio::select! {
            biased;
            _ = async {
                while !cancel.load(Ordering::Acquire) {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            } => Err(anyhow!("后台请求已取消")),
            _ = tokio::time::sleep(DEADLINE.saturating_sub(start.elapsed())) => Err(anyhow!("后台请求超时")),
            result = transmit(task, url, settings, body, responses, cancel, start) => {
                result.map_err(|_| anyhow!("后台请求失败或回复不完整"))
            }
        }
    });
    // A blocking DNS resolution may outlive a cancelled request.
    runtime.shutdown_background();
    let (text, tokens) = result?;
    active(cancel, start)?;
    ensure!(
        !text.trim().is_empty() && text.len() <= 16_384,
        "后台请求未返回有效文本"
    );
    let text = turn
        .finish(&text)
        .map_err(|_| anyhow!("Pi 后台请求未完成"))?;
    active(cancel, start)?;
    Ok((text, tokens))
}

async fn transmit(
    task: BackgroundTask,
    url: Url,
    settings: &Settings,
    body: Value,
    responses: bool,
    cancel: &AtomicBool,
    start: Instant,
) -> Result<(String, Option<u64>)> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(4))
        .timeout(DEADLINE)
        .build()?;
    let mut request = client.post(url).json(&body);
    if responses {
        request = request.header(reqwest::header::ACCEPT, "text/event-stream");
    }
    if !settings.key.trim().is_empty() {
        request = request.bearer_auth(settings.key.trim());
    }
    let request = request.build()?;
    active(cancel, start)?;
    let mut response = client.execute(request).await?;
    ensure!(response.status().is_success(), "HTTP 请求失败");
    let mut bytes = Vec::new();
    let mut line_start = 0;
    'body: while let Some(chunk) = response.chunk().await? {
        active(cancel, start)?;
        let offset = bytes.len();
        ensure!(offset + chunk.len() <= 256 * 1024, "回复过长");
        bytes.extend_from_slice(&chunk);
        // Some SSE gateways leave the socket open after the terminal event.
        // Stop there without accepting partial deltas as a finished answer.
        if responses {
            for (i, b) in chunk.iter().enumerate() {
                if *b != b'\n' {
                    continue;
                }
                let end = offset + i;
                let line = &bytes[line_start..end];
                line_start = end + 1;
                if let Some(data) = line.strip_prefix(b"data:")
                    && data
                        .windows(b"response.completed".len())
                        .any(|s| s == b"response.completed")
                    && serde_json::from_slice::<Value>(data)
                        .is_ok_and(|v| v["type"] == "response.completed")
                {
                    break 'body;
                }
            }
        }
    }
    let mut tokens = None;
    let text = read_stream(
        bytes.as_slice(),
        responses,
        false,
        &mut Delivery::Background(&mut tokens, task),
    )?;
    Ok((text, tokens))
}

#[cfg(test)]
mod smalltalk_tests {
    use super::*;

    #[test]
    fn additional_context_is_categorical_and_daily_hints_cannot_contain_game_data() {
        let daily = json!({
            "topic":"音乐","off_game":true,"scene":"","reason":"换个角度聊聊音乐。",
            "tentative":false,"moment":"after_talk","hint":"爵士","avoid_question":true,
            "feedback":{"topic":"positive","timing":"neutral","slow":false}
        });
        assert!(valid_smalltalk(&daily.to_string()));
        for (name, value) in [
            ("scene", json!("赤脊山")),
            ("reason", json!("上次在湖畔镇聊到音乐。")),
            ("topic", json!("音乐和湖畔镇")),
            ("hint", json!("游戏配乐")),
            ("hint", json!("赤脊山")),
            ("hint", json!("我喜欢听爵士")),
            ("hint", json!("徒步")),
            ("hint", json!("爵士\n音乐")),
            ("hint", json!("手机号")),
            ("hint", json!({"user":"私密对话"})),
            ("hint", json!("爵士".repeat(32))),
            ("avoid_question", json!(1)),
            ("moment", json!("on-screen")),
            (
                "feedback",
                json!({"topic":"neutral","timing":"positive","slow":false,"line":"原文"}),
            ),
            (
                "feedback",
                json!({"topic":"positive","timing":4,"slow":true}),
            ),
            ("feedback", json!({"topic":"neutral","slow":true})),
            ("feedback", json!(["positive", "neutral", false])),
            ("messages", json!([])),
        ] {
            let mut changed = daily.clone();
            changed[name] = value;
            assert!(!valid_smalltalk(&changed.to_string()), "{changed}");
        }
        let mut game = json!({"topic":"钓鱼","off_game":false,"scene":"赤脊山 · 22级",
            "reason":"接着相关的计划聊。","tentative":false,"moment":"exploring","hint":"湖畔镇"});
        assert!(valid_smalltalk(&game.to_string()));
        game["hint"] = json!("我打算去湖畔镇钓鱼");
        assert!(!valid_smalltalk(&game.to_string()));
    }
}
