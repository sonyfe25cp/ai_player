//! Deterministic replay of structured evidence. No game window, keys, network,
//! clock, filesystem or model are needed. Every action uses the live parser.
use super::{Observation, Plan, Status, skills};
use crate::{
    assistant::pilot::{self, Action},
    orders::{self, Order},
};
use anyhow::{Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    goal: String,
    events: Vec<Event>,
    expected: Option<Status>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Event {
    Observe(Observation),
    Step(Box<serde_json::value::RawValue>),
    Destination(String),
}

pub fn run(input: &str) -> Result<Value> {
    ensure!(input.len() <= 1024 * 1024, "回放文件过大");
    let case: Case = serde_json::from_str(input)?;
    ensure!(
        case.goal.chars().count() <= 500 && orders::parse(&case.goal) == Some(Order::Goal),
        "需提供有效的游戏目标"
    );
    ensure!(
        !case.events.is_empty() && case.events.len() <= 1000,
        "需要 1 到 1000 条回放事件"
    );
    let mut plan = Plan::new(&case.goal);
    let mut log = vec![];
    let mut stage_count = 0u32;
    let mut steps = 0u32;
    let mut last_seq = 0;
    let mut last_action_seq = 0;
    let mut status = Status::Uncertain;
    let mut finished = false;
    for event in case.events {
        ensure!(!finished, "回放在终止后仍有事件");
        let skill = skills::id(plan.current());
        let mut reason = None;
        let mut advance = false;
        let kind = match event {
            Event::Observe(sample) => {
                sample.validate()?;
                ensure!(sample.seq > last_seq, "回放帧号必须严格递增");
                last_seq = sample.seq;
                plan.observe(sample);
                if let Some(r) = plan.result()
                    && r.terminal_error()
                {
                    status = r.status;
                    finished = true;
                }
                "observe"
            }
            Event::Destination(text) => {
                ensure!(plan.paused(), "没有待补充的目的站");
                let name = orders::goal::destination_reply(&text)
                    .ok_or_else(|| anyhow::anyhow!("站名无效"))?;
                plan.set_destination(name);
                "destination"
            }
            Event::Step(step) => {
                ensure!(last_seq > last_action_seq, "每一步都需要新观测");
                last_action_seq = last_seq;
                steps += 1;
                ensure!(steps <= 100, "超出单条委托步数");
                let d = pilot::parse(&format!(r#"{{"progress":"","step":{}}}"#, step.get()))?;
                let name = d.action.name();
                if let Err(msg) = plan.validate(&d.action) {
                    status = Status::Blocked;
                    reason = Some(msg.to_owned());
                    finished = true;
                } else {
                    match d.action {
                        Action::Stop { reason: why } => {
                            reason = Some(why);
                            finished = true;
                        }
                        Action::Done { .. } => {
                            if let Some(evidence) = plan.confirmed() {
                                reason = Some(evidence.to_owned());
                                stage_count += 1;
                                advance = true;
                            } else {
                                reason = Some("仅有模型报告，缺少本机证据".into());
                                finished = true;
                            }
                        }
                        ref action => plan.record(action),
                    }
                }
                name
            }
        };
        log.push(json!({"skill":skill,"event":kind,"seq":last_seq,"result":plan.result(),"reason":reason}));
        if advance && !plan.advance() {
            status = Status::Verified;
            finished = true;
        }
    }
    if let Some(expected) = case.expected {
        ensure!(
            status == expected,
            "回放结果不符，预期 {expected:?}，实际 {status:?}"
        );
    }
    Ok(
        json!({"status":status,"verified_stages":stage_count,"steps":steps,"frames_through":last_seq,"events":log}),
    )
}
