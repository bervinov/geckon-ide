//! OpenAI's Responses: the only way its current models call tools. A
//! conversation kept in the shape of Anthropic's Messages is turned into a
//! list of items on the way out, and the events of the answer are turned
//! back into the same blocks.

use serde_json::{Value, json};

use super::chat::{REASONING, blocks_of, data_url, is_reasoning_of, reasoning_block, result_parts, tool_use};
use super::provider::Provider;
use super::{Response, StreamEvent, Usage};

/// The request for the next answer in a conversation.
pub fn body(model: &str, system: &str, tools: &[Value], messages: &[Value]) -> Value {
    let mut input = Vec::new();
    for message in messages {
        match message["role"].as_str() {
            Some("assistant") => assistant_items(message, &mut input),
            _ => user_items(message, &mut input),
        }
    }
    let mut body = json!({
        "model": model,
        "input": input,
        "stream": true,
        // Nothing of the conversation is kept on their side; in exchange the
        // model's reasoning comes back sealed, to be sent with the next request.
        "store": false,
        "include": ["reasoning.encrypted_content"],
    });
    if !system.is_empty() {
        body["instructions"] = json!(system);
    }
    if !tools.is_empty() {
        let functions: Vec<Value> = tools
            .iter()
            // Not strict: the tools' schemas have parameters that may be left out.
            .map(|tool| json!({"type": "function", "name": tool["name"], "description": tool["description"], "parameters": tool["input_schema"], "strict": false}))
            .collect();
        body["tools"] = json!(functions);
    }
    body
}

/// The request for a few words from the small model, at once.
pub fn short_body(model: &str, system: &str, prompt: &str, max_tokens: u32) -> Value {
    json!({
        "model": model,
        "instructions": system,
        "input": [{"role": "user", "content": prompt}],
        "stream": true,
        "store": false,
        "max_output_tokens": max_tokens,
        // A suggestion that comes after a think comes too late.
        "reasoning": {"effort": "none"},
    })
}

/// What the model did in one turn, in the order it did it: its sealed
/// reasoning, its words, its tool calls.
fn assistant_items(message: &Value, input: &mut Vec<Value>) {
    for block in blocks_of(message) {
        match block["type"].as_str() {
            Some(REASONING) if is_reasoning_of(&block, Provider::OpenAi) && block["item"].is_object() => input.push(block["item"].clone()),
            Some("text") => {
                let text = block["text"].as_str().unwrap_or_default();
                if text.is_empty() {
                    continue;
                }
                let mut said = json!({"role": "assistant", "content": text});
                // Whether it was a remark on the way or the answer itself.
                if let Some(phase) = block["phase"].as_str() {
                    said["phase"] = json!(phase);
                }
                input.push(said);
            }
            Some("tool_use") => input.push(json!({"type": "function_call", "call_id": block["id"], "name": block["name"], "arguments": block["input"].to_string()})),
            _ => {}
        }
    }
}

/// What the user's side said in one turn: the answers of the tools, and
/// then the user's own words and pictures.
fn user_items(message: &Value, input: &mut Vec<Value>) {
    let picture = |url: String| json!({"type": "input_image", "image_url": url});
    let mut parts = Vec::new();
    for block in blocks_of(message) {
        match block["type"].as_str() {
            Some("tool_result") => {
                let (text, pictures) = result_parts(&block);
                let output = match pictures.is_empty() {
                    true => json!(if text.is_empty() { "(nothing)".to_string() } else { text }),
                    false => {
                        let words = (!text.is_empty()).then(|| json!({"type": "input_text", "text": text}));
                        json!(words.into_iter().chain(pictures.into_iter().map(picture)).collect::<Vec<_>>())
                    }
                };
                input.push(json!({"type": "function_call_output", "call_id": block["tool_use_id"], "output": output}));
            }
            Some("text") => parts.push(json!({"type": "input_text", "text": block["text"]})),
            Some("image") => parts.extend(data_url(&block).map(picture)),
            _ => {}
        }
    }
    if !parts.is_empty() {
        input.push(json!({"role": "user", "content": parts}));
    }
}

/// Puts the answer together from the events of the stream.
#[derive(Default)]
pub struct Builder {
    content: Vec<Value>,
    invalid_inputs: Vec<(String, String)>,
    called: bool,
    refused: bool,
}

impl Builder {
    /// Takes in the data of one event, and says what the UI should hear of it.
    pub fn apply(&mut self, data: &str) -> Option<StreamEvent> {
        let event: Value = serde_json::from_str(data).ok()?;
        match event["type"].as_str()? {
            "response.output_item.added" => match event["item"]["type"].as_str()? {
                "reasoning" => Some(StreamEvent::Thinking),
                "function_call" => Some(StreamEvent::CallingTool),
                _ => None,
            },
            "response.output_text.delta" => event["delta"].as_str().filter(|text| !text.is_empty()).map(|text| StreamEvent::Text(text.to_string())),
            // Why it will not answer is said to the user like any other words.
            "response.refusal.delta" => {
                self.refused = true;
                event["delta"].as_str().filter(|text| !text.is_empty()).map(|text| StreamEvent::Text(text.to_string()))
            }
            "response.output_item.done" => {
                self.take(&event["item"]);
                None
            }
            "response.completed" => {
                let stop_reason = match () {
                    _ if self.refused => "refusal",
                    _ if self.called => "tool_use",
                    _ => "end_turn",
                };
                Some(self.done(&event["response"], stop_reason))
            }
            "response.incomplete" => {
                let stop_reason = match event["response"]["incomplete_details"]["reason"].as_str() {
                    Some("max_output_tokens") => "max_tokens",
                    Some("content_filter") => "refusal",
                    Some(other) => other,
                    None => "incomplete",
                };
                let stop_reason = stop_reason.to_string();
                Some(self.done(&event["response"], &stop_reason))
            }
            "response.failed" => Some(failed(&event["response"]["error"])),
            // The error is in the event itself, or one level down.
            "error" => Some(failed(if event["error"].is_object() { &event["error"] } else { &event })),
            _ => None,
        }
    }

    /// A stream that ends without having said it is complete is no answer.
    pub fn close(&mut self) -> Option<StreamEvent> {
        None
    }

    /// Takes one finished item of the answer into the conversation's blocks.
    fn take(&mut self, item: &Value) {
        match item["type"].as_str() {
            Some("reasoning") => self.content.push(reasoning_block(Provider::OpenAi, json!({"item": item}))),
            Some("message") => {
                for part in item["content"].as_array().into_iter().flatten() {
                    let text = match part["type"].as_str() {
                        Some("output_text") => part["text"].as_str(),
                        Some("refusal") => {
                            self.refused = true;
                            part["refusal"].as_str()
                        }
                        _ => None,
                    };
                    let Some(text) = text.filter(|text| !text.is_empty()) else {
                        continue;
                    };
                    let mut block = json!({"type": "text", "text": text});
                    if let Some(phase) = item["phase"].as_str() {
                        block["phase"] = json!(phase);
                    }
                    self.content.push(block);
                }
            }
            Some("function_call") => {
                self.called = true;
                let id = item["call_id"].as_str().or(item["id"].as_str()).unwrap_or_default();
                let (name, arguments) = (item["name"].as_str().unwrap_or_default(), item["arguments"].as_str().unwrap_or_default());
                self.content.push(tool_use(id, name, arguments, &mut self.invalid_inputs));
            }
            _ => {}
        }
    }

    fn done(&mut self, response: &Value, stop_reason: &str) -> StreamEvent {
        // A server that sent the items only with the last event.
        if self.content.is_empty() {
            for item in response["output"].as_array().into_iter().flatten() {
                self.take(item);
            }
        }
        let count = |value: &Value| value.as_u64().unwrap_or(0);
        let usage = &response["usage"];
        let cached = count(&usage["input_tokens_details"]["cached_tokens"]);
        let stop_reason = match stop_reason {
            // An answer taken from the last event may turn out to call tools.
            "end_turn" if self.called => "tool_use",
            other => other,
        };
        StreamEvent::Done(Response {
            content: std::mem::take(&mut self.content),
            stop_reason: stop_reason.to_string(),
            invalid_inputs: std::mem::take(&mut self.invalid_inputs),
            usage: Usage { input: count(&usage["input_tokens"]).saturating_sub(cached), cache_read: cached, cache_write: 0, output: count(&usage["output_tokens"]) },
        })
    }
}

fn failed(error: &Value) -> StreamEvent {
    let kind = error["code"].as_str().or(error["type"].as_str()).unwrap_or("error");
    let message = error["message"].as_str().unwrap_or("the stream failed");
    StreamEvent::Failed(format!("API error ({kind}): {message}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::chat::tests::conversation;

    #[test]
    fn a_conversation_is_turned_into_items() {
        let tools = [json!({"name": "read_file", "description": "Reads a file.", "input_schema": {"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}})];
        let body = body("gpt-6.2-astra", "Be brief.", &tools, &conversation());
        assert_eq!((&body["model"], &body["instructions"]), (&json!("gpt-6.2-astra"), &json!("Be brief.")));
        assert_eq!((&body["stream"], &body["store"], &body["include"]), (&json!(true), &json!(false), &json!(["reasoning.encrypted_content"])));
        assert_eq!(body["tools"], json!([{"type": "function", "name": "read_file", "description": "Reads a file.", "strict": false,
            "parameters": {"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}}]));
        let picture = json!({"type": "input_image", "image_url": "data:image/png;base64,AAAA"});
        assert_eq!(body["input"], json!([
            {"role": "user", "content": [{"type": "input_text", "text": "<workspace>\nOpen folder: demo\n</workspace>"}, {"type": "input_text", "text": "What is in a.txt?"}, picture]},
            // Its own sealed reasoning goes back as it came; Claude's and DeepSeek's do not.
            {"type": "reasoning", "id": "rs_1", "summary": [], "encrypted_content": "sealed"},
            {"role": "assistant", "content": "Let me look."},
            {"type": "function_call", "call_id": "call_1", "name": "read_file", "arguments": "{\"path\":\"a.txt\"}"},
            {"type": "function_call", "call_id": "call_2", "name": "list_files", "arguments": "{}"},
            {"type": "function_call_output", "call_id": "call_1", "output": "one\ntwo\n"},
            {"type": "function_call_output", "call_id": "call_2", "output": [{"type": "input_text", "text": "a.txt"}, picture]},
            {"role": "assistant", "content": "It holds two lines."},
            {"role": "user", "content": [{"type": "input_text", "text": "Thanks."}]},
        ]));

        let bare = super::body("gpt-6-luna", "", &[], &[]);
        assert!(bare.get("tools").is_none() && bare.get("instructions").is_none());
        let short = short_body("gpt-6-luna", "Go on.", "fn ma", 256);
        assert_eq!((&short["max_output_tokens"], &short["reasoning"], &short["store"]), (&json!(256), &json!({"effort": "none"}), &json!(false)));
    }

    fn read(events: &[Value]) -> (Vec<StreamEvent>, Option<Response>) {
        let mut builder = Builder::default();
        let mut heard = Vec::new();
        for event in events {
            match builder.apply(&event.to_string()) {
                Some(StreamEvent::Done(response)) => return (heard, Some(response)),
                Some(event) => heard.push(event),
                None => {}
            }
        }
        assert!(builder.close().is_none());
        (heard, None)
    }

    #[test]
    fn an_answer_with_reasoning_and_tool_calls_is_read_from_its_events() {
        let reasoning = json!({"type": "reasoning", "id": "rs_1", "summary": [], "encrypted_content": "sealed"});
        let said = json!({"type": "message", "id": "msg_1", "role": "assistant", "phase": "commentary", "status": "completed",
            "content": [{"type": "output_text", "text": "Let me look.", "annotations": []}]});
        let call = json!({"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "read_file", "arguments": "{\"path\":\"a.txt\"}", "status": "completed"});
        let (heard, response) = read(&[
            json!({"type": "response.created", "response": {"id": "resp_1"}}),
            json!({"type": "response.output_item.added", "output_index": 0, "item": {"type": "reasoning", "id": "rs_1", "summary": []}}),
            json!({"type": "response.output_item.done", "output_index": 0, "item": reasoning}),
            json!({"type": "response.output_item.added", "output_index": 1, "item": {"type": "message", "id": "msg_1", "role": "assistant", "content": []}}),
            json!({"type": "response.output_text.delta", "output_index": 1, "delta": "Let me "}),
            json!({"type": "response.output_text.delta", "output_index": 1, "delta": "look."}),
            json!({"type": "response.output_item.done", "output_index": 1, "item": said}),
            json!({"type": "response.output_item.added", "output_index": 2, "item": {"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "read_file", "arguments": ""}}),
            json!({"type": "response.function_call_arguments.delta", "output_index": 2, "delta": "{\"path\":"}),
            json!({"type": "response.function_call_arguments.done", "output_index": 2, "arguments": "{\"path\":\"a.txt\"}"}),
            json!({"type": "response.output_item.done", "output_index": 2, "item": call}),
            json!({"type": "response.completed", "response": {"id": "resp_1", "status": "completed",
                "usage": {"input_tokens": 1200, "input_tokens_details": {"cached_tokens": 1000}, "output_tokens": 80}}}),
        ]);
        assert_eq!(heard, [StreamEvent::Thinking, StreamEvent::Text("Let me ".into()), StreamEvent::Text("look.".into()), StreamEvent::CallingTool]);
        let response = response.unwrap();
        assert!(response.wants_tools());
        assert_eq!(response.content, [
            json!({"type": "reasoning", "of": "openai", "item": reasoning}),
            json!({"type": "text", "text": "Let me look.", "phase": "commentary"}),
            json!({"type": "tool_use", "id": "call_1", "name": "read_file", "input": {"path": "a.txt"}}),
        ]);
        assert_eq!(response.usage, Usage { input: 200, cache_read: 1000, cache_write: 0, output: 80 });
        // What comes back is what goes out again: sealed reasoning, the phase, the call.
        let again = body("gpt-6.2-astra", "", &[], &[json!({"role": "assistant", "content": response.replay_content()})]);
        assert_eq!(again["input"], json!([
            reasoning,
            {"role": "assistant", "content": "Let me look.", "phase": "commentary"},
            {"type": "function_call", "call_id": "call_1", "name": "read_file", "arguments": "{\"path\":\"a.txt\"}"},
        ]));
    }

    #[test]
    fn how_an_answer_ended_is_said_in_the_panels_words() {
        let said = |text: &str| json!({"type": "response.output_item.done", "item": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": text}]}});
        let plain = read(&[said("Hello."), json!({"type": "response.completed", "response": {"usage": {"input_tokens": 50, "output_tokens": 3}}})]).1.unwrap();
        assert!(plain.is_complete());
        assert_eq!(plain.content, [json!({"type": "text", "text": "Hello."})]);
        assert_eq!(plain.usage, Usage { input: 50, cache_read: 0, cache_write: 0, output: 3 });

        let cut = |reason: &str| read(&[said("Hel"), json!({"type": "response.incomplete", "response": {"incomplete_details": {"reason": reason}}})]).1.unwrap().stop_reason;
        assert_eq!(cut("max_output_tokens"), "max_tokens");
        assert_eq!(cut("content_filter"), "refusal");

        let refused = read(&[
            json!({"type": "response.refusal.delta", "delta": "I can't help with that."}),
            json!({"type": "response.output_item.done", "item": {"type": "message", "role": "assistant", "content": [{"type": "refusal", "refusal": "I can't help with that."}]}}),
            json!({"type": "response.completed", "response": {}}),
        ]);
        assert_eq!(refused.0, [StreamEvent::Text("I can't help with that.".into())]);
        assert_eq!(refused.1.unwrap().stop_reason, "refusal");

        // The items may come only with the last event.
        let late = read(&[json!({"type": "response.completed", "response": {"output": [
            {"type": "function_call", "call_id": "call_7", "name": "list_files", "arguments": ""},
        ]}})]);
        let late = late.1.unwrap();
        assert!(late.wants_tools());
        assert_eq!(late.content, [json!({"type": "tool_use", "id": "call_7", "name": "list_files", "input": {}})]);

        // A stream that breaks off is no answer.
        assert!(read(&[said("Hel")]).1.is_none());
    }

    #[test]
    fn failures_and_arguments_that_are_not_json_are_said() {
        let failed = |event: Value| Builder::default().apply(&event.to_string());
        assert_eq!(
            failed(json!({"type": "response.failed", "response": {"error": {"code": "server_error", "message": "Something went wrong."}}})),
            Some(StreamEvent::Failed("API error (server_error): Something went wrong.".into()))
        );
        assert_eq!(
            failed(json!({"type": "error", "code": "rate_limit_exceeded", "message": "Slow down."})),
            Some(StreamEvent::Failed("API error (rate_limit_exceeded): Slow down.".into()))
        );
        assert_eq!(
            failed(json!({"type": "error", "error": {"type": "invalid_request_error", "message": "No such model."}})),
            Some(StreamEvent::Failed("API error (invalid_request_error): No such model.".into()))
        );
        let (_, response) = read(&[
            json!({"type": "response.output_item.done", "item": {"type": "function_call", "call_id": "call_9", "name": "read_file", "arguments": "{\"path\": \"a.t"}}),
            json!({"type": "response.completed", "response": {}}),
        ]);
        assert_eq!(response.unwrap().tool_calls()[0].input, Err("{\"path\": \"a.t".to_string()));
    }
}
