//! The language server protocol, as far as geckon speaks it: the framing of
//! messages, a connection that reads and writes them on its own threads, and
//! the conversions between the protocol's terms and the editor's.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;

use futures::channel::mpsc::{UnboundedReceiver, unbounded};
use serde_json::{Value, json};

use crate::buffer::Buffer;
use crate::editor::{InlayHint, Signature};

/// A language server geckon knows how to start.
#[derive(Debug, PartialEq)]
pub struct ServerKind {
    /// The name shown to the user.
    pub name: &'static str,
    /// Programs to try, in order, each with its arguments.
    pub commands: &'static [&'static [&'static str]],
}

const RUST_ANALYZER: ServerKind = ServerKind {
    name: "rust-analyzer",
    commands: &[&["rust-analyzer"]],
};
const GOPLS: ServerKind = ServerKind {
    name: "gopls",
    commands: &[&["gopls"]],
};
const CLANGD: ServerKind = ServerKind {
    name: "clangd",
    commands: &[&["clangd"]],
};
const PYTHON: ServerKind = ServerKind {
    name: "pyright",
    commands: &[&["pyright-langserver", "--stdio"], &["basedpyright-langserver", "--stdio"], &["pylsp"]],
};
const TYPESCRIPT: ServerKind = ServerKind {
    name: "typescript-language-server",
    commands: &[&["typescript-language-server", "--stdio"]],
};

/// The server for a language, by the name geckon highlights it under, and
/// the identifier the protocol knows the language by.
pub fn server_for(language: &str) -> Option<(&'static ServerKind, &'static str)> {
    Some(match language {
        "Rust" => (&RUST_ANALYZER, "rust"),
        "Go" => (&GOPLS, "go"),
        "C" => (&CLANGD, "c"),
        "C++" => (&CLANGD, "cpp"),
        "Python" => (&PYTHON, "python"),
        "JavaScript" => (&TYPESCRIPT, "javascript"),
        "TypeScript" => (&TYPESCRIPT, "typescript"),
        "TSX" => (&TYPESCRIPT, "typescriptreact"),
        _ => return None,
    })
}

/// The `PATH` of the user's login shell. geckon started from the Dock has
/// only the system's bare one, in which neither the servers nor the
/// compilers they call are found.
pub(crate) fn login_path() -> &'static str {
    static PATH: OnceLock<String> = OnceLock::new();
    PATH.get_or_init(|| {
        let inherited = std::env::var("PATH").unwrap_or_default();
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".to_string());
        let from_shell = Command::new(shell)
            .args(["-l", "-c", "printf %s \"$PATH\""])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
            .filter(|path| !path.is_empty());
        from_shell.unwrap_or(inherited)
    })
}

/// The full path of a program, searched for in the login shell's `PATH`.
pub(crate) fn find_program(name: &str) -> Option<PathBuf> {
    std::env::split_paths(login_path())
        .map(|folder| folder.join(name))
        .find(|candidate| candidate.is_file())
}

/// How much of what a server writes to its error output is kept.
const KEPT_ERROR_BYTES: usize = 2000;

/// A started server process. It is killed when this is dropped.
pub struct Process {
    child: Child,
    /// The start of what the server wrote to its error output.
    errors: Arc<Mutex<String>>,
}

impl Process {
    /// Why the server gave up, in its own words, for a server that exited:
    /// the first line it wrote to its error output, with advice where geckon
    /// knows the cure.
    pub fn last_words(&self) -> Option<String> {
        let errors = self.errors.lock().ok()?;
        let line = errors.lines().find(|line| !line.trim().is_empty())?.trim();
        // The `rust-analyzer` that rustup puts on the PATH is only a stand-in
        // until the real one is installed for the toolchain.
        if line.contains("Unknown binary 'rust-analyzer'") {
            return Some("rust-analyzer is not installed: run `rustup component add rust-analyzer`".into());
        }
        Some(line.to_string())
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.child.kill().ok();
        self.child.wait().ok();
    }
}

/// Starts the first of the server's programs that is installed, in `folder`.
/// Blocks while it looks for the program, so call it off the main thread.
pub fn start(kind: &ServerKind, folder: &Path) -> Result<(Process, Connection), String> {
    let (program, args) = kind
        .commands
        .iter()
        .find_map(|command| Some((find_program(command[0])?, &command[1..])))
        .ok_or_else(|| format!("{} is not installed", kind.name))?;
    let mut child = Command::new(program)
        .args(args)
        .current_dir(folder)
        .env("PATH", login_path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|cause| format!("{} could not be started: {cause}", kind.name))?;
    let (input, output) = (child.stdin.take(), child.stdout.take());
    let connection = Connection::new(output.expect("piped"), input.expect("piped"));
    // Servers log to their error output. It is read to the end so that they
    // never block on a full pipe; only its start is kept.
    let errors = Arc::new(Mutex::new(String::new()));
    if let Some(mut stderr) = child.stderr.take() {
        let errors = errors.clone();
        thread::spawn(move || {
            let mut chunk = [0u8; 1024];
            while let Ok(read @ 1..) = stderr.read(&mut chunk) {
                if let Ok(mut errors) = errors.lock() {
                    let room = KEPT_ERROR_BYTES.saturating_sub(errors.len());
                    let text = String::from_utf8_lossy(&chunk[..read.min(room)]);
                    errors.push_str(&text);
                }
            }
        });
    }
    Ok((Process { child, errors }, connection))
}

/// Reads one message: headers, a blank line, then a JSON body of the
/// announced length. `None` at the end of the stream.
fn read_message(reader: &mut impl BufRead) -> io::Result<Option<Value>> {
    let mut length = None;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header)? == 0 {
            return Ok(None);
        }
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse::<usize>().ok();
            }
        }
    }
    let length = length.ok_or_else(|| io::Error::other("a message came without its length"))?;
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    serde_json::from_slice(&body).map(Some).map_err(io::Error::other)
}

fn write_message(writer: &mut impl Write, message: &Value) -> io::Result<()> {
    let body = message.to_string();
    write!(writer, "Content-Length: {}\r\n\r\n{body}", body.len())?;
    writer.flush()
}

/// Both directions of the conversation with a server. Reading and writing
/// happen on threads of their own, so neither a slow server nor a large
/// document holds up the editor.
pub struct Connection {
    outgoing: mpsc::Sender<Value>,
    /// What the server sends; ends when the server closes its side.
    pub incoming: UnboundedReceiver<Value>,
}

impl Connection {
    pub fn new(from_server: impl Read + Send + 'static, to_server: impl Write + Send + 'static) -> Self {
        let (outgoing, to_write) = mpsc::channel::<Value>();
        let (received, incoming) = unbounded();
        thread::spawn(move || {
            let mut writer = to_server;
            for message in to_write {
                if write_message(&mut writer, &message).is_err() {
                    break;
                }
            }
        });
        thread::spawn(move || {
            let mut reader = BufReader::new(from_server);
            while let Ok(Some(message)) = read_message(&mut reader) {
                if received.unbounded_send(message).is_err() {
                    break;
                }
            }
        });
        Self { outgoing, incoming }
    }

    /// Queues a message for the server. Messages to a server that has gone
    /// are dropped.
    pub fn sender(&self) -> mpsc::Sender<Value> {
        self.outgoing.clone()
    }
}

/// The `file://` address of a path.
pub fn path_to_uri(path: &Path) -> String {
    let mut uri = String::from("file://");
    for byte in path.to_string_lossy().bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                uri.push(byte as char);
            }
            other => uri.push_str(&format!("%{other:02X}")),
        }
    }
    uri
}

/// The path a `file://` address stands for.
pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let encoded = uri.strip_prefix("file://")?;
    let mut bytes = Vec::with_capacity(encoded.len());
    let mut rest = encoded.as_bytes();
    while let [first, tail @ ..] = rest {
        if *first == b'%' && tail.len() >= 2 {
            let hex = std::str::from_utf8(&tail[..2]).ok()?;
            bytes.push(u8::from_str_radix(hex, 16).ok()?);
            rest = &tail[2..];
        } else {
            bytes.push(*first);
            rest = tail;
        }
    }
    String::from_utf8(bytes).ok().map(PathBuf::from)
}

/// How a server counts the characters of a line. Servers that can count in
/// bytes are asked to, which is what the editor does; the rest count in
/// UTF-16 units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Encoding {
    Utf8,
    Utf16,
}

impl Encoding {
    /// Reads the encoding the server chose from its answer to `initialize`.
    pub fn from_capabilities(capabilities: &Value) -> Self {
        match capabilities["positionEncoding"].as_str() {
            Some("utf-8") => Encoding::Utf8,
            _ => Encoding::Utf16,
        }
    }

    /// A buffer offset as the protocol's `{line, character}`.
    pub fn position(self, buffer: &Buffer, offset: usize) -> Value {
        let position = buffer.offset_to_position(offset);
        let character = match self {
            Encoding::Utf8 => position.column,
            Encoding::Utf16 => {
                let line = buffer.line(position.line);
                line[..position.column].encode_utf16().count()
            }
        };
        json!({"line": position.line, "character": character})
    }

    /// The buffer offset of a `{line, character}`, clamped to the text.
    pub fn offset(self, buffer: &Buffer, position: &Value) -> usize {
        let line = position["line"].as_u64().unwrap_or(0) as usize;
        let character = position["character"].as_u64().unwrap_or(0) as usize;
        if line >= buffer.line_count() {
            return buffer.len();
        }
        let text = buffer.line(line);
        let column = match self {
            Encoding::Utf8 => {
                let mut column = character.min(text.len());
                while !text.is_char_boundary(column) {
                    column -= 1;
                }
                column
            }
            Encoding::Utf16 => {
                let mut units = 0;
                let mut column = text.len();
                for (index, ch) in text.char_indices() {
                    if units >= character {
                        column = index;
                        break;
                    }
                    units += ch.len_utf16();
                }
                column
            }
        };
        buffer.line_start(line) + column
    }
}

/// What geckon asks of a server when the conversation starts.
pub fn initialize_params(folder: &Path) -> Value {
    let name = folder
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    json!({
        "processId": std::process::id(),
        "clientInfo": {"name": "geckon"},
        "rootUri": path_to_uri(folder),
        "workspaceFolders": [{"uri": path_to_uri(folder), "name": name}],
        "capabilities": {
            "general": {"positionEncodings": ["utf-8", "utf-16"]},
            "textDocument": {
                "synchronization": {"didSave": true},
                "publishDiagnostics": {},
                "definition": {},
                "hover": {"contentFormat": ["plaintext", "markdown"]},
                "formatting": {},
                "rename": {},
                "references": {},
                "inlayHint": {},
                "signatureHelp": {
                    "signatureInformation": {
                        "parameterInformation": {"labelOffsetSupport": true},
                        "activeParameterSupport": true
                    }
                },
                "documentSymbol": {"hierarchicalDocumentSymbolSupport": true},
                // Fixes are wanted as edits, which the editor can apply
                // itself, rather than as commands for the server to run.
                "codeAction": {
                    "codeActionLiteralSupport": {
                        "codeActionKind": {
                            "valueSet": ["", "quickfix", "refactor", "refactor.extract",
                                "refactor.inline", "refactor.rewrite", "source"]
                        }
                    }
                },
                "completion": {
                    "completionItem": {
                        "snippetSupport": false,
                        "insertReplaceSupport": false,
                        // Edits that go with a completion, such as an import,
                        // are asked for when it is accepted.
                        "resolveSupport": {"properties": ["additionalTextEdits"]}
                    }
                }
            },
            "workspace": {
                "workspaceFolders": true,
                "configuration": true,
                "inlayHint": {"refreshSupport": true}
            }
        }
    })
}

/// A signature longer than this many bytes is cut short.
const MAX_SIGNATURE_BYTES: usize = 400;

/// The signature in an answer to `textDocument/signatureHelp`: the one the
/// server takes the call for, and the parameter the cursor is at in it.
pub fn signature(answer: &Value) -> Option<Signature> {
    let signatures = answer["signatures"].as_array()?;
    let chosen = answer["activeSignature"].as_u64().unwrap_or(0) as usize;
    let signature = signatures.get(chosen).or_else(|| signatures.first())?;
    // A line break takes as many bytes as the blank put in its place, so
    // that places in the label stay where they are.
    let mut label = signature["label"].as_str()?.replace(['\n', '\r', '\t'], " ");
    if label.trim().is_empty() {
        return None;
    }
    let active = signature["activeParameter"].as_u64().or_else(|| answer["activeParameter"].as_u64()).unwrap_or(0) as usize;
    let parameters = signature["parameters"].as_array().map(Vec::as_slice).unwrap_or_default();
    // A parameter is given as its place in the label, counted as UTF-16,
    // or as its text, which is looked for after those before it.
    let utf16_to_byte = |units: u64| {
        let mut left = units as usize;
        label
            .char_indices()
            .find(|(_, ch)| {
                let here = left == 0;
                left = left.saturating_sub(ch.len_utf16());
                here
            })
            .map_or(label.len(), |(index, _)| index)
    };
    let mut from = 0;
    let mut parameter = None;
    for (index, given) in parameters.iter().enumerate().take(active + 1) {
        let place = match &given["label"] {
            Value::Array(ends) => match (ends.first().and_then(Value::as_u64), ends.get(1).and_then(Value::as_u64)) {
                (Some(start), Some(end)) if start <= end => Some(utf16_to_byte(start)..utf16_to_byte(end)),
                _ => None,
            },
            Value::String(text) if !text.is_empty() => {
                label[from..].find(text.as_str()).map(|at| from + at..from + at + text.len())
            }
            _ => None,
        };
        if let Some(place) = &place {
            from = place.end;
        }
        if index == active {
            parameter = place;
        }
    }
    if label.len() > MAX_SIGNATURE_BYTES {
        let mut end = MAX_SIGNATURE_BYTES;
        while !label.is_char_boundary(end) {
            end -= 1;
        }
        label.truncate(end);
        label.push('…');
        parameter = parameter.filter(|parameter| parameter.end <= end);
    }
    Some(Signature { label, parameter })
}

/// A hint longer than this many characters is cut short.
const MAX_HINT_CHARS: usize = 48;

/// The hints in an answer to `textDocument/inlayHint`, in the editor's terms.
pub fn inlay_hints(encoding: Encoding, buffer: &Buffer, answer: &Value) -> Vec<InlayHint> {
    let hints = answer.as_array().map(Vec::as_slice).unwrap_or_default();
    hints
        .iter()
        .filter_map(|hint| {
            // The label is a text, or parts of one that each could be gone to.
            let label = match &hint["label"] {
                Value::String(label) => label.clone(),
                Value::Array(parts) => parts.iter().filter_map(|part| part["value"].as_str()).collect(),
                _ => return None,
            };
            let label: String = label.split_whitespace().collect::<Vec<_>>().join(" ");
            if label.is_empty() || !hint["position"].is_object() {
                return None;
            }
            let mut text = String::new();
            if hint["paddingLeft"] == true {
                text.push(' ');
            }
            if label.chars().count() > MAX_HINT_CHARS {
                text.extend(label.chars().take(MAX_HINT_CHARS - 1));
                text.push('…');
            } else {
                text.push_str(&label);
            }
            if hint["paddingRight"] == true {
                text.push(' ');
            }
            Some(InlayHint {
                offset: encoding.offset(buffer, &hint["position"]),
                text,
                // The name of a parameter belongs with the argument after it.
                leads: hint["kind"] == 2,
            })
        })
        .collect()
}

/// What kind of thing a symbol is, in a word, from the protocol's number.
pub fn symbol_kind(kind: u64) -> &'static str {
    match kind {
        2 | 3 | 4 => "module",
        5 => "class",
        6 => "method",
        7 | 8 => "field",
        9 => "constructor",
        10 => "enum",
        11 => "interface",
        12 => "fn",
        13 => "var",
        14 => "const",
        22 => "variant",
        23 => "struct",
        26 => "type",
        _ => "",
    }
}

/// A named thing in the code and where it is: the start of its name, as
/// the server gave it.
#[derive(Clone, Debug, PartialEq)]
pub struct SymbolPlace {
    /// What to show: the kind, the name, and what it is inside of.
    pub label: String,
    /// The file, if the answer named one; otherwise the file asked about.
    pub uri: Option<String>,
    /// The `{line, character}` its name starts at.
    pub start: Value,
}

/// The symbols in a server's answer. An outline of one file comes as a tree,
/// which is flattened with the nesting shown by indentation; a search
/// across the project comes as a flat list with a file for each entry.
pub fn symbols(answer: &Value) -> Vec<SymbolPlace> {
    fn add(symbol: &Value, depth: usize, places: &mut Vec<SymbolPlace>) {
        let Some(name) = symbol["name"].as_str() else {
            return;
        };
        let kind = symbol_kind(symbol["kind"].as_u64().unwrap_or(0));
        let named = if kind.is_empty() { name.to_string() } else { format!("{kind} {name}") };
        // A tree entry says where its name is; a flat entry has a location,
        // and names what it is inside of.
        let location = &symbol["location"];
        let (uri, start, label) = if location.is_null() {
            let range = if symbol["selectionRange"].is_null() { &symbol["range"] } else { &symbol["selectionRange"] };
            (None, range["start"].clone(), format!("{}{named}", "  ".repeat(depth)))
        } else {
            let label = match symbol["containerName"].as_str().filter(|container| !container.is_empty()) {
                Some(container) => format!("{named}  —  {container}"),
                None => named,
            };
            (location["uri"].as_str().map(str::to_string), location["range"]["start"].clone(), label)
        };
        places.push(SymbolPlace { label, uri, start });
        for child in symbol["children"].as_array().into_iter().flatten() {
            add(child, depth + 1, places);
        }
    }
    let mut places = Vec::new();
    for symbol in answer.as_array().into_iter().flatten() {
        add(symbol, 0, &mut places);
    }
    places
}

/// The text of a hover answer, whose `contents` is a string, an object with
/// a `value`, or a list of either. Markdown code fences are dropped, since
/// the pop-up shows plain text.
pub fn hover_text(contents: &Value) -> String {
    let parts: Vec<&str> = match contents {
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part.as_str().or(part["value"].as_str()))
            .collect(),
        other => other.as_str().or(other["value"].as_str()).into_iter().collect(),
    };
    let text = parts.join("\n\n");
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim_start().starts_with("```"))
        .collect();
    lines.join("\n").trim().to_string()
}

/// The edits in a server's list of `TextEdit`s, as byte ranges of `buffer`
/// and the text to put there.
pub fn text_edits(encoding: Encoding, buffer: &Buffer, edits: &Value) -> Vec<(std::ops::Range<usize>, String)> {
    edits
        .as_array()
        .into_iter()
        .flatten()
        .map(|edit| {
            let start = encoding.offset(buffer, &edit["range"]["start"]);
            let end = encoding.offset(buffer, &edit["range"]["end"]);
            (start..end.max(start), edit["newText"].as_str().unwrap_or_default().to_string())
        })
        .collect()
}

/// The files a `WorkspaceEdit` changes, each with its list of `TextEdit`s.
/// Servers send either a map from address to edits or a list of documents.
pub fn workspace_edits(edit: &Value) -> Vec<(PathBuf, Value)> {
    let mut files = Vec::new();
    if let Some(changes) = edit["changes"].as_object() {
        for (uri, edits) in changes {
            files.extend(uri_to_path(uri).map(|path| (path, edits.clone())));
        }
    }
    for change in edit["documentChanges"].as_array().into_iter().flatten() {
        let path = change["textDocument"]["uri"].as_str().and_then(uri_to_path);
        files.extend(path.map(|path| (path, change["edits"].clone())));
    }
    files
}

/// The plain text of a completion that was written as a snippet: tab stops
/// such as `$1` go, and placeholders such as `${1:name}` leave their text.
pub fn snippet_text(snippet: &str) -> String {
    let mut text = String::with_capacity(snippet.len());
    let mut chars = snippet.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => text.extend(chars.next()),
            '$' if chars.peek().is_some_and(char::is_ascii_digit) => {
                while chars.peek().is_some_and(char::is_ascii_digit) {
                    chars.next();
                }
            }
            '$' if chars.peek() == Some(&'{') => {
                chars.next();
                // The body up to the matching brace, which may nest.
                let mut body = String::new();
                let mut depth = 1;
                for inner in chars.by_ref() {
                    match inner {
                        '{' => depth += 1,
                        '}' => depth -= 1,
                        _ => {}
                    }
                    if depth == 0 {
                        break;
                    }
                    body.push(inner);
                }
                // "1:default" keeps its default; "1" and "1|a,b|" keep nothing.
                if let Some((_, default)) = body.split_once(':') {
                    text.push_str(&snippet_text(default));
                }
            }
            other => text.push(other),
        }
    }
    text
}

#[cfg(test)]
pub mod testing {
    use std::io::{BufReader, PipeReader, PipeWriter};

    use serde_json::Value;

    use super::{Connection, read_message, write_message};

    /// The server's end of a connection made of two pipes, for a test to
    /// play the server on.
    pub struct FakeServer {
        from_client: BufReader<PipeReader>,
        to_client: PipeWriter,
    }

    /// A connection for the client and the fake server at its other end.
    pub fn connect() -> (Connection, FakeServer) {
        let (from_client, to_server) = std::io::pipe().unwrap();
        let (from_server, to_client) = std::io::pipe().unwrap();
        let server = FakeServer {
            from_client: BufReader::new(from_client),
            to_client,
        };
        (Connection::new(from_server, to_server), server)
    }

    impl FakeServer {
        /// The next message from the client. Panics if the client hung up.
        pub fn receive(&mut self) -> Value {
            read_message(&mut self.from_client)
                .unwrap()
                .expect("the client closed the connection")
        }

        /// Waits for the next message with this method, skipping others.
        pub fn expect(&mut self, method: &str) -> Value {
            loop {
                let message = self.receive();
                if message["method"] == method {
                    return message;
                }
            }
        }

        pub fn send(&mut self, message: Value) {
            write_message(&mut self.to_client, &message).unwrap();
        }

        /// Answers the request `request` with `result`.
        pub fn reply(&mut self, request: &Value, result: Value) {
            self.send(serde_json::json!({"jsonrpc": "2.0", "id": request["id"], "result": result}));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_signature_is_read_with_the_parameter_the_cursor_is_at() {
        // Parameters given by their text are looked for one after another.
        let answer = json!({
            "signatures": [
                {"label": "fn other()"},
                {"label": "fn add(left: i32, right: i32) -> i32",
                    "parameters": [{"label": "left: i32"}, {"label": "right: i32"}]},
            ],
            "activeSignature": 1,
            "activeParameter": 1,
        });
        let read = signature(&answer).unwrap();
        assert_eq!(read.label, "fn add(left: i32, right: i32) -> i32");
        assert_eq!(&read.label[read.parameter.unwrap()], "right: i32");
        // Given as places, they are counted as UTF-16; the signature's own
        // say of which is the active one wins.
        let answer = json!({
            "signatures": [{"label": "печать(\n\tчто: str, 🙂: int)", "activeParameter": 1,
                "parameters": [{"label": [9, 17]}, {"label": [19, 26]}]}],
            "activeParameter": 0,
        });
        let read = signature(&answer).unwrap();
        assert_eq!(read.label, "печать(  что: str, 🙂: int)");
        assert_eq!(&read.label[read.parameter.unwrap()], "🙂: int");
        // The same name twice is two parameters, and one past the last is none.
        let twice = |active: u64| {
            let answer = json!({"signatures": [{"label": "f(x, x)", "parameters": [{"label": "x"}, {"label": "x"}]}], "activeParameter": active});
            signature(&answer).unwrap().parameter
        };
        assert_eq!((twice(0), twice(1), twice(2)), (Some(2..3), Some(5..6), None));
        // A long one is cut short, and with it a parameter beyond the cut.
        let long = format!("f({}, last)", "a".repeat(500));
        let read = signature(&json!({"signatures": [{"label": long, "parameters": [{"label": "a"}, {"label": "last"}]}], "activeParameter": 1})).unwrap();
        assert!(read.label.ends_with('…') && read.label.len() < 410 && read.parameter.is_none());
        // Nothing to show.
        assert_eq!(signature(&Value::Null), None);
        assert_eq!(signature(&json!({"signatures": []})), None);
        assert_eq!(signature(&json!({"signatures": [{"label": " "}]})), None);
    }

    #[test]
    fn hints_are_read_from_an_answer() {
        let buffer = Buffer::from_text("fn main() {\n    let total = add(1, 2);\n}\n");
        let answer = json!([
            {"position": {"line": 1, "character": 13}, "label": [{"value": ": "}, {"value": "i32"}], "kind": 1},
            {"position": {"line": 1, "character": 20}, "label": "left:", "kind": 2, "paddingRight": true},
            {"position": {"line": 2, "character": 1}, "label": "fn main", "paddingLeft": true},
            {"position": {"line": 0, "character": 0}, "label": "a\n  b ".repeat(30)},
            // Nothing to show, and nowhere to show it.
            {"position": {"line": 0, "character": 0}, "label": ""},
            {"label": "lost"},
        ]);
        let hints = inlay_hints(Encoding::Utf8, &buffer, &answer);
        let read: Vec<(usize, &str, bool)> = hints.iter().map(|hint| (hint.offset, hint.text.as_str(), hint.leads)).collect();
        assert_eq!(read[..3], [(25, ": i32", false), (32, "left: ", true), (40, " fn main", false)]);
        // A long one is cut short, and is one line whatever it was.
        assert_eq!((hints.len(), hints[3].text.chars().count()), (4, MAX_HINT_CHARS));
        assert!(hints[3].text.starts_with("a b a b") && hints[3].text.ends_with('…'));
        assert!(inlay_hints(Encoding::Utf8, &buffer, &Value::Null).is_empty());
    }

    #[test]
    fn messages_are_framed_by_their_length() {
        let mut wire = Vec::new();
        write_message(&mut wire, &json!({"id": 1, "text": "привет"})).unwrap();
        write_message(&mut wire, &json!({"id": 2})).unwrap();
        let text = String::from_utf8(wire.clone()).unwrap();
        // The length counts bytes, not characters.
        assert!(text.starts_with("Content-Length: 30\r\n\r\n{"), "{text}");

        let mut reader = BufReader::new(&wire[..]);
        assert_eq!(read_message(&mut reader).unwrap(), Some(json!({"id": 1, "text": "привет"})));
        assert_eq!(read_message(&mut reader).unwrap(), Some(json!({"id": 2})));
        assert_eq!(read_message(&mut reader).unwrap(), None);

        // Other headers and any capitalization are accepted.
        let other = b"Content-Type: application/vscode-jsonrpc\r\ncontent-length: 2\r\n\r\n{}";
        assert_eq!(read_message(&mut BufReader::new(&other[..])).unwrap(), Some(json!({})));
        assert!(read_message(&mut BufReader::new(&b"X: 1\r\n\r\n{}"[..])).is_err());
    }

    #[test]
    fn paths_and_addresses_convert_both_ways() {
        let path = Path::new("/Users/me/my project/файл.rs");
        let uri = path_to_uri(path);
        assert_eq!(uri, "file:///Users/me/my%20project/%D1%84%D0%B0%D0%B9%D0%BB.rs");
        assert_eq!(uri_to_path(&uri).as_deref(), Some(path));
        assert_eq!(uri_to_path("https://example.com/a.rs"), None);
        // Lowercase escapes, as some servers write them, are read too.
        assert_eq!(uri_to_path("file:///a%2fb").as_deref(), Some(Path::new("/a/b")));
    }

    #[test]
    fn positions_follow_the_servers_way_of_counting() {
        // "é" is two bytes and one UTF-16 unit; "😀" is four bytes and two units.
        let buffer = Buffer::from_text("let é = \"😀\";\nnext");
        let after_emoji = "let é = \"😀".len();
        assert_eq!(Encoding::Utf8.position(&buffer, after_emoji), json!({"line": 0, "character": 14}));
        assert_eq!(Encoding::Utf16.position(&buffer, after_emoji), json!({"line": 0, "character": 11}));
        for encoding in [Encoding::Utf8, Encoding::Utf16] {
            for offset in [0, 4, 6, after_emoji, buffer.len()] {
                let position = encoding.position(&buffer, offset);
                assert_eq!(encoding.offset(&buffer, &position), offset, "{encoding:?} {position}");
            }
        }
        // Positions past the text are pulled back into it.
        assert_eq!(Encoding::Utf16.offset(&buffer, &json!({"line": 0, "character": 999})), 16);
        assert_eq!(Encoding::Utf8.offset(&buffer, &json!({"line": 9, "character": 0})), buffer.len());
        // A position inside a character lands at its start.
        assert_eq!(Encoding::Utf8.offset(&buffer, &json!({"line": 0, "character": 5})), 4);

        assert_eq!(Encoding::from_capabilities(&json!({"positionEncoding": "utf-8"})), Encoding::Utf8);
        assert_eq!(Encoding::from_capabilities(&json!({})), Encoding::Utf16);
    }

    #[test]
    fn snippets_are_reduced_to_their_text() {
        assert_eq!(snippet_text("println!($0)"), "println!()");
        assert_eq!(snippet_text("for ${1:item} in ${2:items} {\n\t$0\n}"), "for item in items {\n\t\n}");
        assert_eq!(snippet_text("${1:fn ${2:name}()}"), "fn name()");
        assert_eq!(snippet_text("cost: \\$5"), "cost: $5");
        assert_eq!(snippet_text("${1|one,two|}"), "");
        assert_eq!(snippet_text("plain"), "plain");
    }

    #[test]
    fn hover_answers_come_in_several_shapes() {
        assert_eq!(hover_text(&json!("plain text")), "plain text");
        assert_eq!(hover_text(&json!({"kind": "markdown", "value": "```rust\nfn helper()\n```\n\nDoes the work."})), "fn helper()\n\nDoes the work.");
        assert_eq!(hover_text(&json!([{"language": "go", "value": "func helper()"}, "Notes."])), "func helper()\n\nNotes.");
        assert_eq!(hover_text(&Value::Null), "");
    }

    #[test]
    fn edits_from_a_server_become_ranges_of_the_buffer() {
        let buffer = Buffer::from_text("let é = 1;\nlet b = 2;\n");
        let edits = json!([
            {"range": {"start": {"line": 0, "character": 4}, "end": {"line": 0, "character": 5}}, "newText": "a"},
            {"range": {"start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 0}}, "newText": "// two\n"},
        ]);
        assert_eq!(
            text_edits(Encoding::Utf16, &buffer, &edits),
            [(4..6, "a".to_string()), (12..12, "// two\n".to_string())]
        );
        assert_eq!(text_edits(Encoding::Utf8, &buffer, &Value::Null), []);

        let by_map = json!({"changes": {"file:///a.rs": [{"newText": "x"}]}});
        let by_list = json!({"documentChanges": [{"textDocument": {"uri": "file:///b.rs", "version": 3}, "edits": []}]});
        assert_eq!(workspace_edits(&by_map), [(PathBuf::from("/a.rs"), json!([{"newText": "x"}]))]);
        assert_eq!(workspace_edits(&by_list), [(PathBuf::from("/b.rs"), json!([]))]);
    }

    #[test]
    fn symbols_come_as_a_tree_or_as_a_list() {
        let at = |line: u64| json!({"start": {"line": line, "character": 4}, "end": {"line": line, "character": 9}});
        let outline = json!([{"name": "Shape", "kind": 23, "range": at(0), "selectionRange": at(1), "children": [
            {"name": "area", "kind": 6, "range": at(3), "selectionRange": at(4)},
        ]}, {"name": "main", "kind": 12, "range": at(9)}]);
        let read = symbols(&outline);
        let labels: Vec<&str> = read.iter().map(|place| place.label.as_str()).collect();
        assert_eq!(labels, ["struct Shape", "  method area", "fn main"]);
        // The name's own place is preferred to the whole definition's.
        assert_eq!(read[0].start, json!({"line": 1, "character": 4}));
        assert_eq!(read[2].start, json!({"line": 9, "character": 4}));
        assert_eq!(read[0].uri, None);

        let found = json!([{"name": "area", "kind": 6, "containerName": "Shape",
            "location": {"uri": "file:///src/shape.rs", "range": at(4)}}]);
        let read = symbols(&found);
        assert_eq!(read[0].label, "method area  —  Shape");
        assert_eq!(read[0].uri.as_deref(), Some("file:///src/shape.rs"));
        assert_eq!(symbols(&Value::Null), []);
    }

    #[test]
    fn every_code_language_with_a_server_names_it() {
        assert_eq!(server_for("Rust").map(|(kind, id)| (kind.name, id)), Some(("rust-analyzer", "rust")));
        assert_eq!(server_for("TSX").map(|(kind, id)| (kind.name, id)), Some(("typescript-language-server", "typescriptreact")));
        assert_eq!(server_for("C++").map(|(_, id)| id), Some("cpp"));
        assert_eq!(server_for("Markdown"), None);
    }

    #[test]
    fn a_server_that_cannot_run_says_why() {
        // What rustup's stand-in prints when the real server is not installed.
        static STAND_IN: ServerKind = ServerKind {
            name: "rust-analyzer",
            commands: &[
                &["geckon-no-such-program"],
                &["sh", "-c", "echo \"error: Unknown binary 'rust-analyzer' in official toolchain\" >&2; exit 1"],
            ],
        };
        let (process, mut connection) = start(&STAND_IN, &std::env::temp_dir()).unwrap();
        // It exits without a word on the protocol's channel.
        let end = futures::executor::block_on(futures::StreamExt::next(&mut connection.incoming));
        assert_eq!(end, None);
        // Its error output is read on another thread, which may be a moment behind.
        let mut words = None;
        for _ in 0..200 {
            words = process.last_words();
            if words.is_some() {
                break;
            }
            thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(
            words.as_deref(),
            Some("rust-analyzer is not installed: run `rustup component add rust-analyzer`")
        );

        static MISSING: ServerKind = ServerKind {
            name: "gopls",
            commands: &[&["geckon-no-such-program"]],
        };
        let refusal = start(&MISSING, &std::env::temp_dir()).err();
        assert_eq!(refusal.as_deref(), Some("gopls is not installed"));
    }

    #[test]
    fn a_connection_carries_messages_both_ways() {
        let (mut connection, mut server) = testing::connect();
        connection.sender().send(json!({"method": "hello"})).unwrap();
        assert_eq!(server.receive(), json!({"method": "hello"}));
        server.send(json!({"method": "world"}));
        let received = futures::executor::block_on(futures::StreamExt::next(&mut connection.incoming));
        assert_eq!(received, Some(json!({"method": "world"})));
        // When the server goes away the stream of messages ends.
        drop(server);
        let end = futures::executor::block_on(futures::StreamExt::next(&mut connection.incoming));
        assert_eq!(end, None);
    }
}
