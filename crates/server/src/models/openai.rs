//! OpenAI Responses（<https://platform.openai.com/docs/api-reference/responses>），也用于兼容它的中转站。
//!
//! 推理项和各输出项的编号放在 [`Seal`] 里，原样传回：项带着编号时，它前面的推理项也必须在。

use std::collections::HashMap;

use serde_json::{Value, json};

use crate::files::Picture;

use super::{
    Message, ModelError, Part, Reader, Request, Seal, Step, Stop, ToolCall, Update, Usage, UserPart, Wire, text,
};

pub struct OpenAi;

impl Wire for OpenAi {
    fn url(&self, base: &str) -> String {
        format!("{base}/responses")
    }

    fn models_url(&self, base: &str) -> String {
        format!("{base}/models")
    }

    fn headers(&self, key: &str) -> Vec<(&'static str, String)> {
        vec![("authorization", format!("Bearer {key}"))]
    }

    fn body(&self, model: &str, request: &Request, messages: &[Message], max_output_tokens: Option<u32>) -> Value {
        let input: Vec<Value> = messages
            .iter()
            .flat_map(|m| match m {
                Message::User(parts) => user_items(parts),
                Message::Assistant(turn) => turn.parts.iter().map(assistant_item).collect(),
            })
            .collect();
        let tools: Vec<_> = request
            .tools
            .iter()
            .map(|t| {
                // strict 要求所有参数都必填，带可选参数的工具用不了
                json!({ "type": "function", "name": t.name, "description": t.description, "parameters": t.parameters, "strict": false })
            })
            .collect();
        let mut body = json!({
            "model": model,
            "stream": true,
            "instructions": request.system,
            "input": input,
            "tools": tools,
            // 没有它，连续两次请求常落到不同的缓存上
            "prompt_cache_key": request.cache_key,
            // 让它用上以前各轮的推理；带上加密内容才能传回
            "reasoning": { "context": "all_turns" },
            "include": ["reasoning.encrypted_content"],
        });
        if let Some(n) = max_output_tokens {
            body["max_output_tokens"] = n.into();
        }
        body
    }

    fn reader(&self) -> Box<dyn Reader> {
        Box::<Stream>::default()
    }
}

/// 工具结果是独立的项，排在文字之前。
fn user_items(parts: &[UserPart]) -> Vec<Value> {
    let (mut items, mut content) = (Vec::new(), Vec::new());
    for part in parts {
        match part {
            UserPart::Text(text) => content.push(json!({ "type": "input_text", "text": text })),
            UserPart::Picture(segments) => content.extend(segments.iter().map(picture)),
            UserPart::ToolResult { call, text, pictures, .. } => {
                let output = match pictures.as_slice() {
                    [] => json!(text),
                    all => {
                        let text = json!({ "type": "input_text", "text": text });
                        std::iter::once(text).chain(all.iter().flat_map(|p| p.iter()).map(picture)).collect()
                    }
                };
                items.push(json!({ "type": "function_call_output", "call_id": call, "output": output }));
            }
        }
    }
    if !content.is_empty() {
        items.push(json!({ "role": "user", "content": content }));
    }
    items
}

fn picture(Picture { mime, base64 }: &Picture) -> Value {
    json!({ "type": "input_image", "image_url": format!("data:{mime};base64,{base64}") })
}

fn assistant_item(part: &Part) -> Value {
    let (mut item, seal) = match part {
        Part::Opaque { seal: Seal(item) } => return item.clone(),
        // 没收完的没有编号，写成简单的样子
        Part::Text { text, seal: None } => return json!({ "role": "assistant", "content": text }),
        Part::Text { text, seal } => {
            let content = json!([{ "type": "output_text", "text": text, "annotations": [] }]);
            (json!({ "type": "message", "role": "assistant", "content": content }), seal)
        }
        Part::ToolCall(ToolCall { id, name, args, seal }) => {
            (json!({ "type": "function_call", "call_id": id, "name": name, "arguments": args }), seal)
        }
    };
    if let Some(Seal(Value::Object(fields))) = seal {
        for (key, value) in fields {
            item[key] = value.clone();
        }
    }
    item
}

// ---- 读流 ----

#[derive(Default)]
struct Stream {
    parts: Vec<Part>,
    /// 输出项序号 → 第几段
    places: HashMap<u64, usize>,
}

/// 结束时的完整项才有 Seal：没收完的传回去会被拒绝。
fn part_of(item: &Value, done: bool) -> Result<Part, ModelError> {
    let seal = |keys: &[&str]| {
        let fields: serde_json::Map<_, _> =
            keys.iter().filter(|k| !item[**k].is_null()).map(|k| (k.to_string(), item[*k].clone())).collect();
        (done && !fields.is_empty()).then(|| Seal(fields.into()))
    };
    match text(item, "type") {
        "reasoning" => Ok(Part::Opaque { seal: Seal(item.clone()) }),
        "message" => {
            // 正文与拒答都当文字
            let said = |c: &Value| format!("{}{}", text(c, "text"), text(c, "refusal"));
            let whole = item["content"].as_array().into_iter().flatten().map(said).collect();
            Ok(Part::Text { text: whole, seal: seal(&["id", "status", "phase"]) })
        }
        "function_call" => Ok(Part::ToolCall(ToolCall {
            id: text(item, "call_id").into(),
            name: text(item, "name").into(),
            args: text(item, "arguments").into(),
            seal: seal(&["id"]),
        })),
        other => Err(ModelError::outside_protocol(format!("没见过的输出项 {other}"))),
    }
}

fn failure(error: &Value) -> ModelError {
    // 有的中转站只给类型
    let code = [text(error, "code"), text(error, "type")].into_iter().find(|c| !c.is_empty()).unwrap_or_default();
    let message = format!("{code}：{}", text(error, "message"));
    match code {
        "server_error" | "rate_limit_exceeded" => ModelError::transient(message),
        _ => ModelError::Permanent(message),
    }
}

impl Reader for Stream {
    fn read(&mut self, event: &Value) -> Result<Step, ModelError> {
        let number = event["output_index"].as_u64().unwrap_or(0);
        let place = || {
            let place = self.places.get(&number).copied();
            place.ok_or_else(|| ModelError::outside_protocol("输出项没开始就有事件"))
        };
        let update = match text(event, "type") {
            "response.output_item.added" => {
                let index = self.parts.len();
                self.places.insert(number, index);
                Update::Part { index, part: part_of(&event["item"], false)? }
            }
            "response.output_item.done" => Update::Part { index: place()?, part: part_of(&event["item"], true)? },
            "response.output_text.delta" | "response.refusal.delta" | "response.function_call_arguments.delta" => {
                Update::Grew { index: place()?, text: text(event, "delta").into() }
            }
            "response.completed" | "response.incomplete" => {
                let response = &event["response"];
                let n = |v: &Value| v.as_u64().unwrap_or(0);
                let usage = Usage {
                    input: n(&response["usage"]["input_tokens"]),
                    output: n(&response["usage"]["output_tokens"]),
                    cache_read: n(&response["usage"]["input_tokens_details"]["cached_tokens"]),
                    cache_write: 0,
                };
                let calls = self.parts.iter().any(|p| matches!(p, Part::ToolCall(_)));
                let stop = match (text(event, "type"), calls) {
                    ("response.completed", true) => Stop::ToolUse,
                    ("response.completed", false) => Stop::Finished,
                    _ => Stop::Cut(text(&response["incomplete_details"], "reason").into()),
                };
                return Ok(Step::Done(stop, usage));
            }
            "response.failed" => return Err(failure(&event["response"]["error"])),
            // 规范里字段在顶层，有的中转站包在 error 里
            "error" => return Err(failure(if event["error"].is_object() { &event["error"] } else { event })),
            _ => return Ok(Step::Nothing),
        };
        update.apply(&mut self.parts);
        Ok(Step::Update(update))
    }

    fn into_parts(self: Box<Self>) -> Vec<Part> {
        self.parts
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Turn;

    #[test]
    fn what_was_read_goes_back_unchanged() {
        let item = |kind: &str, n: u64, item: Value| json!({ "type": format!("response.output_item.{kind}"), "output_index": n, "item": item });
        let reasoning = json!({ "type": "reasoning", "id": "rs_1", "encrypted_content": "zz", "summary": [] });
        let message = json!({ "type": "message", "role": "assistant", "content": [{ "type": "output_text", "text": "好的", "annotations": [] }], "id": "msg_1", "status": "completed", "phase": "commentary" });
        let call =
            json!({ "type": "function_call", "call_id": "c1", "name": "ls", "arguments": "{\"a\": 1}", "id": "fc_1" });
        let events = [
            item("added", 0, json!({ "type": "reasoning", "id": "rs_1" })),
            item("done", 0, reasoning.clone()),
            item("added", 1, json!({ "type": "message", "id": "msg_1", "content": [] })),
            json!({ "type": "response.output_text.delta", "output_index": 1, "delta": "好" }),
            item("done", 1, message.clone()),
            item("added", 2, json!({ "type": "function_call", "call_id": "c1", "name": "ls", "arguments": "" })),
            json!({ "type": "response.function_call_arguments.delta", "output_index": 2, "delta": "{\"a\": 1}" }),
            item("done", 2, call.clone()),
            json!({ "type": "response.completed", "response": { "usage": { "input_tokens": 7, "output_tokens": 2, "input_tokens_details": { "cached_tokens": 5 } } } }),
        ];
        let mut reader = OpenAi.reader();
        let mut end = None;
        for event in &events {
            if let Step::Done(stop, usage) = reader.read(event).unwrap() {
                end = Some((stop, usage));
            }
        }
        assert_eq!(end, Some((Stop::ToolUse, Usage { input: 7, output: 2, cache_read: 5, cache_write: 0 })));

        let empty = Request { system: "s".into(), tools: vec![], messages: vec![], cache_key: "k".into() };
        let turn = Turn { parts: reader.into_parts(), sealed: None };
        let result = UserPart::ToolResult { call: "c1".into(), text: "out".into(), is_error: false, pictures: vec![] };
        let messages = [Message::Assistant(turn), Message::User(vec![UserPart::Text("t".into()), result])];
        let body = OpenAi.body("m", &empty, &messages, None);
        assert_eq!(
            body["input"],
            json!([
                reasoning,
                message,
                call,
                { "type": "function_call_output", "call_id": "c1", "output": "out" },
                { "role": "user", "content": [{ "type": "input_text", "text": "t" }] },
            ])
        );
    }

    #[test]
    fn failures() {
        let read = |event: Value| OpenAi.reader().read(&event).err().unwrap();
        let error = json!({ "code": "server_error", "message": "m" });
        assert!(matches!(
            read(json!({ "type": "response.failed", "response": { "error": error } })),
            ModelError::Transient { .. }
        ));
        assert!(matches!(
            read(json!({ "type": "error", "error": { "code": "bad", "message": "m" } })),
            ModelError::Permanent(_)
        ));
        assert!(matches!(
            read(json!({ "type": "error", "code": "rate_limit_exceeded" })),
            ModelError::Transient { .. }
        ));
    }
}
