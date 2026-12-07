//! Chat Completions, as DeepSeek speaks it: a conversation kept in the
//! shape of Anthropic's Messages is turned into this one on the way out,
//! and the stream of the answer is turned back into the same blocks.

use serde_json::{Value, json};

use super::provider::Provider;
use super::{Response, StreamEvent, Usage};

/// The kind of the block that holds reasoning of a model that is not
/// Claude: kept in the conversation with whose it is, so that it goes back
/// to that provider and to no other.
pub const REASONING: &str = "reasoning";

/// The reasoning of one of `provider`'s models, as a block of the conversation.
pub fn reasoning_block(provider: Provider, mut what: Value) -> Value {
    what["type"] = json!(REASONING);
    what["of"] = json!(provider.key());
    what
}

/// Whether `block` is reasoning of one of `provider`'s models.
pub fn is_reasoning_of(block: &Value, provider: Provider) -> bool {
    block["type"] == REASONING && block["of"] == provider.key()
}

/// The blocks of a message, whether it was written as blocks or as text.
pub fn blocks_of(message: &Value) -> Vec<Value> {
    match &message["content"] {
        Value::String(text) => vec![json!({"type": "text", "text": text})],
        Value::Array(blocks) => blocks.clone(),
        _ => Vec::new(),
    }
}

/// A picture of the conversation as an address that holds it whole.
pub fn data_url(picture: &Value) -> Option<String> {
    let source = &picture["source"];
    Some(format!("data:{};base64,{}", source["media_type"].as_str()?, source["data"].as_str()?))
}

/// What a tool answered: its text, and the pictures it came with.
pub fn result_parts(result: &Value) -> (String, Vec<String>) {
    let blocks = blocks_of(result);
    let text: Vec<&str> = blocks.iter().filter(|block| block["type"] == "text").filter_map(|block| block["text"].as_str()).collect();
    let pictures = blocks.iter().filter(|block| block["type"] == "image").filter_map(data_url).collect();
    (text.join("\n"), pictures)
}

/// The request for the next answer in a conversation.
pub fn body(model: &str, system: &str, tools: &[Value], messages: &[Value]) -> Value {
    let mut sent = Vec::new();
    if !system.is_empty() {
        sent.push(json!({"role": "system", "content": system}));
    }
    for message in messages {
        match message["role"].as_str() {
            Some("assistant") => sent.extend(assistant_message(message)),
            _ => user_messages(message, &mut sent),
        }
    }
    let mut body = json!({
        "model": model,
        "messages": sent,
        "stream": true,
        // Without this the stream does not say what the request cost.
        "stream_options": {"include_usage": true},
    });
    if !tools.is_empty() {
        let functions: Vec<Value> = tools
            .iter()
            .map(|tool| json!({"type": "function", "function": {"name": tool["name"], "description": tool["description"], "parameters": tool["input_schema"]}}))
            .collect();
        body["tools"] = json!(functions);
    }
    body
}

/// The request for a few words from the small model, at once.
pub fn short_body(model: &str, system: &str, prompt: &str, max_tokens: u32) -> Value {
    json!({
        "model": model,
        "messages": [{"role": "system", "content": system}, {"role": "user", "content": prompt}],
        "stream": true,
        "max_tokens": max_tokens,
        // A suggestion that comes after a think comes too late.
        "thinking": {"type": "disabled"},
    })
}

/// What the model said in one turn, with the tools it called and the
/// reasoning it has to be handed back.
fn assistant_message(message: &Value) -> Option<Value> {
    let blocks = blocks_of(message);
    let texts = |kind: &str, field: &str| -> String {
        let of_kind = blocks.iter().filter(|block| block["type"] == kind && (kind != REASONING || is_reasoning_of(block, Provider::DeepSeek)));
        of_kind.filter_map(|block| block[field].as_str()).collect::<Vec<_>>().join("\n")
    };
    let (text, reasoning) = (texts("text", "text"), texts(REASONING, "text"));
    let calls: Vec<Value> = blocks
        .iter()
        .filter(|block| block["type"] == "tool_use")
        .map(|call| json!({"id": call["id"], "type": "function", "function": {"name": call["name"], "arguments": call["input"].to_string()}}))
        .collect();
    if text.is_empty() && calls.is_empty() {
        return None;
    }
    let mut sent = json!({"role": "assistant", "content": if text.is_empty() { Value::Null } else { json!(text) }});
    // DeepSeek answers 400 to a conversation with tools whose reasoning
    // does not come back with it.
    if !reasoning.is_empty() {
        sent["reasoning_content"] = json!(reasoning);
    }
    if !calls.is_empty() {
        sent["tool_calls"] = json!(calls);
    }
    Some(sent)
}

/// What the user's side said in one turn: the answers of the tools, each a
/// message of its own, and then the user's own words and pictures.
fn user_messages(message: &Value, sent: &mut Vec<Value>) {
    let mut parts = Vec::new();
    for block in blocks_of(message) {
        match block["type"].as_str() {
            Some("tool_result") => {
                let (text, pictures) = result_parts(&block);
                let text = if text.is_empty() && pictures.is_empty() { "(nothing)".to_string() } else { text };
                sent.push(json!({"role": "tool", "tool_call_id": block["tool_use_id"], "content": text}));
                // A tool's answer is text here; its pictures follow in the user's name.
                if !pictures.is_empty() {
                    parts.push(json!({"type": "text", "text": "The pictures the tool answered with:"}));
                    parts.extend(pictures.into_iter().map(|url| json!({"type": "image_url", "image_url": {"url": url}})));
                }
            }
            Some("text") => parts.push(json!({"type": "text", "text": block["text"]})),
            Some("image") => parts.extend(data_url(&block).map(|url| json!({"type": "image_url", "image_url": {"url": url}}))),
            _ => {}
        }
    }
    if parts.is_empty() {
        return;
    }
    // Words alone go as words, which every server of this kind takes.
    let content = match parts.iter().all(|part| part["type"] == "text") {
        true => json!(parts.iter().filter_map(|part| part["text"].as_str()).collect::<Vec<_>>().join("\n\n")),
        false => json!(parts),
    };
    sent.push(json!({"role": "user", "content": content}));
}

/// A tool call as it arrives, a piece at a time.
#[derive(Default)]
struct Call {
    id: String,
    name: String,
    arguments: String,
}

/// Puts the answer together from the pieces of the stream.
#[derive(Default)]
pub struct Builder {
    reasoning: String,
    text: String,
    calls: Vec<Call>,
    /// Why the model stopped, once the stream has said.
    finish: Option<String>,
    usage: Usage,
}

impl Builder {
    /// Takes in the data of one event, and says what the UI should hear of it.
    pub fn apply(&mut self, data: &str) -> Option<StreamEvent> {
        if data.trim() == "[DONE]" {
            self.finish.get_or_insert_with(|| "stop".to_string());
            return self.close();
        }
        let chunk: Value = serde_json::from_str(data).ok()?;
        if let Some(error) = chunk.get("error").filter(|error| !error.is_null()) {
            let kind = error["type"].as_str().or(error["code"].as_str()).unwrap_or("error");
            let message = error["message"].as_str().unwrap_or("the stream failed");
            return Some(StreamEvent::Failed(format!("API error ({kind}): {message}")));
        }
        let usage = &chunk["usage"];
        if usage.is_object() {
            let count = |value: &Value| value.as_u64().unwrap_or(0);
            // DeepSeek and OpenAI name what was read from the cache differently.
            let cached = count(&usage["prompt_cache_hit_tokens"]).max(count(&usage["prompt_tokens_details"]["cached_tokens"]));
            self.usage = Usage {
                input: count(&usage["prompt_tokens"]).saturating_sub(cached),
                cache_read: cached,
                cache_write: 0,
                output: count(&usage["completion_tokens"]),
            };
        }
        let choice = &chunk["choices"][0];
        if let Some(finish) = choice["finish_reason"].as_str() {
            self.finish = Some(finish.to_string());
        }
        let delta = &choice["delta"];
        let mut heard = None;
        // Servers of this kind name the reasoning one of two ways.
        let reasoning = delta["reasoning_content"].as_str().or(delta["reasoning"].as_str());
        if let Some(reasoning) = reasoning.filter(|reasoning| !reasoning.is_empty()) {
            if self.reasoning.is_empty() {
                heard = Some(StreamEvent::Thinking);
            }
            self.reasoning.push_str(reasoning);
        }
        for piece in delta["tool_calls"].as_array().into_iter().flatten() {
            let index = piece["index"].as_u64().unwrap_or(self.calls.len().saturating_sub(1) as u64) as usize;
            if self.calls.len() <= index {
                self.calls.resize_with(index + 1, Call::default);
                heard = Some(StreamEvent::CallingTool);
            }
            let call = &mut self.calls[index];
            if let Some(id) = piece["id"].as_str().filter(|id| !id.is_empty()) {
                call.id = id.to_string();
            }
            call.name.push_str(piece["function"]["name"].as_str().unwrap_or_default());
            call.arguments.push_str(piece["function"]["arguments"].as_str().unwrap_or_default());
        }
        if let Some(text) = delta["content"].as_str().filter(|text| !text.is_empty()) {
            self.text.push_str(text);
            heard = Some(StreamEvent::Text(text.to_string()));
        }
        heard
    }

    /// The answer, if the stream got as far as saying why it stopped.
    pub fn close(&mut self) -> Option<StreamEvent> {
        let finish = self.finish.take()?;
        let mut content = Vec::new();
        let mut invalid_inputs = Vec::new();
        if !self.reasoning.is_empty() {
            content.push(reasoning_block(Provider::DeepSeek, json!({"text": std::mem::take(&mut self.reasoning)})));
        }
        if !self.text.is_empty() {
            content.push(json!({"type": "text", "text": std::mem::take(&mut self.text)}));
        }
        let called = !self.calls.is_empty();
        for (index, call) in std::mem::take(&mut self.calls).into_iter().enumerate() {
            let id = if call.id.is_empty() { format!("call_{index}") } else { call.id };
            content.push(tool_use(&id, &call.name, &call.arguments, &mut invalid_inputs));
        }
        let stop_reason = match finish.as_str() {
            // Some servers say "stop" of an answer that calls tools.
            "tool_calls" | "stop" if called => "tool_use",
            "stop" => "end_turn",
            "length" => "max_tokens",
            "content_filter" => "refusal",
            other => other,
        };
        Some(StreamEvent::Done(Response { content, stop_reason: stop_reason.to_string(), invalid_inputs, usage: std::mem::take(&mut self.usage) }))
    }
}

/// A tool call as a block of the conversation. Arguments that are not an
/// object in JSON are set aside in `invalid` under the call's id, for the
/// model to be shown what it wrote.
pub fn tool_use(id: &str, name: &str, arguments: &str, invalid: &mut Vec<(String, String)>) -> Value {
    let input = match arguments.trim() {
        // A call with no parameters may come with no arguments at all.
        "" => json!({}),
        written => match serde_json::from_str::<Value>(written) {
            Ok(input) if input.is_object() => input,
            _ => {
                invalid.push((id.to_string(), arguments.to_string()));
                json!({})
            }
        },
    };
    json!({"type": "tool_use", "id": id, "name": name, "input": input})
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A conversation with everything in it: words, a picture, a tool call
    /// with reasoning before it, the tool's answer with a picture, and
    /// Claude's own thinking, which is nobody else's to read.
    pub fn conversation() -> Vec<Value> {
        let picture = json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"}});
        vec![
            json!({"role": "user", "content": [{"type": "text", "text": "<workspace>\nOpen folder: demo\n</workspace>"}, {"type": "text", "text": "What is in a.txt?"}, picture.clone()]}),
            json!({"role": "assistant", "content": [
                {"type": "thinking", "thinking": "Claude's", "signature": "sig"},
                {"type": "reasoning", "of": "deepseek", "text": "I should read it."},
                {"type": "reasoning", "of": "openai", "item": {"type": "reasoning", "id": "rs_1", "summary": [], "encrypted_content": "sealed"}},
                {"type": "text", "text": "Let me look."},
                {"type": "tool_use", "id": "call_1", "name": "read_file", "input": {"path": "a.txt"}},
                {"type": "tool_use", "id": "call_2", "name": "list_files", "input": {}},
            ]}),
            json!({"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "call_1", "content": "one\ntwo\n", "is_error": false},
                {"type": "tool_result", "tool_use_id": "call_2", "content": [{"type": "text", "text": "a.txt"}, picture], "is_error": false},
            ]}),
            json!({"role": "assistant", "content": [{"type": "text", "text": "It holds two lines."}]}),
            json!({"role": "user", "content": "Thanks."}),
        ]
    }

    #[test]
    fn a_conversation_is_turned_into_chat_messages() {
        let tools = [json!({"name": "read_file", "description": "Reads a file.", "input_schema": {"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}})];
        let body = body("deepseek-v4-pro", "Be brief.", &tools, &conversation());
        assert_eq!(body["model"], "deepseek-v4-pro");
        assert_eq!((&body["stream"], &body["stream_options"]), (&json!(true), &json!({"include_usage": true})));
        assert_eq!(body["tools"], json!([{"type": "function", "function": {"name": "read_file", "description": "Reads a file.", "parameters": {"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}}}]));
        let picture = json!({"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}});
        assert_eq!(body["messages"], json!([
            {"role": "system", "content": "Be brief."},
            {"role": "user", "content": [{"type": "text", "text": "<workspace>\nOpen folder: demo\n</workspace>"}, {"type": "text", "text": "What is in a.txt?"}, picture]},
            // Its own reasoning goes back; Claude's and OpenAI's do not.
            {"role": "assistant", "content": "Let me look.", "reasoning_content": "I should read it.", "tool_calls": [
                {"id": "call_1", "type": "function", "function": {"name": "read_file", "arguments": "{\"path\":\"a.txt\"}"}},
                {"id": "call_2", "type": "function", "function": {"name": "list_files", "arguments": "{}"}},
            ]},
            {"role": "tool", "tool_call_id": "call_1", "content": "one\ntwo\n"},
            {"role": "tool", "tool_call_id": "call_2", "content": "a.txt"},
            {"role": "user", "content": [{"type": "text", "text": "The pictures the tool answered with:"}, picture]},
            {"role": "assistant", "content": "It holds two lines."},
            {"role": "user", "content": "Thanks."},
        ]));

        // No tools offered, none named; a call without words has no content.
        let bare = super::body("deepseek-flash", "", &[], &[json!({"role": "assistant", "content": [{"type": "tool_use", "id": "c", "name": "t", "input": {}}]})]);
        assert!(bare.get("tools").is_none());
        assert_eq!(bare["messages"], json!([{"role": "assistant", "content": null, "tool_calls": [{"id": "c", "type": "function", "function": {"name": "t", "arguments": "{}"}}]}]));
        let short = short_body("deepseek-flash", "Go on.", "fn ma", 256);
        assert_eq!((&short["max_tokens"], &short["thinking"]), (&json!(256), &json!({"type": "disabled"})));
    }

    fn read(chunks: &[Value], ends: bool) -> (Vec<StreamEvent>, Option<Response>) {
        let mut builder = Builder::default();
        let mut heard = Vec::new();
        let mut data: Vec<String> = chunks.iter().map(Value::to_string).collect();
        if ends {
            data.push("[DONE]".to_string());
        }
        for data in data {
            match builder.apply(&data) {
                Some(StreamEvent::Done(response)) => return (heard, Some(response)),
                Some(event) => heard.push(event),
                None => {}
            }
        }
        match builder.close() {
            Some(StreamEvent::Done(response)) => (heard, Some(response)),
            _ => (heard, None),
        }
    }

    fn delta(delta: Value) -> Value {
        json!({"choices": [{"index": 0, "delta": delta, "finish_reason": null}], "usage": null})
    }

    #[test]
    fn an_answer_with_reasoning_and_tool_calls_is_read_from_its_pieces() {
        let (heard, response) = read(
            &[
                delta(json!({"role": "assistant", "content": ""})),
                delta(json!({"reasoning_content": "I should "})),
                delta(json!({"reasoning_content": "read it."})),
                delta(json!({"content": "Let me "})),
                delta(json!({"content": "look."})),
                delta(json!({"tool_calls": [{"index": 0, "id": "call_1", "type": "function", "function": {"name": "read_file", "arguments": ""}}]})),
                delta(json!({"tool_calls": [{"index": 0, "function": {"arguments": "{\"path\":"}}]})),
                delta(json!({"tool_calls": [{"index": 0, "function": {"arguments": "\"a.txt\"}"}}]})),
                delta(json!({"tool_calls": [{"index": 1, "id": "call_2", "type": "function", "function": {"name": "list_files", "arguments": ""}}]})),
                // DeepSeek says what it cost with the last piece.
                json!({"choices": [{"index": 0, "delta": {"content": ""}, "finish_reason": "tool_calls"}],
                    "usage": {"prompt_tokens": 1200, "completion_tokens": 80, "prompt_cache_hit_tokens": 1000, "prompt_cache_miss_tokens": 200}}),
            ],
            true,
        );
        assert_eq!(heard, [
            StreamEvent::Thinking,
            StreamEvent::Text("Let me ".into()),
            StreamEvent::Text("look.".into()),
            StreamEvent::CallingTool,
            StreamEvent::CallingTool,
        ]);
        let response = response.unwrap();
        assert!(response.wants_tools());
        assert_eq!(response.content, [
            json!({"type": "reasoning", "of": "deepseek", "text": "I should read it."}),
            json!({"type": "text", "text": "Let me look."}),
            json!({"type": "tool_use", "id": "call_1", "name": "read_file", "input": {"path": "a.txt"}}),
            json!({"type": "tool_use", "id": "call_2", "name": "list_files", "input": {}}),
        ]);
        assert_eq!(response.usage, Usage { input: 200, cache_read: 1000, cache_write: 0, output: 80 });
        assert!(response.invalid_inputs.is_empty());
        // What comes back is what goes out again, reasoning included.
        let again = body("deepseek-v4-pro", "", &[], &[json!({"role": "assistant", "content": response.replay_content()})]);
        assert_eq!(again["messages"][0]["reasoning_content"], "I should read it.");
        assert_eq!(again["messages"][0]["tool_calls"][0]["function"]["arguments"], "{\"path\":\"a.txt\"}");
    }

    #[test]
    fn how_an_answer_ended_is_said_in_the_panels_words() {
        let ended = |finish: &str, usage: Value| {
            let last = json!({"choices": [{"index": 0, "delta": {}, "finish_reason": finish}]});
            // OpenAI's kind sends the cost in a piece of its own, with no choices.
            read(&[delta(json!({"content": "Hello."})), last, json!({"choices": [], "usage": usage})], true).1.unwrap()
        };
        let plain = ended("stop", json!({"prompt_tokens": 50, "completion_tokens": 3, "prompt_tokens_details": {"cached_tokens": 40}}));
        assert!(plain.is_complete());
        assert_eq!(plain.content, [json!({"type": "text", "text": "Hello."})]);
        assert_eq!(plain.usage, Usage { input: 10, cache_read: 40, cache_write: 0, output: 3 });
        assert_eq!(ended("length", Value::Null).stop_reason, "max_tokens");
        assert_eq!(ended("content_filter", Value::Null).stop_reason, "refusal");
        assert_eq!(ended("insufficient_system_resource", Value::Null).stop_reason, "insufficient_system_resource");

        // A stream that breaks off before it says why it stopped is no answer.
        assert!(read(&[delta(json!({"content": "Hel"}))], false).1.is_none());
        // One that stops without the last line, having said why, is.
        let unended = read(&[delta(json!({"content": "Hello."})), json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]})], false);
        assert!(unended.1.unwrap().is_complete());
        // A server that says "stop" of an answer that calls a tool, and gives the call no id.
        let (_, called) = read(
            &[delta(json!({"tool_calls": [{"index": 0, "function": {"name": "list_files", "arguments": "{}"}}]})), json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]})],
            true,
        );
        let called = called.unwrap();
        assert!(called.wants_tools());
        assert_eq!(called.content, [json!({"type": "tool_use", "id": "call_0", "name": "list_files", "input": {}})]);
    }

    #[test]
    fn arguments_that_are_not_json_are_handed_back_and_errors_are_said() {
        let (_, response) = read(
            &[delta(json!({"tool_calls": [{"index": 0, "id": "call_9", "function": {"name": "read_file", "arguments": "{\"path\": \"a.t"}}]})), json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]})],
            true,
        );
        let response = response.unwrap();
        assert_eq!(response.invalid_inputs, [("call_9".to_string(), "{\"path\": \"a.t".to_string())]);
        assert_eq!(response.tool_calls()[0].input, Err("{\"path\": \"a.t".to_string()));

        let mut builder = Builder::default();
        let failed = builder.apply(&json!({"error": {"message": "Insufficient Balance", "type": "unknown_error", "code": "invalid_request_error"}}).to_string());
        assert_eq!(failed, Some(StreamEvent::Failed("API error (unknown_error): Insufficient Balance".into())));
        // Lines that are not JSON, such as a server's keep-alive, are passed over.
        assert_eq!(builder.apply("keep-alive"), None);
    }
}
