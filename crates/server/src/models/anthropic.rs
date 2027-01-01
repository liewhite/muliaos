//! Anthropic Messages（<https://platform.claude.com/docs/en/api/messages>）。
//!
//! - 两个缓存断点：固定说明（连同排在它前面的工具）、最后一条消息，每次原样重发的前缀都能命中；
//! - 不提思考，各模型按自己的默认来。回来的思考块原样传回。

use std::collections::{BTreeMap, HashMap};

use serde_json::{Value, json};

use crate::files::Picture;

use super::{
    Message, ModelError, Part, Reader, Request, Seal, Step, Stop, ToolCall, Update, Usage, UserPart, Wire, text,
};

/// 协议要求必须给；这是现在各模型的上限，更老的模型在配置里调小。
const MAX_OUTPUT_TOKENS: u32 = 128_000;

pub struct Anthropic;

impl Wire for Anthropic {
    fn url(&self, base: &str) -> String {
        format!("{base}/v1/messages")
    }

    fn models_url(&self, base: &str) -> String {
        format!("{base}/v1/models?limit=1000")
    }

    fn headers(&self, key: &str) -> Vec<(&'static str, String)> {
        // 2026-10-21 只去掉了我们不用的字段；这个版本中转站都认
        vec![("x-api-key", key.into()), ("anthropic-version", "2023-06-01".into())]
    }

    fn body(&self, model: &str, request: &Request, messages: &[Message], max_output_tokens: Option<u32>) -> Value {
        let cache = json!({ "type": "ephemeral" });
        let mut messages = blocks_by_role(messages);
        if let Some((_, blocks)) = messages.last_mut()
            && let Some(last) = blocks.last_mut()
        {
            last["cache_control"] = cache.clone();
        }
        let messages: Vec<_> = messages.into_iter().map(|(role, c)| json!({ "role": role, "content": c })).collect();
        let tools: Vec<_> = request
            .tools
            .iter()
            .map(|t| json!({ "name": t.name, "description": t.description, "input_schema": t.parameters }))
            .collect();
        json!({
            "model": model,
            "max_tokens": max_output_tokens.unwrap_or(MAX_OUTPUT_TOKENS),
            "stream": true,
            "system": [{ "type": "text", "text": request.system, "cache_control": cache }],
            "tools": tools,
            "messages": messages,
        })
    }

    fn reader(&self) -> Box<dyn Reader> {
        Box::<Stream>::default()
    }
}

/// 各条消息的内容块。相邻同一方的并成一条，空的跳过。
fn blocks_by_role(all: &[Message]) -> Vec<(&'static str, Vec<Value>)> {
    let mut out: Vec<(&'static str, Vec<Value>)> = Vec::new();
    for message in all {
        let (role, blocks): (_, Vec<Value>) = match message {
            Message::User(parts) => ("user", parts.iter().flat_map(user_blocks).collect()),
            Message::Assistant(turn) => ("assistant", turn.parts.iter().filter_map(assistant_block).collect()),
        };
        match out.last_mut() {
            _ if blocks.is_empty() => {}
            Some((last, existing)) if *last == role => existing.extend(blocks),
            Some(_) | None => out.push((role, blocks)),
        }
    }
    out
}

/// 空文字块会被拒收。
fn text_block(text: &str) -> Option<Value> {
    (!text.is_empty()).then(|| json!({ "type": "text", "text": text }))
}

fn user_blocks(part: &UserPart) -> Vec<Value> {
    match part {
        UserPart::Text(text) => text_block(text).into_iter().collect(),
        UserPart::Picture(segments) => segments.iter().map(picture).collect(),
        UserPart::ToolResult { call, text, is_error, pictures } => {
            let content = match pictures.as_slice() {
                [] => json!(text),
                all => text_block(text).into_iter().chain(all.iter().flat_map(|p| p.iter()).map(picture)).collect(),
            };
            vec![json!({ "type": "tool_result", "tool_use_id": call, "content": content, "is_error": is_error })]
        }
    }
}

fn picture(Picture { mime, base64 }: &Picture) -> Value {
    json!({ "type": "image", "source": { "type": "base64", "media_type": mime, "data": base64 } })
}

fn assistant_block(part: &Part) -> Option<Value> {
    match part {
        Part::Text { text, .. } => text_block(text),
        Part::Opaque { seal: Seal(block) } => Some(block.clone()),
        Part::ToolCall(ToolCall { id, name, args, .. }) => {
            // 只收对象。生成坏了的参数当时没有执行，这里用空对象代替；重复的键取最后一个
            let input = serde_json::from_str(args).ok().filter(Value::is_object).unwrap_or_else(|| json!({}));
            Some(json!({ "type": "tool_use", "id": id, "name": name, "input": input }))
        }
    }
}

// ---- 读流 ----

#[derive(Default)]
struct Stream {
    parts: Vec<Part>,
    /// 协议里的块序号 → 第几段
    places: HashMap<u64, usize>,
    /// 用量按字段覆盖：后到的是到那时为止的累计
    usage: BTreeMap<String, u64>,
    stop: Option<Stop>,
}

impl Reader for Stream {
    fn read(&mut self, event: &Value) -> Result<Step, ModelError> {
        match text(event, "type") {
            "message_start" => {
                self.count(&event["message"]["usage"]);
                Ok(Step::Nothing)
            }
            "content_block_start" => self.start(event),
            "content_block_delta" => self.grow(event),
            "message_delta" => {
                self.count(&event["usage"]);
                if let Some(reason) = event["delta"]["stop_reason"].as_str() {
                    self.stop = Some(self.stop_of(reason, &event["delta"]["stop_details"])?);
                }
                Ok(Step::Nothing)
            }
            "message_stop" => {
                let stop = self.stop.take().unwrap_or(Stop::Cut("没有给出结束原因".into()));
                let n = |key: &str| self.usage.get(key).copied().unwrap_or(0);
                let (read, write) = (n("cache_read_input_tokens"), n("cache_creation_input_tokens"));
                let usage = Usage {
                    input: n("input_tokens") + read + write,
                    output: n("output_tokens"),
                    cache_read: read,
                    cache_write: write,
                };
                Ok(Step::Done(stop, usage))
            }
            "error" => {
                let kind = text(&event["error"], "type");
                let message = format!("{kind}：{}", text(&event["error"], "message"));
                Err(match kind {
                    "invalid_request_error"
                    | "authentication_error"
                    | "permission_error"
                    | "not_found_error"
                    | "request_too_large"
                    | "billing_error" => ModelError::Permanent(message),
                    // 过载、限流，以及中转站自己的各种断流
                    _ => ModelError::transient(message),
                })
            }
            // ping、content_block_stop，以及以后新加的
            _ => Ok(Step::Nothing),
        }
    }

    fn into_parts(self: Box<Self>) -> Vec<Part> {
        let finish = |part: Part| match part {
            // 没有参数的调用不发参数
            Part::ToolCall(call) if call.args.is_empty() => {
                Some(Part::ToolCall(ToolCall { args: "{}".into(), ..call }))
            }
            // 没有签名的传回会被拒绝
            Part::Opaque { seal } if text(&seal.0, "type") == "thinking" && text(&seal.0, "signature").is_empty() => {
                None
            }
            part @ (Part::Text { .. } | Part::ToolCall(_) | Part::Opaque { .. }) => Some(part),
        };
        self.parts.into_iter().filter_map(finish).collect()
    }
}

impl Stream {
    fn count(&mut self, usage: &Value) {
        let fields = usage.as_object().into_iter().flatten();
        self.usage.extend(fields.filter_map(|(k, v)| Some((k.clone(), v.as_u64()?))));
    }

    fn start(&mut self, event: &Value) -> Result<Step, ModelError> {
        let block = &event["content_block"];
        let part = match text(block, "type") {
            "text" => Part::Text { text: text(block, "text").into(), seal: None },
            "tool_use" => Part::ToolCall(ToolCall {
                id: text(block, "id").into(),
                name: text(block, "name").into(),
                args: String::new(),
                seal: None,
            }),
            "thinking" | "redacted_thinking" => Part::Opaque { seal: Seal(block.clone()) },
            other => return Err(ModelError::outside_protocol(format!("没见过的内容块 {other}"))),
        };
        let index = self.parts.len();
        self.places.insert(event["index"].as_u64().unwrap_or(0), index);
        Ok(self.update(Update::Part { index, part }))
    }

    fn grow(&mut self, event: &Value) -> Result<Step, ModelError> {
        let place = self.places.get(&event["index"].as_u64().unwrap_or(0));
        let index = *place.ok_or_else(|| ModelError::outside_protocol("块没开始就有增量"))?;
        let delta = &event["delta"];
        let (key, more) = match text(delta, "type") {
            "text_delta" => ("text", text(delta, "text")),
            "input_json_delta" => ("input", text(delta, "partial_json")),
            "thinking_delta" => ("thinking", text(delta, "thinking")),
            "signature_delta" => ("signature", text(delta, "signature")),
            // 引用等用不到的
            _ => return Ok(Step::Nothing),
        };
        if more.is_empty() {
            return Ok(Step::Nothing);
        }
        match &mut self.parts[index] {
            Part::Opaque { seal } => {
                seal.0[key] = format!("{}{more}", text(&seal.0, key)).into();
                Ok(Step::Nothing)
            }
            Part::Text { .. } | Part::ToolCall(_) => Ok(self.update(Update::Grew { index, text: more.into() })),
        }
    }

    fn update(&mut self, update: Update) -> Step {
        update.apply(&mut self.parts);
        Step::Update(update)
    }

    fn stop_of(&self, reason: &str, details: &Value) -> Result<Stop, ModelError> {
        match reason {
            "end_turn" | "stop_sequence" => Ok(Stop::Finished),
            "tool_use" if self.parts.iter().any(|p| matches!(p, Part::ToolCall(_))) => Ok(Stop::ToolUse),
            // 中转站把调用弄丢了
            "tool_use" => Err(ModelError::transient("模型说要调工具，流里却没有工具调用")),
            // 不存成一条空回复无声结束
            "refusal" => Err(ModelError::Permanent(format!(
                "模型的安全分类器拒绝了这次回复（类别 {}）：{}。触发它的内容在上下文里，接着在这个会话里发消息多半还会被拒，换个会话继续。",
                details["category"].as_str().unwrap_or("未说明"),
                details["explanation"].as_str().unwrap_or("没有说明"),
            ))),
            other => Ok(Stop::Cut(other.into())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{ToolDef, Turn};

    fn read(events: &[Value]) -> Result<(Vec<Part>, Stop, Usage), ModelError> {
        let (mut reader, mut shown) = (Anthropic.reader(), Vec::new());
        for event in events {
            match reader.read(event)? {
                Step::Nothing => {}
                Step::Update(update) => update.apply(&mut shown),
                Step::Done(stop, usage) => return Ok((reader.into_parts(), stop, usage)),
            }
        }
        panic!("the stream did not end")
    }

    fn start(index: u64, block: Value) -> Value {
        json!({ "type": "content_block_start", "index": index, "content_block": block })
    }

    fn delta(index: u64, delta: Value) -> Value {
        json!({ "type": "content_block_delta", "index": index, "delta": delta })
    }

    fn stop(reason: &str) -> [Value; 2] {
        let delta = json!({ "stop_reason": reason, "stop_details": { "category": "cyber", "explanation": "why" } });
        [
            json!({ "type": "message_delta", "delta": delta, "usage": { "output_tokens": 9 } }),
            json!({ "type": "message_stop" }),
        ]
    }

    fn thinking(signature: &str) -> Part {
        let data = json!({ "type": "thinking", "thinking": "hmm", "signature": signature });
        Part::Opaque { seal: Seal(data) }
    }

    fn call(args: &str) -> Part {
        Part::ToolCall(ToolCall { id: "t1".into(), name: "ls".into(), args: args.into(), seal: None })
    }

    #[test]
    fn reads_thinking_text_and_calls_in_order() {
        let mut events = vec![
            json!({ "type": "message_start", "message": { "usage": { "input_tokens": 1, "cache_read_input_tokens": 20, "cache_creation_input_tokens": 300, "output_tokens": 1 } } }),
            start(0, json!({ "type": "thinking", "thinking": "", "signature": "" })),
            delta(0, json!({ "type": "thinking_delta", "thinking": "hm" })),
            delta(0, json!({ "type": "thinking_delta", "thinking": "m" })),
            delta(0, json!({ "type": "signature_delta", "signature": "sig" })),
            json!({ "type": "ping" }),
            start(1, json!({ "type": "text", "text": "" })),
            delta(1, json!({ "type": "text_delta", "text": "看" })),
            delta(1, json!({ "type": "text_delta", "text": "看" })),
            start(2, json!({ "type": "tool_use", "id": "t1", "name": "ls", "input": {} })),
        ];
        events.extend(stop("tool_use"));
        let (parts, stop, usage) = read(&events).unwrap();
        assert_eq!(parts, [thinking("sig"), Part::Text { text: "看看".into(), seal: None }, call("{}")]);
        assert_eq!(stop, Stop::ToolUse);
        assert_eq!(usage, Usage { input: 321, output: 9, cache_read: 20, cache_write: 300 });
    }

    #[test]
    fn endings() {
        let text = start(0, json!({ "type": "text", "text": "hi" }));
        let end = |reason: &str| read(&[&[text.clone()][..], &stop(reason)].concat()).map(|(_, stop, _)| stop);
        assert_eq!(end("end_turn"), Ok(Stop::Finished));
        assert_eq!(end("max_tokens"), Ok(Stop::Cut("max_tokens".into())));
        assert!(matches!(end("refusal"), Err(ModelError::Permanent(why)) if why.contains("cyber")));
        assert!(matches!(end("tool_use"), Err(ModelError::Transient { .. })), "the call was lost");
        let error = |kind: &str| read(&[json!({ "type": "error", "error": { "type": kind, "message": "m" } })]);
        assert!(matches!(error("overloaded_error"), Err(ModelError::Transient { .. })));
        assert!(matches!(error("invalid_request_error"), Err(ModelError::Permanent(_))));
        // 想到一半被截断的思考没有签名，不留
        let cut =
            [&[start(0, json!({ "type": "thinking", "thinking": "", "signature": "" }))][..], &stop("max_tokens")]
                .concat();
        assert_eq!(read(&cut).unwrap().0, []);
    }

    #[test]
    fn writes_what_the_api_accepts() {
        let tools =
            vec![ToolDef { name: "ls".into(), description: "d".into(), parameters: json!({ "type": "object" }) }];
        let request = Request { system: "s".into(), tools, messages: vec![], cache_key: "k".into() };
        let said = |parts| Message::Assistant(Turn { parts, sealed: None });
        let history = [
            Message::User(vec![UserPart::Text("a".into()), UserPart::Text(String::new())]),
            said(vec![]),
            Message::User(vec![UserPart::Text("b".into())]),
            said(vec![call(r#"{"z":1,"a":1,"a":2}"#), call("broken")]),
        ];
        let body = Anthropic.body("m", &request, &history, Some(5));
        assert_eq!(body["max_tokens"], 5);
        assert_eq!(
            body["messages"][0]["content"],
            json!([{ "type": "text", "text": "a" }, { "type": "text", "text": "b" }])
        );
        let calls = &body["messages"][1]["content"];
        assert_eq!(calls[0]["input"].to_string(), r#"{"z":1,"a":2}"#, "key order is kept, the last duplicate wins");
        assert_eq!(calls[1]["input"], json!({}));
        assert_eq!(calls[1]["cache_control"], json!({ "type": "ephemeral" }));
    }
}
