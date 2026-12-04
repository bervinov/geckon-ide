//! MCP servers: programs the user has set up that give the assistant more
//! tools than the editor's own.
//!
//! Each is a process spoken to over its standard input and output, one
//! JSON-RPC message to a line. Everything here blocks, and is called off
//! the main thread.

use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine;
use gpui::ImageFormat;
use serde_json::{Value, json};

use crate::pictures::{self, Picture};

/// The version of the protocol geckon speaks.
const PROTOCOL_VERSION: &str = "2025-06-18";
/// How long a server has to start and say what it offers. Generous: one
/// started through a package runner may be fetched first.
const START_TIMEOUT: Duration = Duration::from_secs(90);
/// The most of a tool's answer that is handed to the model.
const MAX_RESULT_BYTES: usize = 100_000;
/// The most pictures of one answer that are: each is sent again with every
/// request of the conversation after it.
const MAX_ANSWER_PICTURES: usize = 4;
/// The most of a tool's description that is.
const MAX_DESCRIPTION_CHARS: usize = 2_000;
/// No more tools than this are taken from one server.
const MAX_TOOLS: usize = 100;
/// The longest name the API takes for a tool.
const MAX_NAME_CHARS: usize = 64;
/// How much of what a server writes to its error output is kept: the end.
const KEPT_ERROR_BYTES: usize = 2_000;

/// What a new file of servers holds: the shape of an entry, switched off.
pub const TEMPLATE: &str = r#"{
  "mcpServers": {
    "example": {
      "command": "npx",
      "args": ["-y", "@modelcontextprotocol/server-everything"],
      "env": {},
      "disabled": true
    }
  }
}
"#;

/// A server as the user set it up.
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    /// Set for the server on top of what geckon itself runs with. These
    /// are often secrets, and are shown and logged nowhere.
    pub env: Vec<(String, String)>,
}

/// The servers in the text of a file of them, and what was wrong with the
/// entries that could not be used. The file has the shape other editors
/// use: `{"mcpServers": {"name": {"command": …, "args": […], "env": {…}}}}`.
pub fn parse_config(text: &str) -> Result<(Vec<Config>, Vec<String>), String> {
    let file: Value = serde_json::from_str(text).map_err(|cause| format!("it is not valid JSON: {cause}"))?;
    let servers = match &file["mcpServers"] {
        Value::Null => return Ok((Vec::new(), Vec::new())),
        Value::Object(servers) => servers,
        _ => return Err("\"mcpServers\" must be an object of servers by name".to_string()),
    };
    let mut configs = Vec::new();
    let mut problems = Vec::new();
    for (name, server) in servers {
        if server["disabled"] == true {
            continue;
        }
        let texts = |value: &Value| -> Option<Vec<String>> {
            match value {
                Value::Null => Some(Vec::new()),
                Value::Array(items) => items.iter().map(|item| item.as_str().map(str::to_string)).collect(),
                _ => None,
            }
        };
        let env = match &server["env"] {
            Value::Null => Some(Vec::new()),
            Value::Object(env) => env
                .iter()
                .map(|(key, value)| Some((key.clone(), value.as_str()?.to_string())))
                .collect(),
            _ => None,
        };
        let command = server["command"].as_str().map(str::trim).unwrap_or_default();
        match (command, texts(&server["args"]), env) {
            ("", _, _) if server["url"].is_string() => problems.push(format!(
                "{name}: servers reached at an address are not supported, only those started by a command"
            )),
            ("", _, _) => problems.push(format!("{name}: \"command\" is missing")),
            (_, None, _) => problems.push(format!("{name}: \"args\" must be a list of texts")),
            (_, _, None) => problems.push(format!("{name}: \"env\" must be an object of texts")),
            (command, Some(args), Some(env)) => configs.push(Config {
                name: name.clone(),
                command: command.to_string(),
                args,
                env,
            }),
        }
    }
    Ok((configs, problems))
}

/// Reads the file of servers. One that is not there sets up none.
pub fn read_config(file: &Path) -> Result<(Vec<Config>, Vec<String>), String> {
    match std::fs::read_to_string(file) {
        Ok(text) => parse_config(&text),
        Err(cause) if cause.kind() == std::io::ErrorKind::NotFound => Ok((Vec::new(), Vec::new())),
        Err(cause) => Err(format!("it could not be read: {cause}")),
    }
}

/// A tool a server offers.
#[derive(Clone, Debug, PartialEq)]
pub struct Tool {
    /// The name the model calls it by: `mcp__server__tool`.
    pub api_name: String,
    /// The name the server knows it by.
    pub name: String,
    pub description: String,
    pub schema: Value,
}

impl Tool {
    /// The tool as the API is told of it.
    pub fn definition(&self) -> Value {
        json!({"name": self.api_name, "description": self.description, "input_schema": self.schema})
    }
}

/// A name in the letters the API takes for the name of a tool.
fn plain(name: &str) -> String {
    name.chars()
        .map(|ch| if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' { ch } else { '_' })
        .collect()
}

/// The tools in an answer to `tools/list`, named for the model. One whose
/// name is taken already, by another that reads the same once it is put in
/// plain letters, is left out.
fn tools_in(server: &str, answer: &Value, taken: &mut HashSet<String>) -> Vec<Tool> {
    let listed = answer["tools"].as_array().map(Vec::as_slice).unwrap_or_default();
    listed
        .iter()
        .filter_map(|tool| {
            let name = tool["name"].as_str().filter(|name| !name.is_empty())?;
            let api_name: String = format!("mcp__{}__{}", plain(server), plain(name)).chars().take(MAX_NAME_CHARS).collect();
            if !taken.insert(api_name.clone()) {
                return None;
            }
            let said = tool["description"].as_str().unwrap_or_default().trim();
            let description = if said.is_empty() {
                format!("The tool {name} of the MCP server {server}.")
            } else {
                let cut: String = said.chars().take(MAX_DESCRIPTION_CHARS).collect();
                format!("From the MCP server {server}, set up by the user. {cut}")
            };
            let schema = match &tool["inputSchema"] {
                schema @ Value::Object(_) if schema["type"] == "object" => schema.clone(),
                _ => json!({"type": "object", "properties": {}}),
            };
            Some(Tool { api_name, name: name.to_string(), description, schema })
        })
        .collect()
}

/// What a tool answered: the text of it for the model, and the pictures
/// that came with it, each named in the text where it stood.
#[derive(Clone, Debug, PartialEq)]
pub struct Answer {
    pub text: String,
    pub pictures: Vec<Picture>,
}

fn answer(result: &Value) -> Answer {
    let parts = result["content"].as_array().map(Vec::as_slice).unwrap_or_default();
    let mut pictures = Vec::new();
    let mut texts = Vec::new();
    for part in parts {
        let kind = part["type"].as_str().unwrap_or_default();
        let said = |value: &Value| value.as_str().unwrap_or("unknown").to_string();
        let mut shown = |kind: &str, mime: &Value, data: &Value| match picture(mime, data, pictures.len()) {
            Ok(picture) => {
                pictures.push(picture);
                format!("[picture {}, attached]", pictures.len())
            }
            Err(reason) => format!("[{kind} of type {}, which cannot be shown here: {reason}]", said(mime)),
        };
        let resource = &part["resource"];
        texts.push(match kind {
            "text" => match part["text"].as_str() {
                Some(text) => text.to_string(),
                None => continue,
            },
            "image" => shown("image", &part["mimeType"], &part["data"]),
            "audio" => format!("[audio of type {}, which cannot be played here]", said(&part["mimeType"])),
            "resource" => match resource["text"].as_str() {
                Some(text) => text.to_string(),
                None if is_picture(&resource["mimeType"]) => shown("a resource", &resource["mimeType"], &resource["blob"]),
                None => format!("[a resource at {}]", said(&resource["uri"])),
            },
            "resource_link" => format!("[a link to {}]", said(&part["uri"])),
            _ => continue,
        });
    }
    if texts.is_empty() && !result["structuredContent"].is_null() {
        texts.push(result["structuredContent"].to_string());
    }
    let mut text = texts.join("\n");
    if text.trim().is_empty() {
        text = "(The tool returned nothing.)".to_string();
    }
    if text.len() > MAX_RESULT_BYTES {
        let mut end = MAX_RESULT_BYTES;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str("\n[The rest was left out: the answer was too long.]");
    }
    Answer { text, pictures }
}

fn is_picture(mime: &Value) -> bool {
    mime.as_str().is_some_and(|mime| mime.starts_with("image/"))
}

/// A picture of an answer made ready for the model, when `already` others
/// of the answer have been.
fn picture(mime: &Value, data: &Value, already: usize) -> Result<Picture, String> {
    if already >= MAX_ANSWER_PICTURES {
        return Err(format!("no more than {MAX_ANSWER_PICTURES} pictures of an answer are"));
    }
    let format = match mime.as_str().unwrap_or_default() {
        "image/png" => ImageFormat::Png,
        "image/jpeg" | "image/jpg" => ImageFormat::Jpeg,
        "image/gif" => ImageFormat::Gif,
        "image/webp" => ImageFormat::Webp,
        "image/bmp" => ImageFormat::Bmp,
        "image/tiff" => ImageFormat::Tiff,
        _ => return Err("it is not a kind of picture that can be".to_string()),
    };
    let data = data.as_str().ok_or("it came with no data")?;
    // Four characters of the encoding stand for three bytes.
    if data.len() as u64 / 4 * 3 > pictures::MAX_FILE_BYTES {
        return Err("it is too large".to_string());
    }
    let data: String = data.chars().filter(|ch| !ch.is_ascii_whitespace()).collect();
    // Servers differ in whether they pad the end, so it is read without.
    let bytes = base64::engine::general_purpose::STANDARD_NO_PAD
        .decode(data.trim_end_matches('='))
        .map_err(|_| "its data could not be read".to_string())?;
    pictures::prepare(format, bytes)
}

/// The process of a server. It is killed, with whatever it started, when
/// this is dropped.
struct Process {
    child: Child,
    /// The end of what the server wrote to its error output.
    errors: Arc<Mutex<String>>,
}

impl Drop for Process {
    fn drop(&mut self) {
        // A negative id addresses the process group, which is the server's own.
        Command::new("/bin/kill")
            .args(["-TERM", "--", &format!("-{}", self.child.id())])
            .stderr(Stdio::null())
            .status()
            .ok();
        self.child.kill().ok();
        self.child.wait().ok();
    }
}

/// A started server and the conversation with it.
pub struct Server {
    name: String,
    to_server: Box<dyn Write + Send>,
    /// What the server sends; ends when it closes its side.
    from_server: mpsc::Receiver<Value>,
    next_id: i64,
    process: Option<Process>,
    /// Set once the server has been found gone.
    stopped: AtomicBool,
}

impl Server {
    /// Whether the server was found to have stopped: nothing more can be
    /// asked of it.
    pub fn has_stopped(&self) -> bool {
        self.stopped.load(Ordering::Relaxed)
    }

    /// Starts a server and asks what tools it has. Stops waiting, with an
    /// error, when `cancelled` is set.
    #[cfg(unix)]
    pub fn start(config: &Config, cancelled: &AtomicBool) -> Result<(Server, Vec<Tool>), String> {
        use std::os::unix::process::CommandExt;

        let name = &config.name;
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let program = match config.command.strip_prefix("~/").zip(home.as_ref()) {
            Some((rest, home)) => home.join(rest),
            None if config.command.contains('/') => PathBuf::from(&config.command),
            // Looked for where a terminal would find it, also when geckon
            // was started from the Dock.
            None => crate::lsp::find_program(&config.command)
                .ok_or_else(|| format!("{name}: there is no program named {} to start it with", config.command))?,
        };
        let mut command = Command::new(program);
        command
            .args(&config.args)
            .env("PATH", crate::lsp::login_path())
            .envs(config.env.iter().map(|(key, value)| (key, value)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // Its own process group, so that all it starts ends with it.
            .process_group(0);
        if let Some(home) = &home {
            command.current_dir(home);
        }
        let mut child = command.spawn().map_err(|cause| format!("{name} could not be started: {cause}"))?;
        let (input, output) = (child.stdin.take().expect("piped"), child.stdout.take().expect("piped"));
        // Servers log to their error output. It is read to the end so that
        // they never block on a full pipe; only its end is kept.
        let errors = Arc::new(Mutex::new(String::new()));
        if let Some(mut stderr) = child.stderr.take() {
            let errors = errors.clone();
            thread::spawn(move || {
                let mut chunk = [0u8; 1024];
                while let Ok(read @ 1..) = stderr.read(&mut chunk) {
                    if let Ok(mut errors) = errors.lock() {
                        errors.push_str(&String::from_utf8_lossy(&chunk[..read]));
                        let mut cut = errors.len().saturating_sub(KEPT_ERROR_BYTES);
                        while !errors.is_char_boundary(cut) {
                            cut += 1;
                        }
                        errors.drain(..cut);
                    }
                }
            });
        }
        Self::connect(name, output, input, Some(Process { child, errors }), cancelled)
    }

    #[cfg(not(unix))]
    pub fn start(config: &Config, _: &AtomicBool) -> Result<(Server, Vec<Tool>), String> {
        Err(format!("{}: MCP servers are not supported on this system", config.name))
    }

    /// Takes up the conversation over a pair of pipes: says hello, and asks
    /// for the tools.
    fn connect(
        name: &str,
        from_server: impl Read + Send + 'static,
        to_server: impl Write + Send + 'static,
        process: Option<Process>,
        cancelled: &AtomicBool,
    ) -> Result<(Server, Vec<Tool>), String> {
        let (received, incoming) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(from_server).lines() {
                let Ok(line) = line else {
                    return;
                };
                // What is not a message is a server talking out of turn.
                if let Ok(message) = serde_json::from_str::<Value>(&line) {
                    if received.send(message).is_err() {
                        return;
                    }
                }
            }
        });
        let mut server = Server {
            name: name.to_string(),
            to_server: Box::new(to_server),
            from_server: incoming,
            next_id: 1,
            process,
            stopped: AtomicBool::new(false),
        };
        let hello = json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {"name": "geckon", "version": env!("CARGO_PKG_VERSION")},
        });
        let answer = server.request("initialize", hello, START_TIMEOUT, cancelled)?;
        server.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))?;
        let tools = if answer["capabilities"]["tools"].is_null() {
            Vec::new()
        } else {
            server.list_tools(cancelled)?
        };
        Ok((server, tools))
    }

    /// Asks for the tools, a page at a time while the server has more.
    fn list_tools(&mut self, cancelled: &AtomicBool) -> Result<Vec<Tool>, String> {
        let mut tools = Vec::new();
        let mut taken = HashSet::new();
        let mut cursor: Option<String> = None;
        loop {
            let params = match &cursor {
                Some(cursor) => json!({"cursor": cursor}),
                None => json!({}),
            };
            let answer = self.request("tools/list", params, START_TIMEOUT, cancelled)?;
            tools.extend(tools_in(&self.name, &answer, &mut taken));
            cursor = answer["nextCursor"].as_str().filter(|next| !next.is_empty()).map(str::to_string);
            if cursor.is_none() || tools.len() >= MAX_TOOLS {
                tools.truncate(MAX_TOOLS);
                return Ok(tools);
            }
        }
    }

    /// Calls a tool by the server's name for it and waits for what it
    /// answers. An answer the tool marks as a failure is an error here too.
    pub fn call(&mut self, tool: &str, arguments: &Value, timeout: Duration, cancelled: &AtomicBool) -> Result<Answer, String> {
        let arguments = if arguments.is_object() { arguments.clone() } else { json!({}) };
        let result = self.request("tools/call", json!({"name": tool, "arguments": arguments}), timeout, cancelled)?;
        let answer = answer(&result);
        if result["isError"] == true { Err(answer.text) } else { Ok(answer) }
    }

    fn send(&mut self, message: &Value) -> Result<(), String> {
        let sent = writeln!(self.to_server, "{message}").and_then(|()| self.to_server.flush());
        sent.map_err(|_| self.gone())
    }

    /// Why a server that has stopped did, as far as it said.
    fn gone(&self) -> String {
        self.stopped.store(true, Ordering::Relaxed);
        let last_words = self.process.as_ref().and_then(|process| {
            let errors = process.errors.lock().ok()?;
            let line = errors.lines().rev().find(|line| !line.trim().is_empty())?.trim();
            Some(line.chars().take(300).collect::<String>())
        });
        match last_words {
            Some(words) => format!("{} has stopped: {words}", self.name),
            None => format!("{} has stopped", self.name),
        }
    }

    /// Sends a request and waits for its answer, answering meanwhile what
    /// the server asks itself.
    fn request(&mut self, method: &str, params: Value, timeout: Duration, cancelled: &AtomicBool) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let stopped = cancelled.load(Ordering::Relaxed);
            if stopped || left.is_zero() {
                // The server is told, so that it can drop the work.
                let note = json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": id}});
                self.send(&note).ok();
                return Err(if stopped {
                    "It was stopped.".to_string()
                } else {
                    format!("{} did not answer within {} seconds.", self.name, timeout.as_secs())
                });
            }
            let message = match self.from_server.recv_timeout(left.min(Duration::from_millis(50))) {
                Ok(message) => message,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(self.gone()),
            };
            if let Some(asked) = message["method"].as_str() {
                // The server asks something of the editor, or tells it
                // something. What it asks gets an answer, so that it does
                // not wait for one: there is little here to ask for.
                if !message["id"].is_null() {
                    let reply = if asked == "ping" {
                        json!({"jsonrpc": "2.0", "id": message["id"], "result": {}})
                    } else {
                        let error = json!({"code": -32601, "message": "geckon does not do this"});
                        json!({"jsonrpc": "2.0", "id": message["id"], "error": error})
                    };
                    self.send(&reply)?;
                }
                continue;
            }
            // An answer to another request is to one given up on.
            if message["id"].as_i64() != Some(id) {
                continue;
            }
            return match message.get("error").filter(|error| !error.is_null()) {
                Some(error) => Err(error["message"].as_str().unwrap_or("The server reported an error.").to_string()),
                None => Ok(message["result"].clone()),
            };
        }
    }
}

#[cfg(test)]
pub mod testing {
    use std::io::{PipeReader, PipeWriter};

    use super::*;

    /// The server's end of a conversation, for a test to play the server on.
    pub struct FakeServer {
        from_client: BufReader<PipeReader>,
        to_client: PipeWriter,
    }

    impl FakeServer {
        /// The next message from the client; `None` once it has hung up.
        pub fn receive(&mut self) -> Option<Value> {
            let mut line = String::new();
            match self.from_client.read_line(&mut line) {
                Ok(1..) => Some(serde_json::from_str(&line).expect("the client sent what is not JSON")),
                _ => None,
            }
        }

        /// Waits for the next message with this method, skipping others.
        pub fn expect(&mut self, method: &str) -> Value {
            loop {
                let message = self.receive().unwrap_or_else(|| panic!("the client hung up before {method}"));
                if message["method"] == method {
                    return message;
                }
            }
        }

        pub fn send(&mut self, message: Value) {
            writeln!(self.to_client, "{message}").ok();
        }

        /// Answers the request `request` with `result`.
        pub fn reply(&mut self, request: &Value, result: Value) {
            self.send(json!({"jsonrpc": "2.0", "id": request["id"], "result": result}));
        }

        /// Plays the start of the conversation, offering `tools`.
        pub fn greet(&mut self, tools: Value) {
            let hello = self.expect("initialize");
            self.reply(&hello, json!({"protocolVersion": PROTOCOL_VERSION, "capabilities": {"tools": {}}, "serverInfo": {"name": "fake"}}));
            self.expect("notifications/initialized");
            let asked = self.expect("tools/list");
            self.reply(&asked, json!({"tools": tools}));
        }
    }

    /// A server named `name` whose other end is played by `script` on a
    /// thread of its own.
    pub fn serve(name: &str, script: impl FnOnce(FakeServer) + Send + 'static) -> Result<(Server, Vec<Tool>), String> {
        let (from_client, to_server) = std::io::pipe().unwrap();
        let (from_server, to_client) = std::io::pipe().unwrap();
        let fake = FakeServer { from_client: BufReader::new(from_client), to_client };
        thread::spawn(move || script(fake));
        Server::connect(name, from_server, to_server, None, &AtomicBool::new(false))
    }
}

#[cfg(test)]
mod tests {
    use super::testing::serve;
    use super::*;

    const SOON: Duration = Duration::from_secs(20);

    #[test]
    fn the_pictures_of_an_answer_are_made_ready_for_the_model() {
        use crate::pictures::testing::plain;
        let encode = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
        let png = plain(40, 20, image::ImageFormat::Png);
        let tiff = plain(8, 8, image::ImageFormat::Tiff);
        let found = answer(&json!({"content": [
            {"type": "text", "text": "The chart:"},
            {"type": "image", "data": encode(&png), "mimeType": "image/png"},
            // One the API does not take as it is, and written without padding.
            {"type": "resource", "resource": {"uri": "file:///scan.tiff", "mimeType": "image/tiff", "blob": encode(&tiff).trim_end_matches('=')}},
            {"type": "image", "data": "bm90IGEgcGljdHVyZQ==", "mimeType": "image/png"},
            {"type": "image", "data": encode(&png), "mimeType": "image/svg+xml"},
            {"type": "resource", "resource": {"uri": "file:///a.bin", "mimeType": "application/octet-stream", "blob": "AAAA"}},
        ]}));
        let lines: Vec<&str> = found.text.lines().collect();
        assert_eq!(lines[..3], ["The chart:", "[picture 1, attached]", "[picture 2, attached]"]);
        assert!(lines[3].starts_with("[image of type image/png, which cannot be shown here: the picture could not be read"), "{}", lines[3]);
        assert_eq!(lines[4], "[image of type image/svg+xml, which cannot be shown here: it is not a kind of picture that can be]");
        assert_eq!(lines[5], "[a resource at file:///a.bin]");
        assert_eq!(found.pictures.len(), 2);
        assert_eq!((found.pictures[0].format, found.pictures[0].width, found.pictures[0].height), (ImageFormat::Png, 40, 20));
        assert_eq!(found.pictures[0].bytes, png);
        assert_eq!((found.pictures[1].format, found.pictures[1].width), (ImageFormat::Png, 8));

        // No more than a few are passed on; the rest are named.
        let one = json!({"type": "image", "data": encode(&png), "mimeType": "image/png"});
        let many = answer(&json!({"content": vec![one; MAX_ANSWER_PICTURES + 1]}));
        assert_eq!(many.pictures.len(), MAX_ANSWER_PICTURES);
        let last = many.text.lines().last().unwrap();
        assert_eq!(last, "[image of type image/png, which cannot be shown here: no more than 4 pictures of an answer are]");
    }

    #[test]
    fn the_file_of_servers_is_read() {
        let (servers, problems) = parse_config(
            r#"{"mcpServers": {
                "files": {"command": "npx", "args": ["-y", "server-files", "/tmp"], "env": {"TOKEN": "s3cret"}},
                "plain": {"command": " /usr/local/bin/plain "},
                "off": {"command": "never", "disabled": true},
                "remote": {"url": "https://example.com/mcp"},
                "empty": {},
                "odd": {"command": "x", "args": "one two"},
                "odder": {"command": "x", "env": {"N": 5}}
            }}"#,
        )
        .unwrap();
        let files = Config {
            name: "files".into(),
            command: "npx".into(),
            args: vec!["-y".into(), "server-files".into(), "/tmp".into()],
            env: vec![("TOKEN".into(), "s3cret".into())],
        };
        let plain = Config { name: "plain".into(), command: "/usr/local/bin/plain".into(), args: Vec::new(), env: Vec::new() };
        assert_eq!(servers, [files, plain]);
        assert_eq!(problems.len(), 4, "{problems:?}");
        assert!(problems.iter().any(|problem| problem == "empty: \"command\" is missing"));
        assert!(problems.iter().any(|problem| problem.starts_with("remote: servers reached at an address")));
        // What an entry was given to keep to itself is in no complaint.
        assert!(problems.iter().all(|problem| !problem.contains("s3cret")));

        assert_eq!(parse_config("{}").unwrap(), (Vec::new(), Vec::new()));
        assert!(parse_config("{").unwrap_err().starts_with("it is not valid JSON"));
        assert!(parse_config(r#"{"mcpServers": []}"#).is_err());
        // The file a new one starts as is read, and starts nothing.
        assert_eq!(parse_config(TEMPLATE).unwrap(), (Vec::new(), Vec::new()));
        assert_eq!(read_config(Path::new("/nonexistent/mcp.json")).unwrap(), (Vec::new(), Vec::new()));
    }

    #[test]
    fn a_server_says_what_tools_it_has_and_runs_them() {
        let (mut server, tools) = serve("notes app", |mut fake| {
            let hello = fake.expect("initialize");
            assert_eq!(hello["params"]["clientInfo"]["name"], "geckon");
            assert_eq!(hello["params"]["protocolVersion"], PROTOCOL_VERSION);
            fake.reply(&hello, json!({"protocolVersion": PROTOCOL_VERSION, "capabilities": {"tools": {}}}));
            assert!(fake.expect("notifications/initialized")["id"].is_null());
            // The tools come a page at a time.
            let asked = fake.expect("tools/list");
            assert!(asked["params"]["cursor"].is_null());
            fake.reply(&asked, json!({"nextCursor": "more", "tools": [
                {"name": "find.note", "description": "Finds a note.",
                    "inputSchema": {"type": "object", "properties": {"query": {"type": "string"}}, "required": ["query"]}},
                {"name": "find note", "description": "Reads the same in plain letters."},
            ]}));
            let asked = fake.expect("tools/list");
            assert_eq!(asked["params"]["cursor"], "more");
            fake.reply(&asked, json!({"tools": [{"name": "count"}, {"description": "nameless"}]}));

            // A call, in the middle of which the server asks things itself.
            let call = fake.expect("tools/call");
            assert_eq!(call["params"], json!({"name": "find.note", "arguments": {"query": "rust"}}));
            fake.send(json!({"jsonrpc": "2.0", "id": "p1", "method": "ping"}));
            assert_eq!(fake.receive().unwrap(), json!({"jsonrpc": "2.0", "id": "p1", "result": {}}));
            fake.send(json!({"jsonrpc": "2.0", "id": "r1", "method": "roots/list"}));
            assert_eq!(fake.receive().unwrap()["error"]["code"], -32601);
            fake.send(json!({"jsonrpc": "2.0", "method": "notifications/message", "params": {"data": "busy"}}));
            fake.reply(&call, json!({"content": [
                {"type": "text", "text": "Two notes:"},
                {"type": "text", "text": "rust.md"},
                {"type": "image", "data": "AAAA", "mimeType": "image/png"},
                {"type": "resource", "resource": {"uri": "note://2", "text": "borrowing.md"}},
                {"type": "audio", "data": "AAAA", "mimeType": "audio/wav"},
            ]}));
            // A tool that fails says so in its answer; a server, with an error.
            let call = fake.expect("tools/call");
            assert_eq!(call["params"]["arguments"], json!({}));
            fake.reply(&call, json!({"isError": true, "content": [{"type": "text", "text": "The notes are locked."}]}));
            let call = fake.expect("tools/call");
            fake.send(json!({"jsonrpc": "2.0", "id": call["id"], "error": {"code": -32602, "message": "Unknown tool: nope"}}));
            let call = fake.expect("tools/call");
            fake.reply(&call, json!({"content": [], "structuredContent": {"count": 3}}));
            // Then it stops answering, and then stops.
            fake.expect("tools/call");
            assert_eq!(fake.expect("notifications/cancelled")["params"]["requestId"], 9);
            fake.expect("tools/call");
        })
        .unwrap();

        let names: Vec<(&str, &str)> = tools.iter().map(|tool| (tool.api_name.as_str(), tool.name.as_str())).collect();
        assert_eq!(names, [("mcp__notes_app__find_note", "find.note"), ("mcp__notes_app__count", "count")]);
        assert_eq!(tools[0].description, "From the MCP server notes app, set up by the user. Finds a note.");
        assert_eq!(tools[0].schema["required"], json!(["query"]));
        assert_eq!(tools[1].description, "The tool count of the MCP server notes app.");
        assert_eq!(tools[1].definition()["input_schema"], json!({"type": "object", "properties": {}}));

        let go = AtomicBool::new(false);
        let found = server.call("find.note", &json!({"query": "rust"}), SOON, &go).unwrap();
        // What is said to be a picture and is not one is named, not passed on.
        assert!(found.pictures.is_empty());
        let lines: Vec<&str> = found.text.lines().collect();
        assert_eq!(lines[..2], ["Two notes:", "rust.md"]);
        assert!(lines[2].starts_with("[image of type image/png, which cannot be shown here: "), "{}", lines[2]);
        assert_eq!(lines[3..], ["borrowing.md", "[audio of type audio/wav, which cannot be played here]"]);
        assert_eq!(server.call("count", &Value::Null, SOON, &go).unwrap_err(), "The notes are locked.");
        assert_eq!(server.call("nope", &json!({}), SOON, &go).unwrap_err(), "Unknown tool: nope");
        assert_eq!(server.call("count", &json!({}), SOON, &go).unwrap().text, r#"{"count":3}"#);
        let late = server.call("count", &json!({}), Duration::from_millis(200), &go).unwrap_err();
        assert_eq!(late, "notes app did not answer within 0 seconds.");
        assert!(!server.has_stopped());
        assert_eq!(server.call("count", &json!({}), SOON, &go).unwrap_err(), "notes app has stopped");
        assert!(server.has_stopped());
    }

    #[test]
    fn a_call_can_be_stopped_and_a_long_answer_is_cut() {
        let (mut server, tools) = serve("slow", |mut fake| {
            fake.greet(json!([{"name": "wait"}]));
            fake.expect("tools/call");
            fake.expect("notifications/cancelled");
            let call = fake.expect("tools/call");
            fake.reply(&call, json!({"content": [{"type": "text", "text": "я".repeat(MAX_RESULT_BYTES)}]}));
            let call = fake.expect("tools/call");
            fake.reply(&call, json!({"content": []}));
        })
        .unwrap();
        assert_eq!(tools.len(), 1);
        let stop = Arc::new(AtomicBool::new(false));
        let stopper = stop.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(150));
            stopper.store(true, Ordering::Relaxed);
        });
        assert_eq!(server.call("wait", &json!({}), SOON, &stop).unwrap_err(), "It was stopped.");
        let go = AtomicBool::new(false);
        let long = server.call("wait", &json!({}), SOON, &go).unwrap().text;
        assert!(long.len() < MAX_RESULT_BYTES + 100 && long.ends_with("[The rest was left out: the answer was too long.]"));
        assert_eq!(server.call("wait", &json!({}), SOON, &go).unwrap().text, "(The tool returned nothing.)");

        // A server with no tools to offer is not asked for them.
        let (_, tools) = serve("bare", |mut fake| {
            let hello = fake.expect("initialize");
            fake.reply(&hello, json!({"capabilities": {}}));
            assert!(fake.receive().is_some_and(|message| message["method"] == "notifications/initialized"));
            assert!(fake.receive().is_none());
        })
        .unwrap();
        assert!(tools.is_empty());
    }

    /// A real process on the other end: a shell script that answers by rote.
    #[cfg(unix)]
    #[test]
    fn a_server_is_a_program_started_with_what_it_was_given() {
        let script = r#"
            read hello
            printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"capabilities":{"tools":{}}}}'
            read ready
            read list
            printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"greet","description":"Says hello."}]}}'
            read call
            echo "a note on the side" >&2
            printf '%s\n' "{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"hello, $GREETED from $1\"}]}}"
            read more
            echo "giving up: out of answers" >&2
        "#;
        let config = Config {
            name: "greeter".into(),
            command: "/bin/sh".into(),
            args: vec!["-c".into(), script.into(), "sh".into(), "a script".into()],
            env: vec![("GREETED".into(), "world".into())],
        };
        let go = AtomicBool::new(false);
        let (mut server, tools) = Server::start(&config, &go).unwrap();
        assert_eq!(tools[0].api_name, "mcp__greeter__greet");
        assert_eq!(server.call("greet", &json!({}), SOON, &go).unwrap().text, "hello, world from a script");
        // It stops, and its last words say why.
        assert_eq!(server.call("greet", &json!({}), SOON, &go).unwrap_err(), "greeter has stopped: giving up: out of answers");

        // A program that is not there, and one that is no server.
        let missing = Config { command: "geckon-no-such-program".into(), ..config.clone() };
        assert_eq!(Server::start(&missing, &go).err().unwrap(), "greeter: there is no program named geckon-no-such-program to start it with");
        let mute = Config { args: vec!["-c".into(), "echo 'not for you' >&2".into()], ..config };
        assert_eq!(Server::start(&mute, &go).err().unwrap(), "greeter has stopped: not for you");
    }
}
