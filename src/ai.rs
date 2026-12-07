//! The client of the model: one streaming request per chat turn, to
//! Anthropic, OpenAI or DeepSeek.
//!
//! The conversation is kept in the shape of Anthropic's Messages whoever
//! the model belongs to; for the others it is turned into their shape on
//! the way out and their answer is turned back (`chat`, `responses`).
//!
//! The request runs on its own thread with a blocking HTTP client and reports
//! progress over a channel, so the UI thread never waits on the network.
//! Dropping the receiver cancels the request.

mod chat;
pub mod provider;
mod responses;

use std::io::{BufRead, BufReader};
use std::sync::RwLock;
use std::thread;
use std::time::Duration;

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use serde_json::{Value, json};

pub use provider::{KNOWN_MODELS, Provider, Wire};

/// The model used unless the settings name another.
pub const MODEL: &str = "claude-opus-5-5";

/// The model chosen in the settings, if one was.
static CHOSEN_MODEL: RwLock<Option<String>> = RwLock::new(None);

/// Makes `model` the one conversations are held with from now on.
pub fn set_model(model: &str) {
    if let Ok(mut chosen) = CHOSEN_MODEL.write() {
        *chosen = Some(model.to_string());
    }
}

/// The model conversations are held with.
pub fn model() -> String {
    let chosen = CHOSEN_MODEL.read().ok().and_then(|chosen| chosen.clone());
    chosen.unwrap_or_else(|| MODEL.to_string())
}

/// Whose model conversations are held with: the provider the settings
/// name, or else the one the model's name says.
pub fn provider() -> Provider {
    Provider::for_model(&model())
}

/// Whether a declined request can be re-run on another model by the API.
/// The Haiku models have no such fallback, and reject the field.
fn has_fallback(model: &str) -> bool {
    !model.starts_with("claude-haiku")
}

const API_VERSION: &str = "2026-10-21";
/// Lets the API re-run a request that a safety classifier declined on another model.
const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";
/// Required when authenticating with an OAuth token instead of an API key.
const OAUTH_BETA: &str = "oauth-2025-04-20";
const MAX_TOKENS: u32 = 64_000;
/// A suggestion is one line; this is room to spare.
const COMPLETION_MAX_TOKENS: u32 = 256;
const MAX_RETRIES: u32 = 2;

/// How the request authenticates. Deliberately not `Debug`: it holds a secret.
#[derive(Clone)]
enum Credentials {
    ApiKey(String),
    AuthToken(String),
}

impl Credentials {
    /// The provider's key in the environment. For Anthropic
    /// `ANTHROPIC_API_KEY` wins over `ANTHROPIC_AUTH_TOKEN`, as in the
    /// official SDKs; the others have keys only.
    fn from_env(provider: Provider) -> Option<Self> {
        let read = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        let token = || read("ANTHROPIC_AUTH_TOKEN").filter(|_| provider == Provider::Anthropic);
        read(provider.key_variable()).map(Self::ApiKey).or_else(|| token().map(Self::AuthToken))
    }
}

/// Progress of one request, in the order it happens.
#[derive(Debug, PartialEq)]
pub enum StreamEvent {
    /// The model started reasoning; no visible text arrives until it finishes.
    Thinking,
    /// The model started writing a tool call.
    CallingTool,
    /// The next piece of the visible answer.
    Text(String),
    /// The response is complete. Always the last event of a successful request.
    Done(Response),
    /// The request failed. Always the last event of a failed request.
    Failed(String),
}

/// The tokens one request was charged for, as the API counted them.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Usage {
    /// Tokens of the request that were neither read from the cache nor
    /// written to it.
    pub input: u64,
    /// Tokens of the request read from the cache, at a fraction of the price.
    pub cache_read: u64,
    /// Tokens of the request written to the cache for later requests.
    pub cache_write: u64,
    pub output: u64,
}

impl Usage {
    /// How much the model had before it when it answered: the whole
    /// request, however it was charged.
    pub fn context(&self) -> u64 {
        self.input + self.cache_read + self.cache_write
    }

    /// Takes in the counts an event of the stream carries. Each count
    /// there is a running total, so the latest one stands.
    fn take(&mut self, usage: &Value) {
        let count = |key: &str, into: &mut u64| {
            if let Some(count) = usage[key].as_u64() {
                *into = count;
            }
        };
        count("input_tokens", &mut self.input);
        count("cache_read_input_tokens", &mut self.cache_read);
        count("cache_creation_input_tokens", &mut self.cache_write);
        count("output_tokens", &mut self.output);
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct Response {
    /// The content blocks exactly as the API produced them.
    pub content: Vec<Value>,
    pub stop_reason: String,
    /// Raw input of tool calls whose JSON did not parse, by tool call id.
    /// Their blocks in `content` carry an empty input.
    pub invalid_inputs: Vec<(String, String)>,
    /// What the request cost in tokens; all zero if the API did not say.
    pub usage: Usage,
}

/// One tool call the model made.
#[derive(Debug, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// The parsed input object, or the raw text if it was not valid JSON.
    pub input: Result<Value, String>,
}

impl Response {
    /// True if the model finished its answer rather than being cut off or declining.
    pub fn is_complete(&self) -> bool {
        self.stop_reason == "end_turn"
    }

    /// True if the model is waiting for the results of its tool calls.
    pub fn wants_tools(&self) -> bool {
        self.stop_reason == "tool_use"
    }

    pub fn tool_calls(&self) -> Vec<ToolCall> {
        self.content
            .iter()
            .filter(|block| block["type"] == "tool_use")
            .map(|block| {
                let id = block["id"].as_str().unwrap_or_default().to_string();
                let invalid = self.invalid_inputs.iter().find(|(call, _)| *call == id);
                ToolCall {
                    name: block["name"].as_str().unwrap_or_default().to_string(),
                    input: match invalid {
                        Some((_, raw)) => Err(raw.clone()),
                        None => Ok(block["input"].clone()),
                    },
                    id,
                }
            })
            .collect()
    }

    /// The content to send back as this assistant turn in later requests.
    ///
    /// Blocks are replayed unchanged, thinking included: the API ties each
    /// thinking block to the conversation that produced it. Two exceptions:
    /// empty text blocks are rejected by the API, and after a fallback to
    /// another model the thinking before the last `fallback` block must go.
    pub fn replay_content(&self) -> Vec<Value> {
        let block_type = |block: &Value| block["type"].as_str().unwrap_or_default().to_string();
        let last_fallback = self
            .content
            .iter()
            .rposition(|block| block_type(block) == "fallback");
        self.content
            .iter()
            .enumerate()
            .filter(|(index, block)| {
                let kind = block_type(block);
                let before_fallback = last_fallback.is_some_and(|fallback| *index < fallback);
                let stale_thinking =
                    before_fallback && (kind == "thinking" || kind == "redacted_thinking");
                let empty_text = kind == "text" && block["text"].as_str().unwrap_or("").is_empty();
                !stale_thinking && !empty_text
            })
            .map(|(_, block)| block.clone())
            .collect()
    }
}

pub struct Client {
    provider: Provider,
    base_url: String,
    credentials: Credentials,
    /// Wait before the first retry; doubles on each further one.
    retry_delay: Duration,
}

impl Client {
    /// A client for the provider of the model in force, with its
    /// credentials from the environment or, failing that, its API key
    /// stored in the Keychain. `None` if there are neither.
    pub fn connect() -> Option<Self> {
        let provider = provider();
        Some(Self {
            provider,
            base_url: provider.address(),
            credentials: Credentials::from_env(provider)
                .or_else(|| crate::keychain::api_key(provider).map(Credentials::ApiKey))?,
            retry_delay: Duration::from_secs(1),
        })
    }

    /// Sends the conversation and streams the answer. `messages` are Messages
    /// API message objects, oldest first, ending with the user's new turn or
    /// with tool results. `tools` are tool definitions the model may call.
    pub fn stream(
        &self,
        system: &str,
        tools: &[Value],
        messages: &[Value],
    ) -> UnboundedReceiver<StreamEvent> {
        let model = model();
        self.start(match self.provider.wire() {
            Wire::Messages => {
                // Tool inputs stream as they are written only against the real
                // API: a proxy behind a custom base URL may reject the field.
                let eager_tool_input = self.base_url == self.provider.usual_address();
                request_body(system, tools, messages, eager_tool_input)
            }
            Wire::ChatCompletions => chat::body(&model, system, tools, messages),
            Wire::Responses => responses::body(&model, system, tools, messages),
        })
    }

    /// Asks the small model for a short completion of `prompt`. It answers
    /// at once, without reasoning first: a suggestion that comes late is of
    /// no use.
    pub fn complete(&self, system: &str, prompt: &str) -> UnboundedReceiver<StreamEvent> {
        let model = self.provider.small_model();
        self.start(match self.provider.wire() {
            Wire::Messages => json!({
                "model": model,
                "max_tokens": COMPLETION_MAX_TOKENS,
                "stream": true,
                "thinking": {"type": "disabled"},
                "output_config": {"effort": "low"},
                "system": system,
                "messages": [{"role": "user", "content": prompt}],
            }),
            Wire::ChatCompletions => chat::short_body(model, system, prompt, COMPLETION_MAX_TOKENS),
            Wire::Responses => responses::short_body(model, system, prompt, COMPLETION_MAX_TOKENS),
        })
    }

    /// Sends a request body on a thread of its own and streams the answer.
    fn start(&self, body: Value) -> UnboundedReceiver<StreamEvent> {
        let (sender, receiver) = unbounded();
        let request = Request {
            provider: self.provider,
            url: format!("{}{}", self.base_url, self.provider.path()),
            credentials: self.credentials.clone(),
            retry_delay: self.retry_delay,
            body: body.to_string(),
        };
        let spawned = thread::Builder::new()
            .name("geckon-ai".into())
            .spawn({
                let sender = sender.clone();
                move || request.run(&sender)
            });
        if let Err(error) = spawned {
            sender
                .unbounded_send(StreamEvent::Failed(format!(
                    "Could not start the request thread: {error}"
                )))
                .ok();
        }
        receiver
    }
}

fn request_body(system: &str, tools: &[Value], messages: &[Value], eager_tool_input: bool) -> Value {
    let tools: Vec<Value> = tools
        .iter()
        .cloned()
        .map(|mut tool| {
            if eager_tool_input {
                // Without this the API holds back each tool parameter until it is
                // complete, which is a long silence for a large edit. In exchange
                // the input arrives unvalidated; `ResponseBuilder` parses it strictly.
                tool["eager_input_streaming"] = json!(true);
            }
            tool
        })
        .collect();
    let model = model();
    let mut body = json!({
        "model": model,
        "max_tokens": MAX_TOKENS,
        "stream": true,
        "thinking": {"type": "adaptive"},
        // Set explicitly: the default effort differs from model to model.
        "output_config": {"effort": "medium"},
        // Caches the conversation so far; each turn only pays for what is new.
        "cache_control": {"type": "ephemeral"},
        "system": system,
        "messages": own_blocks(messages),
    });
    if has_fallback(&model) {
        body["fallbacks"] = json!("default");
    }
    // A request that offers no tools leaves the field out altogether.
    if !tools.is_empty() {
        body["tools"] = json!(tools);
    }
    body
}

/// The conversation with only what Claude can be sent: the reasoning of
/// another provider's model, kept in case the conversation goes back to
/// it, is left out, and so is a turn that held nothing else.
fn own_blocks(messages: &[Value]) -> Vec<Value> {
    let foreign = |block: &Value| block["type"] == chat::REASONING;
    let mut own = Vec::new();
    for message in messages {
        let Some(blocks) = message["content"].as_array().filter(|blocks| blocks.iter().any(|block| foreign(block) || block.get("phase").is_some())) else {
            own.push(message.clone());
            continue;
        };
        let kept: Vec<Value> = blocks
            .iter()
            .filter(|block| !foreign(block))
            .cloned()
            .map(|mut block| {
                // OpenAI's note of whether words were a remark or the answer.
                if let Some(fields) = block.as_object_mut() {
                    fields.remove("phase");
                }
                block
            })
            .collect();
        if !kept.is_empty() {
            let mut message = message.clone();
            message["content"] = json!(kept);
            own.push(message);
        }
    }
    own
}

struct Request {
    provider: Provider,
    url: String,
    credentials: Credentials,
    retry_delay: Duration,
    body: String,
}

impl Request {
    fn run(self, sender: &UnboundedSender<StreamEvent>) {
        let config = ureq::Agent::config_builder()
            // Error responses carry a JSON body worth reading, so handle the status here.
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(30)))
            // The first byte can take minutes on a hard question; the body has no
            // deadline at all because a long answer streams for as long as it needs.
            .timeout_recv_response(Some(Duration::from_secs(600)))
            .build();
        let agent = ureq::Agent::new_with_config(config);

        let mut attempt = 0;
        let response = loop {
            if sender.is_closed() {
                return;
            }
            let failure = match self.send(&agent) {
                Ok(response) if response.status().is_success() => break response,
                Ok(mut response) => {
                    let status = response.status().as_u16();
                    let header = |name: &str| {
                        response
                            .headers()
                            .get(name)
                            .and_then(|value| value.to_str().ok())
                            .map(str::to_string)
                    };
                    let retryable = matches!(status, 408 | 409 | 429 | 500..)
                        && header("x-should-retry").as_deref() != Some("false");
                    let retry_after = header("retry-after")
                        .and_then(|seconds| seconds.parse::<f64>().ok())
                        .map(Duration::from_secs_f64);
                    let body = response.body_mut().read_to_string().unwrap_or_default();
                    Failure {
                        message: describe_http_error(status, &body),
                        retryable,
                        retry_after,
                    }
                }
                Err(error) => Failure {
                    message: format!("Could not reach the API: {error}"),
                    retryable: true,
                    retry_after: None,
                },
            };
            if !failure.retryable || attempt == MAX_RETRIES {
                sender
                    .unbounded_send(StreamEvent::Failed(failure.message))
                    .ok();
                return;
            }
            let backoff = self.retry_delay * 2u32.pow(attempt);
            // Never wait longer than a minute on the server's say-so.
            thread::sleep(
                failure
                    .retry_after
                    .unwrap_or(backoff)
                    .min(Duration::from_secs(60)),
            );
            attempt += 1;
        };

        let reader = BufReader::new(response.into_body().into_reader());
        read_stream(reader, self.provider.wire(), |event| sender.unbounded_send(event).is_ok());
    }

    fn send(&self, agent: &ureq::Agent) -> Result<ureq::http::Response<ureq::Body>, ureq::Error> {
        let request = agent.post(&self.url).header("content-type", "application/json");
        let key = match (self.provider, &self.credentials) {
            (Provider::Anthropic, _) => None,
            (_, Credentials::ApiKey(key) | Credentials::AuthToken(key)) => Some(key),
        };
        // The others take the key as a bearer token, and nothing else.
        if let Some(key) = key {
            return request.header("authorization", format!("Bearer {key}")).send(self.body.as_str());
        }
        let request = request.header("anthropic-version", API_VERSION);
        // Each beta feature in use has to be announced.
        let mut betas = Vec::new();
        if self.body.contains("\"fallbacks\"") {
            betas.push(FALLBACK_BETA);
        }
        let mut request = match &self.credentials {
            Credentials::ApiKey(key) => request.header("x-api-key", key),
            Credentials::AuthToken(token) => {
                betas.push(OAUTH_BETA);
                request.header("authorization", format!("Bearer {token}"))
            }
        };
        if !betas.is_empty() {
            request = request.header("anthropic-beta", betas.join(","));
        }
        request.send(self.body.as_str())
    }
}

struct Failure {
    message: String,
    retryable: bool,
    retry_after: Option<Duration>,
}

/// A one-line description of an error response, from its JSON body when it has one.
fn describe_http_error(status: u16, body: &str) -> String {
    let error = serde_json::from_str::<Value>(body)
        .ok()
        .map(|body| body["error"].clone())
        .unwrap_or_default();
    // Anthropic names the kind of error in `type`; some others only in `code`.
    let kind = error["type"].as_str().or(error["code"].as_str()).filter(|kind| !kind.is_empty());
    match (kind, error["message"].as_str()) {
        (Some(kind), Some(message)) => format!("API error {status} ({kind}): {message}"),
        (None, Some(message)) => format!("API error {status}: {message}"),
        _ => format!("API error {status}"),
    }
}

/// Puts the answer together from the events of the stream, in whichever
/// of the three shapes it comes.
enum Builder {
    Messages(ResponseBuilder),
    Chat(chat::Builder),
    Responses(responses::Builder),
}

impl Builder {
    fn of(wire: Wire) -> Self {
        match wire {
            Wire::Messages => Self::Messages(ResponseBuilder::default()),
            Wire::ChatCompletions => Self::Chat(chat::Builder::default()),
            Wire::Responses => Self::Responses(responses::Builder::default()),
        }
    }

    /// Takes in the data of one event and returns what the UI should hear
    /// about it, if anything.
    fn apply(&mut self, data: &str) -> Option<StreamEvent> {
        match self {
            Self::Messages(builder) => builder.apply(&serde_json::from_str::<Value>(data).ok()?),
            Self::Chat(builder) => builder.apply(data),
            Self::Responses(builder) => builder.apply(data),
        }
    }

    /// The answer, if the stream ended having said all of one without an
    /// event that says so.
    fn close(&mut self) -> Option<StreamEvent> {
        match self {
            Self::Messages(_) => None,
            Self::Chat(builder) => builder.close(),
            Self::Responses(builder) => builder.close(),
        }
    }
}

/// Reads server-sent events until the response ends. `emit` returns false
/// once nobody is listening, which stops the read.
fn read_stream(reader: impl BufRead, wire: Wire, mut emit: impl FnMut(StreamEvent) -> bool) {
    let mut builder = Builder::of(wire);
    let mut data = String::new();
    for line in reader.lines() {
        let line = match line {
            Ok(line) => line,
            Err(error) => {
                emit(StreamEvent::Failed(format!(
                    "The connection was lost: {error}"
                )));
                return;
            }
        };
        if let Some(rest) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(rest.trim_start());
            continue;
        }
        // An empty line ends an event; `event:` lines repeat the JSON's own `type`.
        if !line.is_empty() || data.is_empty() {
            continue;
        }
        let update = builder.apply(&data);
        data.clear();
        if let Some(update) = update {
            let last = matches!(update, StreamEvent::Done(_) | StreamEvent::Failed(_));
            if !emit(update) || last {
                return;
            }
        }
    }
    // An event the stream ended in the middle of may still be the last one.
    let unfinished = Some(data).filter(|data| !data.is_empty()).and_then(|data| builder.apply(&data));
    let ended = match unfinished {
        Some(update) if matches!(update, StreamEvent::Done(_) | StreamEvent::Failed(_)) => Some(update),
        _ => builder.close(),
    };
    emit(ended.unwrap_or_else(|| StreamEvent::Failed("The connection closed before the response finished.".into())));
}

/// Rebuilds the response's content blocks from stream events.
#[derive(Default)]
struct ResponseBuilder {
    content: Vec<Value>,
    /// Tool input JSON received so far, by content block index.
    tool_inputs: Vec<String>,
    invalid_inputs: Vec<(String, String)>,
    stop_reason: String,
    usage: Usage,
}

impl ResponseBuilder {
    /// Applies one event and returns what the UI should hear about it, if anything.
    fn apply(&mut self, event: &Value) -> Option<StreamEvent> {
        match event["type"].as_str()? {
            "message_start" => {
                self.usage.take(&event["message"]["usage"]);
                None
            }
            "content_block_start" => {
                let index = event["index"].as_u64()? as usize;
                let block = event["content_block"].clone();
                if self.content.len() <= index {
                    self.content.resize(index + 1, Value::Null);
                    self.tool_inputs.resize(index + 1, String::new());
                }
                let update = match block["type"].as_str() {
                    Some("thinking") => Some(StreamEvent::Thinking),
                    Some("tool_use") => Some(StreamEvent::CallingTool),
                    Some("text") => block["text"]
                        .as_str()
                        .filter(|text| !text.is_empty())
                        .map(|text| StreamEvent::Text(text.to_string())),
                    _ => None,
                };
                self.content[index] = block;
                update
            }
            "content_block_delta" => {
                let index = event["index"].as_u64()? as usize;
                let block = self.content.get_mut(index)?;
                let delta = &event["delta"];
                match delta["type"].as_str()? {
                    "text_delta" => {
                        let text = delta["text"].as_str()?;
                        append(&mut block["text"], text);
                        Some(StreamEvent::Text(text.to_string()))
                    }
                    "thinking_delta" => {
                        append(&mut block["thinking"], delta["thinking"].as_str()?);
                        None
                    }
                    "signature_delta" => {
                        block["signature"] = delta["signature"].clone();
                        None
                    }
                    "input_json_delta" => {
                        self.tool_inputs[index].push_str(delta["partial_json"].as_str()?);
                        None
                    }
                    _ => None,
                }
            }
            "content_block_stop" => {
                let index = event["index"].as_u64()? as usize;
                let block = self.content.get_mut(index)?;
                let raw = std::mem::take(self.tool_inputs.get_mut(index)?);
                // A call with no parameters sends no input fragments at all.
                if block["type"] == "tool_use" && !raw.is_empty() {
                    match serde_json::from_str::<Value>(&raw) {
                        Ok(input) if input.is_object() => block["input"] = input,
                        _ => {
                            let id = block["id"].as_str().unwrap_or_default().to_string();
                            self.invalid_inputs.push((id, raw));
                        }
                    }
                }
                None
            }
            "message_delta" => {
                if let Some(stop_reason) = event["delta"]["stop_reason"].as_str() {
                    self.stop_reason = stop_reason.to_string();
                }
                self.usage.take(&event["usage"]);
                None
            }
            "message_stop" => Some(StreamEvent::Done(Response {
                content: std::mem::take(&mut self.content),
                stop_reason: std::mem::take(&mut self.stop_reason),
                invalid_inputs: std::mem::take(&mut self.invalid_inputs),
                usage: std::mem::take(&mut self.usage),
            })),
            "error" => {
                let error = &event["error"];
                let kind = error["type"].as_str().unwrap_or("error");
                let message = error["message"].as_str().unwrap_or("the stream failed");
                Some(StreamEvent::Failed(format!("API error ({kind}): {message}")))
            }
            _ => None,
        }
    }
}

/// Appends to a JSON string field, creating it if the block arrived without one.
fn append(field: &mut Value, text: &str) {
    match field {
        Value::String(existing) => existing.push_str(text),
        other => *other = Value::String(text.to_string()),
    }
}

/// A local stand-in for the API, for tests that need real HTTP.
#[cfg(test)]
pub mod testing {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;
    use std::time::Duration;

    use super::{Client, Credentials, Provider};

    /// Serves canned HTTP responses on a local port, one per connection, and
    /// returns the requests it received.
    pub fn serve(responses: Vec<String>) -> (String, thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let mut requests = Vec::new();
            for response in responses {
                let (mut socket, _) = listener.accept().unwrap();
                let mut request = Vec::new();
                let mut chunk = [0u8; 4096];
                // Read the headers, then the body they announce.
                let body_start = loop {
                    let read = socket.read(&mut chunk).unwrap();
                    request.extend_from_slice(&chunk[..read]);
                    if let Some(end) = request.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
                        break end + 4;
                    }
                };
                let headers = String::from_utf8_lossy(&request[..body_start]).to_lowercase();
                let length: usize = headers
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length:"))
                    .map(|value| value.trim().parse().unwrap())
                    .unwrap();
                while request.len() < body_start + length {
                    let read = socket.read(&mut chunk).unwrap();
                    request.extend_from_slice(&chunk[..read]);
                }
                socket.write_all(response.as_bytes()).unwrap();
                requests.push(String::from_utf8(request).unwrap());
            }
            requests
        });
        (url, server)
    }

    pub fn http_response(status: &str, content_type: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    /// A streamed response in which the model says `text` and ends its turn.
    pub fn text_response(text: &str) -> String {
        let events = [
            serde_json::json!({"type": "content_block_start", "index": 0, "content_block":
                {"type": "text", "text": ""}}),
            serde_json::json!({"type": "content_block_delta", "index": 0, "delta":
                {"type": "text_delta", "text": text}}),
            serde_json::json!({"type": "content_block_stop", "index": 0}),
            serde_json::json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}}),
            serde_json::json!({"type": "message_stop"}),
        ];
        let body: String = events.iter().map(|event| format!("data: {event}\n\n")).collect();
        http_response("200 OK", "text/event-stream", &body)
    }

    /// A streamed response in which the model calls the tool `name` once.
    pub fn tool_response(id: &str, name: &str, input: serde_json::Value) -> String {
        let events = [
            serde_json::json!({"type": "content_block_start", "index": 0, "content_block":
                {"type": "tool_use", "id": id, "name": name, "input": {}}}),
            serde_json::json!({"type": "content_block_delta", "index": 0, "delta":
                {"type": "input_json_delta", "partial_json": input.to_string()}}),
            serde_json::json!({"type": "content_block_stop", "index": 0}),
            serde_json::json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}}),
            serde_json::json!({"type": "message_stop"}),
        ];
        let body: String = events.iter().map(|event| format!("data: {event}\n\n")).collect();
        http_response("200 OK", "text/event-stream", &body)
    }

    fn sse(events: &[serde_json::Value], ends: &str) -> String {
        let body: String = events.iter().map(|event| format!("data: {event}\n\n")).collect();
        http_response("200 OK", "text/event-stream", &format!("{body}{ends}"))
    }

    /// As `text_response`, from a server that speaks Chat Completions.
    pub fn chat_text_response(text: &str) -> String {
        let events = [
            serde_json::json!({"choices": [{"index": 0, "delta": {"role": "assistant", "content": text}, "finish_reason": null}]}),
            serde_json::json!({"choices": [{"index": 0, "delta": {"content": ""}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 100, "completion_tokens": 5, "prompt_cache_hit_tokens": 60}}),
        ];
        sse(&events, "data: [DONE]\n\n")
    }

    /// As `tool_response`, from a server that speaks Chat Completions; the
    /// model reasons first, as DeepSeek's do.
    pub fn chat_tool_response(id: &str, name: &str, input: serde_json::Value) -> String {
        let call = |function: serde_json::Value| serde_json::json!({"choices": [{"index": 0, "delta": {"tool_calls": [function]}, "finish_reason": null}]});
        let events = [
            serde_json::json!({"choices": [{"index": 0, "delta": {"role": "assistant", "content": null, "reasoning_content": "It needs "}, "finish_reason": null}]}),
            serde_json::json!({"choices": [{"index": 0, "delta": {"reasoning_content": "a tool."}, "finish_reason": null}]}),
            call(serde_json::json!({"index": 0, "id": id, "type": "function", "function": {"name": name, "arguments": ""}})),
            call(serde_json::json!({"index": 0, "function": {"arguments": input.to_string()}})),
            serde_json::json!({"choices": [{"index": 0, "delta": {"content": ""}, "finish_reason": "tool_calls"}],
                "usage": {"prompt_tokens": 100, "completion_tokens": 20}}),
        ];
        sse(&events, "data: [DONE]\n\n")
    }

    /// As `text_response`, from a server that speaks Responses.
    pub fn responses_text_response(text: &str) -> String {
        let said = serde_json::json!({"type": "message", "id": "msg_1", "role": "assistant", "content": [{"type": "output_text", "text": text}]});
        let events = [
            serde_json::json!({"type": "response.created", "response": {"id": "resp_1"}}),
            serde_json::json!({"type": "response.output_text.delta", "output_index": 0, "delta": text}),
            serde_json::json!({"type": "response.output_item.done", "output_index": 0, "item": said}),
            serde_json::json!({"type": "response.completed", "response": {"id": "resp_1",
                "usage": {"input_tokens": 100, "input_tokens_details": {"cached_tokens": 60}, "output_tokens": 5}}}),
        ];
        sse(&events, "")
    }

    /// As `tool_response`, from a server that speaks Responses; the model
    /// reasons first and hands its reasoning over sealed.
    pub fn responses_tool_response(id: &str, name: &str, input: serde_json::Value) -> String {
        let reasoning = serde_json::json!({"type": "reasoning", "id": "rs_1", "summary": [], "encrypted_content": "sealed"});
        let call = serde_json::json!({"type": "function_call", "id": "fc_1", "call_id": id, "name": name, "arguments": input.to_string()});
        let events = [
            serde_json::json!({"type": "response.output_item.added", "output_index": 0, "item": {"type": "reasoning", "id": "rs_1", "summary": []}}),
            serde_json::json!({"type": "response.output_item.done", "output_index": 0, "item": reasoning}),
            serde_json::json!({"type": "response.output_item.added", "output_index": 1, "item": {"type": "function_call", "call_id": id, "name": name, "arguments": ""}}),
            serde_json::json!({"type": "response.function_call_arguments.delta", "output_index": 1, "delta": input.to_string()}),
            serde_json::json!({"type": "response.output_item.done", "output_index": 1, "item": call}),
            serde_json::json!({"type": "response.completed", "response": {"id": "resp_1", "usage": {"input_tokens": 100, "output_tokens": 20}}}),
        ];
        sse(&events, "")
    }

    pub fn test_client(base_url: String) -> Client {
        test_client_of(Provider::Anthropic, base_url)
    }

    /// A client that speaks to the stand-in as it would to `provider`.
    pub fn test_client_of(provider: Provider, base_url: String) -> Client {
        Client {
            provider,
            base_url,
            credentials: Credentials::ApiKey("test-key".into()),
            retry_delay: Duration::from_millis(10),
        }
    }
}

#[cfg(test)]
mod tests {
    use futures::StreamExt;

    use super::testing::{chat_text_response, chat_tool_response, http_response, responses_text_response, responses_tool_response, serve, test_client, test_client_of};
    use super::*;

    const ANSWER: &str = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"model\":\"claude-opus-5-5\",\"usage\":{\"input_tokens\":12,\"cache_read_input_tokens\":3000,\"cache_creation_input_tokens\":400,\"output_tokens\":1}}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\",\"signature\":\"\"}}\n\n",
        "event: ping\n",
        "data: {\"type\":\"ping\"}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"sig-abc\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hello\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\", world\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":5}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n",
    );

    fn collect(stream: &str) -> Vec<StreamEvent> {
        let mut events = Vec::new();
        read_stream(stream.as_bytes(), Wire::Messages, |event| {
            events.push(event);
            true
        });
        events
    }

    fn answer_response() -> Response {
        Response {
            content: vec![
                json!({"type": "thinking", "thinking": "", "signature": "sig-abc"}),
                json!({"type": "text", "text": "Hello, world"}),
            ],
            stop_reason: "end_turn".into(),
            invalid_inputs: Vec::new(),
            // The request's counts come with its first event, the answer's
            // with the last but one.
            usage: Usage { input: 12, cache_read: 3000, cache_write: 400, output: 5 },
        }
    }

    /// A response that calls `edit_file` twice; the second input is cut off mid-string.
    const TOOL_CALLS: &str = concat!(
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"edit_file\",\"input\":{}}}\n\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"old_text\\\": \\\"a\"}}\n\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"\\\", \\\"new_text\\\": \\\"b\\\"}\"}}\n\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_2\",\"name\":\"edit_file\",\"input\":{}}}\n\n",
        "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"old_text\\\": \\\"c\"}}\n\n",
        "data: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"}}\n\n",
        "data: {\"type\":\"message_stop\"}\n\n",
    );

    #[test]
    fn tool_calls_are_parsed_strictly() {
        let mut events = collect(TOOL_CALLS);
        assert_eq!(events[..2], [StreamEvent::CallingTool, StreamEvent::CallingTool]);
        let Some(StreamEvent::Done(response)) = events.pop() else {
            panic!("the stream should finish");
        };
        assert!(response.wants_tools());
        assert_eq!(
            response.tool_calls(),
            [
                ToolCall {
                    id: "toolu_1".into(),
                    name: "edit_file".into(),
                    input: Ok(json!({"old_text": "a", "new_text": "b"})),
                },
                ToolCall {
                    id: "toolu_2".into(),
                    name: "edit_file".into(),
                    input: Err("{\"old_text\": \"c".into()),
                },
            ]
        );
        // The broken call is still replayed, with the empty input it started with.
        assert_eq!(response.replay_content()[1]["input"], json!({}));
    }

    #[test]
    fn a_stream_yields_text_and_the_rebuilt_response() {
        assert_eq!(
            collect(ANSWER),
            vec![
                StreamEvent::Thinking,
                StreamEvent::Text("Hello".into()),
                StreamEvent::Text(", world".into()),
                StreamEvent::Done(answer_response()),
            ]
        );
        assert!(answer_response().is_complete());
        // A complete answer is replayed as is, thinking and signature included.
        assert_eq!(answer_response().replay_content(), answer_response().content);
    }

    #[test]
    fn crlf_line_endings_are_accepted() {
        let events = collect(&ANSWER.replace('\n', "\r\n"));
        assert_eq!(events.last(), Some(&StreamEvent::Done(answer_response())));
    }

    #[test]
    fn a_stream_cut_short_fails() {
        let cut = &ANSWER[..ANSWER.find("event: message_delta").unwrap()];
        let events = collect(cut);
        assert!(matches!(events.last(), Some(StreamEvent::Failed(_))));
        assert!(!events.iter().any(|event| matches!(event, StreamEvent::Done(_))));
    }

    #[test]
    fn an_error_event_ends_the_stream() {
        let stream = concat!(
            "event: error\n",
            "data: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        );
        assert_eq!(
            collect(stream),
            vec![StreamEvent::Failed(
                "API error (overloaded_error): Overloaded".into()
            )]
        );
    }

    #[test]
    fn reading_stops_when_nobody_listens() {
        let mut seen = 0;
        read_stream(ANSWER.as_bytes(), Wire::Messages, |_| {
            seen += 1;
            false
        });
        assert_eq!(seen, 1);
    }

    #[test]
    fn a_refusal_is_not_a_complete_answer() {
        let response = Response {
            content: Vec::new(),
            stop_reason: "refusal".into(),
            invalid_inputs: Vec::new(),
            usage: Usage::default(),
        };
        assert!(!response.is_complete());
    }

    #[test]
    fn replay_drops_empty_text_and_thinking_before_a_fallback() {
        let response = Response {
            content: vec![
                json!({"type": "thinking", "thinking": "", "signature": "old"}),
                json!({"type": "text", "text": "partial"}),
                json!({"type": "fallback", "from": {"model": "a"}, "to": {"model": "b"}}),
                json!({"type": "thinking", "thinking": "", "signature": "new"}),
                json!({"type": "text", "text": ""}),
                json!({"type": "text", "text": "rest"}),
            ],
            stop_reason: "end_turn".into(),
            invalid_inputs: Vec::new(),
            usage: Usage::default(),
        };
        let kept: Vec<String> = response
            .replay_content()
            .iter()
            .map(|block| {
                let detail = block["signature"].as_str().or(block["text"].as_str());
                format!("{}:{}", block["type"].as_str().unwrap(), detail.unwrap_or(""))
            })
            .collect();
        assert_eq!(kept, ["text:partial", "fallback:", "thinking:new", "text:rest"]);
    }

    #[test]
    fn tool_input_streams_eagerly_only_against_the_real_api() {
        let tools = [json!({"name": "edit_file"})];
        let eager = request_body("", &tools, &[], true);
        assert_eq!(eager["tools"][0]["eager_input_streaming"], true);
        let plain = request_body("", &tools, &[], false);
        assert_eq!(plain["tools"], json!(tools));
    }

    #[test]
    fn http_errors_are_described_from_their_body() {
        let body = r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#;
        assert_eq!(
            describe_http_error(401, body),
            "API error 401 (authentication_error): invalid x-api-key"
        );
        assert_eq!(describe_http_error(502, "<html>"), "API error 502");
        // As OpenAI and DeepSeek write theirs, with or without a kind.
        let body = r#"{"error":{"message":"Incorrect API key provided.","type":"invalid_request_error","param":null,"code":"invalid_api_key"}}"#;
        assert_eq!(describe_http_error(401, body), "API error 401 (invalid_request_error): Incorrect API key provided.");
        let body = r#"{"error":{"message":"Insufficient Balance","type":null,"code":"insufficient_balance"}}"#;
        assert_eq!(describe_http_error(402, body), "API error 402 (insufficient_balance): Insufficient Balance");
        assert_eq!(describe_http_error(400, r#"{"error":{"message":"Bad request"}}"#), "API error 400: Bad request");
    }

    #[test]
    fn a_request_goes_over_http_and_streams_back() {
        let (url, server) = serve(vec![http_response("200 OK", "text/event-stream", ANSWER)]);
        let messages = [json!({"role": "user", "content": "Hi"})];
        let tools = [json!({"name": "edit_file", "input_schema": {"type": "object"}})];
        let receiver = test_client(url).stream("Be brief.", &tools, &messages);
        let events: Vec<StreamEvent> = futures::executor::block_on(receiver.collect());
        assert_eq!(events.last(), Some(&StreamEvent::Done(answer_response())));

        let requests = server.join().unwrap();
        let (headers, body) = requests[0].split_once("\r\n\r\n").unwrap();
        let headers = headers.to_lowercase();
        assert!(headers.starts_with("post /v1/messages "));
        assert!(headers.contains("x-api-key: test-key"));
        assert!(headers.contains("anthropic-version: 2026-10-21"));
        assert!(headers.contains("anthropic-beta: server-side-fallback-2026-07-01"));
        let body: Value = serde_json::from_str(body).unwrap();
        assert_eq!(body["model"], MODEL);
        assert_eq!(body["stream"], true);
        assert_eq!(body["system"], "Be brief.");
        assert_eq!(body["messages"], json!(messages));
        // A custom base URL may be a proxy, so the tool is sent without eager streaming.
        assert_eq!(body["tools"], json!(tools));
    }

    /// What the stand-in was sent: the headers in small letters, and the body.
    fn sent(request: &str) -> (String, Value) {
        let (headers, body) = request.split_once("\r\n\r\n").unwrap();
        (headers.to_lowercase(), serde_json::from_str(body).unwrap())
    }

    #[test]
    fn a_request_to_deepseek_is_a_chat_completion() {
        let (url, server) = serve(vec![chat_tool_response("call_1", "edit_file", json!({"old_text": "a", "new_text": "b"})), chat_text_response("Done.")]);
        let client = test_client_of(Provider::DeepSeek, url);
        let tools = [json!({"name": "edit_file", "description": "Edits.", "input_schema": {"type": "object"}})];
        let mut messages = vec![json!({"role": "user", "content": "Change a to b"})];
        let events: Vec<StreamEvent> = futures::executor::block_on(client.stream("Be brief.", &tools, &messages).collect());
        assert_eq!(events[..2], [StreamEvent::Thinking, StreamEvent::CallingTool]);
        let Some(StreamEvent::Done(response)) = events.last() else {
            panic!("{events:?}");
        };
        assert!(response.wants_tools());
        assert_eq!(response.tool_calls()[0].input, Ok(json!({"old_text": "a", "new_text": "b"})));
        assert_eq!(response.usage, Usage { input: 100, cache_read: 0, cache_write: 0, output: 20 });

        // The turn goes on as it would with Claude: the call, then its result.
        messages.push(json!({"role": "assistant", "content": response.replay_content()}));
        messages.push(json!({"role": "user", "content": [{"type": "tool_result", "tool_use_id": "call_1", "content": "Applied.", "is_error": false}]}));
        let events: Vec<StreamEvent> = futures::executor::block_on(client.stream("Be brief.", &tools, &messages).collect());
        assert_eq!(events[0], StreamEvent::Text("Done.".into()));
        let Some(StreamEvent::Done(response)) = events.last() else {
            panic!("{events:?}");
        };
        assert!(response.is_complete());
        assert_eq!(response.usage, Usage { input: 40, cache_read: 60, cache_write: 0, output: 5 });

        let requests = server.join().unwrap();
        let (headers, body) = sent(&requests[1]);
        assert!(headers.starts_with("post /chat/completions "));
        assert!(headers.contains("authorization: bearer test-key"));
        // Nothing that is only Anthropic's goes to another provider.
        assert!(!headers.contains("x-api-key") && !headers.contains("anthropic"));
        assert_eq!(body["tools"][0]["function"]["name"], "edit_file");
        assert_eq!(body["messages"], json!([
            {"role": "system", "content": "Be brief."},
            {"role": "user", "content": "Change a to b"},
            {"role": "assistant", "content": null, "reasoning_content": "It needs a tool.",
                "tool_calls": [{"id": "call_1", "type": "function", "function": {"name": "edit_file", "arguments": "{\"old_text\":\"a\",\"new_text\":\"b\"}"}}]},
            {"role": "tool", "tool_call_id": "call_1", "content": "Applied."},
        ]));
        for field in ["system", "thinking", "cache_control", "fallbacks", "max_tokens"] {
            assert!(body.get(field).is_none(), "{field}");
        }
    }

    #[test]
    fn a_request_to_openai_is_a_response() {
        let (url, server) = serve(vec![responses_tool_response("call_1", "edit_file", json!({"old_text": "a", "new_text": "b"})), responses_text_response("Done.")]);
        let client = test_client_of(Provider::OpenAi, url);
        let tools = [json!({"name": "edit_file", "description": "Edits.", "input_schema": {"type": "object"}})];
        let mut messages = vec![json!({"role": "user", "content": "Change a to b"})];
        let events: Vec<StreamEvent> = futures::executor::block_on(client.stream("Be brief.", &tools, &messages).collect());
        assert_eq!(events[..2], [StreamEvent::Thinking, StreamEvent::CallingTool]);
        let Some(StreamEvent::Done(response)) = events.last() else {
            panic!("{events:?}");
        };
        assert!(response.wants_tools());
        assert_eq!(response.tool_calls()[0].input, Ok(json!({"old_text": "a", "new_text": "b"})));

        messages.push(json!({"role": "assistant", "content": response.replay_content()}));
        messages.push(json!({"role": "user", "content": [{"type": "tool_result", "tool_use_id": "call_1", "content": "Applied.", "is_error": false}]}));
        let events: Vec<StreamEvent> = futures::executor::block_on(client.stream("Be brief.", &tools, &messages).collect());
        assert_eq!(events[0], StreamEvent::Text("Done.".into()));
        let Some(StreamEvent::Done(response)) = events.last() else {
            panic!("{events:?}");
        };
        assert!(response.is_complete());
        assert_eq!(response.usage, Usage { input: 40, cache_read: 60, cache_write: 0, output: 5 });

        let requests = server.join().unwrap();
        let (headers, body) = sent(&requests[1]);
        assert!(headers.starts_with("post /v1/responses "));
        assert!(headers.contains("authorization: bearer test-key"));
        assert!(!headers.contains("x-api-key") && !headers.contains("anthropic"));
        assert_eq!(body["instructions"], "Be brief.");
        assert_eq!(body["store"], false);
        assert_eq!(body["tools"][0]["name"], "edit_file");
        assert_eq!(body["input"], json!([
            {"role": "user", "content": [{"type": "input_text", "text": "Change a to b"}]},
            {"type": "reasoning", "id": "rs_1", "summary": [], "encrypted_content": "sealed"},
            {"type": "function_call", "call_id": "call_1", "name": "edit_file", "arguments": "{\"old_text\":\"a\",\"new_text\":\"b\"}"},
            {"type": "function_call_output", "call_id": "call_1", "output": "Applied."},
        ]));
        for field in ["system", "messages", "thinking", "cache_control", "fallbacks", "max_tokens"] {
            assert!(body.get(field).is_none(), "{field}");
        }
    }

    #[test]
    fn a_suggestion_is_asked_of_each_providers_small_model() {
        for (provider, answer, path, model) in [
            (Provider::Anthropic, testing::text_response("in()"), "/v1/messages", "claude-haiku-5-5"),
            (Provider::DeepSeek, chat_text_response("in()"), "/chat/completions", "deepseek-flash"),
            (Provider::OpenAi, responses_text_response("in()"), "/v1/responses", "gpt-6-luna"),
        ] {
            let (url, server) = serve(vec![answer]);
            let events: Vec<StreamEvent> = futures::executor::block_on(test_client_of(provider, url).complete("Go on.", "fn ma").collect());
            assert_eq!(events[0], StreamEvent::Text("in()".into()), "{provider:?}");
            assert!(matches!(events.last(), Some(StreamEvent::Done(response)) if response.is_complete()), "{provider:?}");
            let (headers, body) = sent(&server.join().unwrap()[0]);
            assert!(headers.starts_with(&format!("post {path} ")), "{provider:?}");
            assert_eq!(body["model"], model);
            // None of them is to think before a suggestion.
            let unthinking = body["thinking"]["type"] == "disabled" || body["reasoning"]["effort"] == "none";
            assert!(unthinking, "{provider:?}");
        }
    }

    #[test]
    fn another_providers_reasoning_is_not_sent_to_claude() {
        let messages = [
            json!({"role": "user", "content": "Hi"}),
            json!({"role": "assistant", "content": [
                {"type": "reasoning", "of": "deepseek", "text": "Hm."},
                {"type": "reasoning", "of": "openai", "item": {"type": "reasoning", "id": "rs_1"}},
                {"type": "text", "text": "Hello.", "phase": "final_answer"},
                {"type": "thinking", "thinking": "", "signature": "sig"},
            ]}),
            // A turn of nothing but another's reasoning is left out whole.
            json!({"role": "assistant", "content": [{"type": "reasoning", "of": "deepseek", "text": "Hm."}]}),
            json!({"role": "user", "content": [{"type": "text", "text": "Bye"}]}),
        ];
        let body = request_body("", &[], &messages, false);
        assert_eq!(body["messages"], json!([
            {"role": "user", "content": "Hi"},
            {"role": "assistant", "content": [{"type": "text", "text": "Hello."}, {"type": "thinking", "thinking": "", "signature": "sig"}]},
            {"role": "user", "content": [{"type": "text", "text": "Bye"}]},
        ]));
    }

    #[test]
    fn a_chat_completion_may_end_without_its_last_line() {
        let ended = |stream: &str| {
            let mut events = Vec::new();
            read_stream(stream.as_bytes(), Wire::ChatCompletions, |event| {
                events.push(event);
                true
            });
            events
        };
        let said = r#"data: {"choices":[{"index":0,"delta":{"content":"Hi"},"finish_reason":"stop"}]}"#;
        // With the line that says it is done, without it, and cut off in the middle of it.
        for stream in [format!("{said}\n\ndata: [DONE]\n\n"), format!("{said}\n\n"), format!("{said}\n\ndata: [DONE]")] {
            let events = ended(&stream);
            assert_eq!(events[0], StreamEvent::Text("Hi".into()));
            assert!(matches!(&events[1..], [StreamEvent::Done(response)] if response.is_complete()), "{stream}");
        }
        // Cut off before the model said it had finished, it is no answer.
        let cut = ended("data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hi\"},\"finish_reason\":null}]}\n\n");
        assert_eq!(cut.last(), Some(&StreamEvent::Failed("The connection closed before the response finished.".into())));
    }

    #[test]
    fn an_overloaded_api_is_retried() {
        let overloaded = r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#;
        let (url, server) = serve(vec![
            http_response("529 Overloaded", "application/json", overloaded),
            http_response("200 OK", "text/event-stream", ANSWER),
        ]);
        let receiver = test_client(url).stream("", &[], &[]);
        let events: Vec<StreamEvent> = futures::executor::block_on(receiver.collect());
        assert_eq!(events.last(), Some(&StreamEvent::Done(answer_response())));
        assert_eq!(server.join().unwrap().len(), 2);
    }

    #[test]
    fn a_rejected_request_fails_without_retrying() {
        let rejected = r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#;
        let (url, server) = serve(vec![http_response(
            "401 Unauthorized",
            "application/json",
            rejected,
        )]);
        let receiver = test_client(url).stream("", &[], &[]);
        let events: Vec<StreamEvent> = futures::executor::block_on(receiver.collect());
        assert_eq!(
            events,
            vec![StreamEvent::Failed(
                "API error 401 (authentication_error): invalid x-api-key".into()
            )]
        );
        assert_eq!(server.join().unwrap().len(), 1);
    }
}
