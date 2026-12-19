//! Translate one read-only Pi tool round to/from the two HTTP dialects.
//! Only complete responses cross this boundary. Never execute streamed deltas.
use crate::pi::Plan;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

const MAX_CALLS: usize = 4;
const READ_ONLY: [&str; 5] = [
    "search_knowledge",
    "recall_memory",
    "read_ocr",
    "inspect_frame",
    "read_transcript",
];

fn tool_name(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|s| READ_ONLY.contains(s))
        .context("Pi 工具名称无效")
}

fn call_id(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|s| (1..=128).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_graphic()))
        .context("Pi 工具调用编号无效")
}

fn validate_args(name: &str, args: &Value) -> Result<()> {
    let object = args.as_object().context("Pi 工具参数必须为对象")?;
    if name == "search_knowledge" {
        let query = args["query"].as_str().context("缺少知识查询词")?;
        ensure!(
            object.len() == 1 && !query.trim().is_empty() && query.chars().count() <= 120,
            "知识查询参数无效"
        );
    } else {
        ensure!(object.is_empty(), "该只读工具不接受参数");
    }
    Ok(())
}

/// The worker decides which capabilities exist for this turn. Only an initial
/// request can advertise them. A continuation replays the matched results once.
pub(super) fn apply(body: &mut Value, responses: bool, plan: &Plan, calls: &[Value]) -> Result<()> {
    let key = if responses { "input" } else { "messages" };
    ensure!(body[key].is_array(), "模型消息格式错误");
    ensure!(
        plan.tools.len() <= READ_ONLY.len()
            && calls.len() <= MAX_CALLS
            && calls.len() == plan.results.len()
            && (calls.is_empty() || plan.tools.is_empty()),
        "Pi 工具轮次或结果数无效"
    );
    let mut tools = Vec::new();
    for (index, tool) in plan.tools.iter().enumerate() {
        let name = tool_name(&tool["name"])?;
        ensure!(
            !plan.tools[..index].iter().any(|t| t["name"] == name)
                && tool["description"]
                    .as_str()
                    .is_some_and(|s| s.len() <= 1024)
                && tool["parameters"]["type"] == "object"
                && tool["parameters"].to_string().len() <= 4096,
            "Pi 工具定义无效"
        );
        let mut function = json!({
            "name":name, "description":tool["description"], "parameters":tool["parameters"]
        });
        if responses {
            function["type"] = json!("function");
            tools.push(function);
        } else {
            tools.push(json!({"type":"function","function":function}));
        }
    }

    let mut requests = Vec::new();
    let mut outputs = Vec::new();
    for (index, call) in calls.iter().enumerate() {
        let id = call_id(&call["id"])?;
        ensure!(
            !calls[..index].iter().any(|c| c["id"] == id),
            "Pi 工具调用编号重复"
        );
        let name = tool_name(&call["name"])?;
        validate_args(name, &call["arguments"])?;
        let arguments = serde_json::to_string(&call["arguments"])?;
        let text = plan
            .results
            .iter()
            .find(|result| result["id"] == id && result["name"] == name)
            .and_then(|result| result["text"].as_str())
            .filter(|text| text.len() <= 32 * 1024)
            .context("Pi 工具结果缺失、过长或不匹配")?;
        if responses {
            requests.push(json!({"type":"function_call","call_id":id,
                "name":name,"arguments":arguments,"status":"completed"}));
            outputs.push(json!({"type":"function_call_output","call_id":id,"output":text}));
        } else {
            requests.push(json!({"type":"function","id":id,
                "function":{"name":name,"arguments":arguments}}));
            outputs.push(json!({"role":"tool","tool_call_id":id,"content":text}));
        }
    }
    // No mutation before the entire batch has been validated.
    if tools.is_empty() {
        body.as_object_mut().unwrap().remove("tools");
    } else {
        body["tools"] = Value::Array(tools);
    }
    if !calls.is_empty() {
        let messages = body[key].as_array_mut().unwrap();
        if responses {
            messages.extend(requests);
        } else {
            messages.push(json!({"role":"assistant","content":null,"tool_calls":requests}));
        }
        messages.extend(outputs);
    }
    Ok(())
}

fn completed(value: &Value) -> bool {
    value.is_object()
        && value["error"].is_null()
        && value["incomplete_details"].is_null()
        && value.get("status").is_none_or(|s| s == "completed")
}

fn push_call(calls: &mut Vec<Value>, id: &Value, function: &Value) -> Result<()> {
    let id = call_id(id)?;
    ensure!(
        calls.len() < MAX_CALLS && !calls.iter().any(|call| call["id"] == id),
        "模型工具调用过多或编号重复"
    );
    let name = tool_name(&function["name"])?;
    let encoded = function["arguments"]
        .as_str()
        .filter(|text| text.len() <= 4096)
        .context("模型工具参数缺失或过长")?;
    let arguments: Value =
        serde_json::from_str(encoded).map_err(|_| anyhow::anyhow!("模型工具参数未完整返回"))?;
    validate_args(name, &arguments)?;
    calls.push(json!({"id":id,"name":name,"arguments":arguments}));
    Ok(())
}

/// Responses uses call_id (not the optional output item id). Chat uses
/// tool_calls[].id. Validate the complete batch before returning any actions.
pub(super) fn extract(value: &Value, responses: bool) -> Result<Vec<Value>> {
    ensure!(completed(value), "模型回复有误或未完成");
    let mut calls = Vec::new();
    if responses {
        let response = match value.get("type").and_then(Value::as_str) {
            Some("response.completed") => &value["response"],
            Some("response") | None => value,
            _ => anyhow::bail!("模型回复尚未完成"),
        };
        ensure!(completed(response), "模型回复有误或未完成");
        if let Some(output) = response.get("output") {
            for item in output.as_array().context("模型输出格式无效")? {
                ensure!(completed(item), "模型输出未完成");
                if item["type"] == "function_call" {
                    push_call(&mut calls, &item["call_id"], item)?;
                } else if item["type"].as_str().is_some_and(|s| s.ends_with("_call")) {
                    anyhow::bail!("模型请求了不支持的工具");
                }
            }
        }
    } else {
        let choices = value["choices"]
            .as_array()
            .filter(|a| a.len() == 1)
            .context("模型没有返回唯一的回复")?;
        let choice = &choices[0];
        let message = &choice["message"];
        ensure!(
            completed(choice)
                && completed(message)
                && message.get("role").is_none_or(|r| r == "assistant")
                && message["function_call"].is_null(),
            "模型消息无效"
        );
        if !message["tool_calls"].is_null() {
            for item in message["tool_calls"]
                .as_array()
                .context("模型工具格式错误")?
            {
                ensure!(
                    completed(item) && item["type"] == "function",
                    "模型请求了不支持的工具"
                );
                push_call(&mut calls, &item["id"], &item["function"])?;
            }
        }
        let reason = choice.get("finish_reason");
        ensure!(
            if calls.is_empty() {
                reason.is_none_or(|r| r == "stop")
            } else {
                reason.is_some_and(|r| r == "tool_calls")
            },
            "模型回复被截断或工具调用未完成"
        );
    }
    Ok(calls)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str) -> Value {
        json!({"type":"function_call","call_id":id,"id":"fc_other",
            "name":"read_ocr","arguments":"{}","status":"completed"})
    }

    #[test]
    fn tools_use_the_native_schema_and_preserve_user_input() {
        let plan = Plan {
            tools: vec![json!({"name":"read_ocr", "description":"只读",
                "parameters":{"type":"object","properties":{}}, "extraneous":"discard"})],
            ..Plan::default()
        };
        for (responses, key) in [(true, "input"), (false, "messages")] {
            let mut body = json!({key:[{"role":"user","content":"你好"}]});
            apply(&mut body, responses, &plan, &[]).unwrap();
            assert_eq!(body[key][0]["content"], "你好");
            let tool = &body["tools"][0];
            assert_eq!(tool["type"], "function");
            let function = if responses { tool } else { &tool["function"] };
            assert_eq!(function["name"], "read_ocr");
            assert_eq!(function["parameters"]["type"], "object");
            assert!(!body.to_string().contains("discard"));
        }
    }

    #[test]
    fn four_results_are_matched_by_call_id_not_array_position() {
        let items: Vec<_> = (1..=4).map(|i| item(&format!("c{i}"))).collect();
        let calls = extract(
            &json!({"type":"response.completed","response":{"output":items}}),
            true,
        )
        .unwrap();
        assert_eq!(calls.len(), 4);
        assert!(calls[0]["arguments"].is_object());
        let mut plan = Plan {
            results: (1..=4)
                .rev()
                .map(|i| {
                    json!({
                        "id":format!("c{i}"),"name":"read_ocr","text":format!("result{i}")
                    })
                })
                .collect(),
            ..Plan::default()
        };
        for (responses, key, first) in [(true, "input", 4), (false, "messages", 1)] {
            let mut body = json!({key:[]});
            apply(&mut body, responses, &plan, &calls).unwrap();
            let messages = body[key].as_array().unwrap();
            assert_eq!(messages.len(), first + 4);
            if responses {
                assert_eq!(messages[0]["call_id"], "c1");
                assert_eq!(messages[first]["output"], "result1");
            } else {
                assert_eq!(messages[0]["tool_calls"][0]["id"], "c1");
                assert_eq!(messages[first]["content"], "result1");
            }
        }
        plan.results[0]["id"] = json!("c1");
        let mut body = json!({"input":[]});
        assert!(apply(&mut body, true, &plan, &calls).is_err());
        assert_eq!(body, json!({"input":[]}));
    }

    #[test]
    fn invalid_batches_are_rejected_whole_without_echoing_the_payload() {
        let one = item("c1");
        let five: Vec<_> = (0..5).map(|i| item(&format!("c{i}"))).collect();
        for invalid in [
            json!({"status":"incomplete","output":[one]}),
            json!({"error":{"message":"private"},"output":[one]}),
            json!({"type":"response.output_item.done","item":one}),
            json!({"output":[one,one]}),
            json!({"output":five}),
            json!({"output":[one,{"type":"custom_tool_call"}]}),
            json!({"output":[item("")]}),
        ] {
            let error = extract(&invalid, true).unwrap_err();
            assert!(!error.to_string().contains("private"));
        }
        for (field, value) in [
            ("name", json!("run_command")),
            ("status", json!("in_progress")),
            ("call_id", json!("x".repeat(129))),
            ("arguments", json!(" ".repeat(4097))),
            ("arguments", json!("{")),
            ("arguments", json!("[]")),
            ("arguments", json!("{\"extra\":true}")),
        ] {
            let mut bad = item("c2");
            bad[field] = value;
            assert!(extract(&json!({"output":[one,bad]}), true).is_err());
        }
    }

    #[test]
    fn chat_rejects_truncated_calls_even_when_the_json_is_valid() {
        let mut value = json!({"choices":[{"finish_reason":"tool_calls","message":{
            "role":"assistant","tool_calls":[{"type":"function","id":"c1",
            "function":{"name":"search_knowledge","arguments":"{\"query\":\"卫兵豪维\"}"}}]
        }}]});
        assert_eq!(
            extract(&value, false).unwrap()[0]["arguments"]["query"],
            "卫兵豪维"
        );
        value["choices"][0]["finish_reason"] = json!("length");
        assert!(extract(&value, false).is_err());
        value["choices"][0]["finish_reason"] = json!("tool_calls");
        value["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"] =
            json!(json!({"query":"卫".repeat(121)}).to_string());
        assert!(extract(&value, false).is_err());
        assert!(
            extract(&json!({"choices":[{"message":{"content":"好的"}}]}), false)
                .unwrap()
                .is_empty()
        );
    }
}
