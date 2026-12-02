//! Language servers for the open files: one per language, started when a
//! file of that language is first opened.
//!
//! Each open file is kept in step with its server, which reports problems
//! back and answers where a name is defined and how a word could end.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use futures::StreamExt;
use futures::channel::oneshot;
use gpui::{App, Context, Entity, EntityId, Subscription, Task, WeakEntity, prelude::*};
use serde_json::{Value, json};

use crate::editor::{Completion, Diagnostic, Editor, EditorEvent, Severity};
use crate::lsp::{self, Connection, Encoding, Process, ServerKind};
use crate::project::{Project, ProjectEvent};
use crate::search::{FileMatch, FileMatches};

/// Edits are sent to the server once typing has paused this long, so that a
/// burst of keystrokes costs one message.
const SYNC_DELAY: Duration = Duration::from_millis(200);
/// More completions than this are not taken from one answer.
const MAX_COMPLETIONS: usize = 1000;
/// How often a question is asked again when the server says its answer was
/// overtaken by events, and how long to wait in between.
const RETRIES: usize = 4;
const RETRY_DELAY: Duration = Duration::from_millis(250);
/// The error a server gives for a request whose answer went stale while it
/// was being worked out, typically because the server was still loading.
const CONTENT_MODIFIED: i64 = -32801;

/// Starts a server of a kind in a folder. The real one launches a process;
/// tests hand out a connection to a fake.
type Start =
    dyn Fn(&'static ServerKind, &Path) -> Result<(Option<Process>, Connection), String> + Send + Sync;

struct Server {
    outgoing: mpsc::Sender<Value>,
    next_id: Cell<i64>,
    /// Requests the server has not answered yet.
    waiting: RefCell<HashMap<i64, oneshot::Sender<Value>>>,
    /// How the server counts characters; `None` until it has answered
    /// `initialize`, before which nothing else may be sent.
    encoding: Cell<Option<Encoding>>,
    /// What the server said it can do.
    capabilities: RefCell<Value>,
    _process: Option<Process>,
    _reader: Task<()>,
}

impl Server {
    fn notify(&self, method: &str, params: Value) {
        let message = json!({"jsonrpc": "2.0", "method": method, "params": params});
        self.outgoing.send(message).ok();
    }

    /// Sends a request. The answer is the whole response message, with
    /// either a `result` or an `error` in it.
    fn request(&self, method: &str, params: Value) -> oneshot::Receiver<Value> {
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        let (answer, answered) = oneshot::channel();
        self.waiting.borrow_mut().insert(id, answer);
        let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.outgoing.send(message).ok();
        answered
    }

    /// Sends a request and waits for its answer, asking again while the
    /// server says the answer went stale. A server gives that answer to
    /// whatever was in flight when the text changed or while it is still
    /// loading the project; the question itself was fine. `None` if the
    /// server has gone.
    fn ask(
        self: &Rc<Self>,
        executor: gpui::BackgroundExecutor,
        method: &'static str,
        params: Value,
    ) -> impl Future<Output = Option<Value>> + use<> {
        // The first try goes out now, in order with whatever is sent next.
        let first = self.request(method, params.clone());
        let server = self.clone();
        async move {
            let mut answer = first.await.ok()?;
            for _ in 0..RETRIES {
                if answer["error"]["code"].as_i64() != Some(CONTENT_MODIFIED) {
                    break;
                }
                executor.timer(RETRY_DELAY).await;
                answer = server.request(method, params.clone()).await.ok()?;
            }
            Some(answer)
        }
    }
}

/// An open file as its server knows it.
struct Document {
    editor: WeakEntity<Editor>,
    kind: &'static ServerKind,
    language_id: &'static str,
    path: PathBuf,
    uri: String,
    /// The version of the buffer the server has; `None` until the file has
    /// been opened with it.
    synced: Option<u64>,
    /// Counts the texts sent for this file, as the protocol asks.
    version: i64,
    was_dirty: bool,
    /// The pending send of edits made since `synced`.
    flush: Option<Task<()>>,
    /// The completion request in flight; a newer one replaces it.
    completion: Option<Task<()>>,
    /// The problems as the server reported them. It wants them back when
    /// asked how to fix them.
    reported: Vec<Value>,
    _subscriptions: [Subscription; 2],
}

pub struct LanguageServers {
    project: Entity<Project>,
    /// The folder the servers were started for.
    root: Option<PathBuf>,
    servers: HashMap<&'static str, Rc<Server>>,
    starting: HashSet<&'static str>,
    /// Servers that could not be started, or stopped, and why.
    failed: HashMap<&'static str, String>,
    documents: HashMap<EntityId, Document>,
    start: Arc<Start>,
    /// Where "go to definition" was asked from, most recent last.
    history: Vec<(PathBuf, usize)>,
}

impl LanguageServers {
    pub fn new(project: Entity<Project>, cx: &mut Context<Self>) -> Self {
        let start = |kind: &'static ServerKind, folder: &Path| {
            // Tests of the rest of the app must not launch real servers.
            if cfg!(test) {
                return Err(format!("{} is not started in tests", kind.name));
            }
            lsp::start(kind, folder).map(|(process, connection)| (Some(process), connection))
        };
        Self::with_start(project, Arc::new(start), cx)
    }

    fn with_start(project: Entity<Project>, start: Arc<Start>, cx: &mut Context<Self>) -> Self {
        cx.observe(&project, |this, _, cx| this.sync_tabs(cx)).detach();
        // Coming back to the window is a good moment to try again a server
        // that was missing: the user may just have installed it.
        cx.subscribe(&project, |this, _, event, cx| {
            if matches!(event, ProjectEvent::FilesChanged) {
                this.retry_failed(cx);
            }
        })
        .detach();
        let mut servers = Self {
            project,
            root: None,
            servers: HashMap::new(),
            starting: HashSet::new(),
            failed: HashMap::new(),
            documents: HashMap::new(),
            start,
            history: Vec::new(),
        };
        servers.sync_tabs(cx);
        servers
    }

    /// What the user should know about the server of the file on screen:
    /// that it is still starting, or why it is not there.
    pub fn status(&self, cx: &App) -> Option<String> {
        let editor = self.project.read(cx).active_editor()?;
        let document = self.documents.get(&editor.entity_id())?;
        let name = document.kind.name;
        if let Some(reason) = self.failed.get(name) {
            return Some(reason.clone());
        }
        let ready = self
            .servers
            .get(name)
            .is_some_and(|server| server.encoding.get().is_some());
        (!ready).then(|| format!("{name} is starting…"))
    }

    /// Gives the servers that could not be started, or that stopped, another
    /// chance.
    fn retry_failed(&mut self, cx: &mut Context<Self>) {
        if self.failed.is_empty() {
            return;
        }
        self.failed.clear();
        let wanted: Vec<(&'static ServerKind, PathBuf)> = self
            .documents
            .values()
            .map(|document| (document.kind, document.path.clone()))
            .collect();
        for (kind, path) in wanted {
            self.ensure_server(kind, &path, cx);
        }
        cx.notify();
    }

    /// Brings the set of files the servers know in line with the open tabs.
    fn sync_tabs(&mut self, cx: &mut Context<Self>) {
        let project = self.project.read(cx);
        let root = project.root().map(Path::to_path_buf);
        let tabs = project.tabs().to_vec();
        if root != self.root {
            // Another folder: the servers were started for the old one.
            self.root = root;
            self.documents.clear();
            self.servers.clear();
            self.starting.clear();
            self.failed.clear();
            self.history.clear();
        }

        let open: HashSet<EntityId> = tabs.iter().map(|tab| tab.entity_id()).collect();
        let closed: Vec<EntityId> = self
            .documents
            .keys()
            .filter(|id| !open.contains(id))
            .copied()
            .collect();
        for id in closed {
            self.close_document(id);
        }
        for editor in tabs {
            let id = editor.entity_id();
            let target = {
                let buffer = editor.read(cx).buffer();
                let server = buffer.language_name().and_then(lsp::server_for);
                buffer.path().map(Path::to_path_buf).zip(server)
            };
            // A file saved under another name is another file to the server.
            let unchanged = match (self.documents.get(&id), &target) {
                (Some(document), Some((path, (kind, _)))) => {
                    document.path == *path && std::ptr::eq(document.kind, *kind)
                }
                (None, None) => true,
                _ => false,
            };
            if unchanged {
                continue;
            }
            self.close_document(id);
            if let Some((path, (kind, language_id))) = target {
                self.open_document(&editor, path, kind, language_id, cx);
            }
        }
    }

    fn open_document(
        &mut self,
        editor: &Entity<Editor>,
        path: PathBuf,
        kind: &'static ServerKind,
        language_id: &'static str,
        cx: &mut Context<Self>,
    ) {
        let subscriptions = [
            cx.observe(editor, |this, editor, cx| this.buffer_changed(&editor, cx)),
            cx.subscribe(editor, |this, editor, event, cx| match event {
                EditorEvent::CompletionRequested => this.complete(&editor, cx),
                EditorEvent::DefinitionRequested => this.go_to_definition(&editor, cx),
                EditorEvent::HoverRequested(offset) => this.hover(&editor, *offset, cx),
                EditorEvent::CompletionAccepted(item) => this.finish_completion(&editor, item, cx),
                EditorEvent::FormatRequested => this.format(&editor, cx).detach(),
                _ => {}
            }),
        ];
        let id = editor.entity_id();
        self.documents.insert(
            id,
            Document {
                editor: editor.downgrade(),
                kind,
                language_id,
                uri: lsp::path_to_uri(&path),
                path: path.clone(),
                synced: None,
                version: 0,
                was_dirty: false,
                flush: None,
                completion: None,
                reported: Vec::new(),
                _subscriptions: subscriptions,
            },
        );
        self.ensure_server(kind, &path, cx);
        self.did_open(id, cx);
    }

    fn close_document(&mut self, id: EntityId) {
        let Some(document) = self.documents.remove(&id) else {
            return;
        };
        if let (Some(_), Some(server)) = (document.synced, self.servers.get(document.kind.name)) {
            server.notify("textDocument/didClose", json!({"textDocument": {"uri": document.uri}}));
        }
    }

    /// Starts the server of a kind unless it is running, starting, or has
    /// already failed.
    fn ensure_server(&mut self, kind: &'static ServerKind, file: &Path, cx: &mut Context<Self>) {
        let name = kind.name;
        if self.servers.contains_key(name) || self.starting.contains(name) || self.failed.contains_key(name) {
            return;
        }
        // Without an open folder the file's own folder is the workspace.
        let Some(folder) = self.root.clone().or_else(|| file.parent().map(Path::to_path_buf)) else {
            return;
        };
        self.starting.insert(name);
        let start = self.start.clone();
        let started = cx.background_spawn({
            let folder = folder.clone();
            async move { start(kind, &folder) }
        });
        cx.spawn(async move |this, cx| {
            let started = started.await;
            this.update(cx, |this, cx| {
                // The folder may have changed while the server was starting.
                if !this.starting.remove(name) || this.root.as_ref().is_some_and(|root| *root != folder) {
                    return;
                }
                match started {
                    Ok((process, connection)) => this.attach(kind, process, connection, &folder, cx),
                    Err(reason) => {
                        this.failed.insert(name, reason);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Takes up the conversation with a server that has just started.
    fn attach(
        &mut self,
        kind: &'static ServerKind,
        process: Option<Process>,
        connection: Connection,
        folder: &Path,
        cx: &mut Context<Self>,
    ) {
        let name = kind.name;
        let outgoing = connection.sender();
        let mut incoming = connection.incoming;
        let reader = cx.spawn(async move |this, cx| {
            while let Some(message) = incoming.next().await {
                if this.update(cx, |this, cx| this.on_message(name, message, cx)).is_err() {
                    return;
                }
            }
            // The server closed its side: it has exited or crashed.
            this.update(cx, |this, cx| {
                let reason = this
                    .servers
                    .remove(name)
                    .and_then(|server| server._process.as_ref()?.last_words())
                    .map_or(format!("{name} has stopped"), |words| {
                        if words.starts_with(name) { words } else { format!("{name} has stopped: {words}") }
                    });
                this.failed.insert(name, reason);
                for document in this.documents.values_mut() {
                    if document.kind.name == name {
                        document.synced = None;
                    }
                }
                cx.notify();
            })
            .ok();
        });
        let server = Rc::new(Server {
            outgoing,
            next_id: Cell::new(1),
            waiting: RefCell::default(),
            encoding: Cell::new(None),
            capabilities: RefCell::new(Value::Null),
            _process: process,
            _reader: reader,
        });
        let initialized = server.request("initialize", lsp::initialize_params(folder));
        self.servers.insert(name, server.clone());
        cx.spawn(async move |this, cx| {
            let Ok(answer) = initialized.await else {
                return;
            };
            this.update(cx, |this, cx| {
                let capabilities = &answer["result"]["capabilities"];
                server.encoding.set(Some(Encoding::from_capabilities(capabilities)));
                *server.capabilities.borrow_mut() = capabilities.clone();
                server.notify("initialized", json!({}));
                // Files opened while the server was starting are opened with it now.
                let waiting: Vec<EntityId> = this
                    .documents
                    .iter()
                    .filter(|(_, document)| document.kind.name == name)
                    .map(|(id, _)| *id)
                    .collect();
                for id in waiting {
                    this.did_open(id, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The server of a document and how it counts, once it is ready.
    fn ready_server(&self, id: EntityId) -> Option<(Rc<Server>, Encoding)> {
        let document = self.documents.get(&id)?;
        let server = self.servers.get(document.kind.name)?;
        Some((server.clone(), server.encoding.get()?))
    }

    fn did_open(&mut self, id: EntityId, cx: &mut Context<Self>) {
        let Some((server, _)) = self.ready_server(id) else {
            return;
        };
        let Some(document) = self.documents.get_mut(&id) else {
            return;
        };
        let Some(editor) = document.editor.upgrade() else {
            return;
        };
        if document.synced.is_some() {
            return;
        }
        let buffer = editor.read(cx).buffer();
        document.version += 1;
        document.synced = Some(buffer.version());
        document.was_dirty = buffer.is_dirty();
        server.notify(
            "textDocument/didOpen",
            json!({"textDocument": {
                "uri": document.uri,
                "languageId": document.language_id,
                "version": document.version,
                "text": buffer.text(),
            }}),
        );
    }

    /// An editor changed: its text, or just its cursor.
    fn buffer_changed(&mut self, editor: &Entity<Editor>, cx: &mut Context<Self>) {
        let id = editor.entity_id();
        let Some(document) = self.documents.get_mut(&id) else {
            return;
        };
        let Some(synced) = document.synced else {
            return;
        };
        let buffer = editor.read(cx).buffer();
        let (version, dirty) = (buffer.version(), buffer.is_dirty());
        let saved = document.was_dirty && !dirty;
        document.was_dirty = dirty;
        if version != synced && document.flush.is_none() {
            document.flush = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(SYNC_DELAY).await;
                this.update(cx, |this, cx| this.flush(id, cx)).ok();
            }));
        }
        if saved {
            // A save is when servers run their slower checks, such as a build.
            self.flush(id, cx);
            if let (Some((server, _)), Some(document)) = (self.ready_server(id), self.documents.get(&id)) {
                server.notify("textDocument/didSave", json!({"textDocument": {"uri": document.uri}}));
            }
        }
    }

    /// Sends the file's current text if the server has an older one.
    fn flush(&mut self, id: EntityId, cx: &mut Context<Self>) {
        let Some((server, _)) = self.ready_server(id) else {
            return;
        };
        let Some(document) = self.documents.get_mut(&id) else {
            return;
        };
        document.flush = None;
        let Some(editor) = document.editor.upgrade() else {
            return;
        };
        let buffer = editor.read(cx).buffer();
        if document.synced.is_none() || document.synced == Some(buffer.version()) {
            return;
        }
        document.version += 1;
        document.synced = Some(buffer.version());
        server.notify(
            "textDocument/didChange",
            json!({
                "textDocument": {"uri": document.uri, "version": document.version},
                // A change without a range replaces the whole text.
                "contentChanges": [{"text": buffer.text()}],
            }),
        );
    }

    fn on_message(&mut self, name: &'static str, message: Value, cx: &mut Context<Self>) {
        let Some(server) = self.servers.get(name).cloned() else {
            return;
        };
        let id = message.get("id").filter(|id| !id.is_null());
        match (id, message["method"].as_str()) {
            // The server asks something of the editor. It has to get an
            // answer, or it may wait for one for ever.
            (Some(id), Some(method)) => {
                let result = match method {
                    // No settings to give: one "nothing" per item asked about.
                    "workspace/configuration" => {
                        let items = message["params"]["items"].as_array().map_or(0, Vec::len);
                        Value::Array(vec![Value::Null; items])
                    }
                    _ => Value::Null,
                };
                let answer = json!({"jsonrpc": "2.0", "id": id, "result": result});
                server.outgoing.send(answer).ok();
            }
            (Some(id), None) => {
                let waiter = id.as_i64().and_then(|id| server.waiting.borrow_mut().remove(&id));
                if let Some(waiter) = waiter {
                    waiter.send(message).ok();
                }
            }
            (None, Some("textDocument/publishDiagnostics")) => {
                self.on_diagnostics(name, &message["params"], cx);
            }
            _ => {}
        }
    }

    fn on_diagnostics(&mut self, name: &'static str, params: &Value, cx: &mut Context<Self>) {
        let Some(encoding) = self.servers.get(name).and_then(|server| server.encoding.get()) else {
            return;
        };
        let Some(path) = params["uri"].as_str().and_then(lsp::uri_to_path) else {
            return;
        };
        let Some(document) = self
            .documents
            .values_mut()
            .find(|document| document.kind.name == name && document.path == path)
        else {
            return;
        };
        document.reported = params["diagnostics"].as_array().cloned().unwrap_or_default();
        let Some(editor) = document.editor.upgrade() else {
            return;
        };
        editor.update(cx, |editor, cx| {
            let buffer = editor.buffer();
            let diagnostics = params["diagnostics"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|diagnostic| Diagnostic {
                    range: encoding.offset(buffer, &diagnostic["range"]["start"])
                        ..encoding.offset(buffer, &diagnostic["range"]["end"]),
                    severity: match diagnostic["severity"].as_u64() {
                        Some(1) | None => Severity::Error,
                        Some(2) => Severity::Warning,
                        Some(_) => Severity::Info,
                    },
                    message: diagnostic["message"].as_str().unwrap_or_default().to_string(),
                })
                .collect();
            editor.set_diagnostics(diagnostics, cx);
        });
    }

    /// Asks the server how the word at the cursor could end.
    fn complete(&mut self, editor: &Entity<Editor>, cx: &mut Context<Self>) {
        let id = editor.entity_id();
        // The server has to know the letter that was just typed.
        self.flush(id, cx);
        let Some((server, encoding)) = self.ready_server(id) else {
            return;
        };
        let Some(document) = self.documents.get_mut(&id) else {
            return;
        };
        let (anchor, position) = {
            let editor = editor.read(cx);
            let cursor = editor.selected_range().end;
            (editor.completion_anchor(), encoding.position(editor.buffer(), cursor))
        };
        let answer = server.ask(
            cx.background_executor().clone(),
            "textDocument/completion",
            json!({"textDocument": {"uri": document.uri}, "position": position}),
        );
        let editor = editor.downgrade();
        document.completion = Some(cx.spawn(async move |_, cx| {
            let Some(answer) = answer.await else {
                return;
            };
            let items = completions(&answer["result"]);
            if !items.is_empty() {
                editor
                    .update(cx, |editor, cx| editor.show_completions(anchor, items, cx))
                    .ok();
            }
        }));
    }

    /// Asks the server where the name at the cursor is defined and goes there.
    fn go_to_definition(&mut self, editor: &Entity<Editor>, cx: &mut Context<Self>) {
        let id = editor.entity_id();
        self.flush(id, cx);
        let Some((server, encoding)) = self.ready_server(id) else {
            return;
        };
        let Some(document) = self.documents.get(&id) else {
            return;
        };
        let (cursor, position) = {
            let editor = editor.read(cx);
            let cursor = editor.selected_range().end;
            (cursor, encoding.position(editor.buffer(), cursor))
        };
        let answer = server.ask(
            cx.background_executor().clone(),
            "textDocument/definition",
            json!({"textDocument": {"uri": document.uri}, "position": position}),
        );
        let from = (document.path.clone(), cursor);
        cx.spawn(async move |this, cx| {
            let Some(answer) = answer.await else {
                return;
            };
            // One location, a list of them, or a list of links to them.
            let result = &answer["result"];
            let location = result.as_array().map_or(result, |list| list.first().unwrap_or(&Value::Null));
            let uri = location["uri"].as_str().or(location["targetUri"].as_str());
            let range = if location["range"].is_null() {
                &location["targetSelectionRange"]
            } else {
                &location["range"]
            };
            let Some(path) = uri.and_then(lsp::uri_to_path) else {
                return;
            };
            let start = range["start"].clone();
            this.update(cx, |this, cx| {
                let opened = this.project.update(cx, |project, cx| project.open(&path, cx));
                if let Ok(target) = opened {
                    this.history.push(from);
                    target.update(cx, |target, cx| {
                        let offset = encoding.offset(target.buffer(), &start);
                        target.select_range(offset..offset, cx);
                    });
                }
            })
            .ok();
        })
        .detach();
    }

    /// Asks the server what it knows about the name at `offset` and shows it.
    fn hover(&mut self, editor: &Entity<Editor>, offset: usize, cx: &mut Context<Self>) {
        let id = editor.entity_id();
        self.flush(id, cx);
        let Some((server, encoding)) = self.ready_server(id) else {
            return;
        };
        let Some(document) = self.documents.get(&id) else {
            return;
        };
        let position = encoding.position(editor.read(cx).buffer(), offset);
        let answer = server.ask(
            cx.background_executor().clone(),
            "textDocument/hover",
            json!({"textDocument": {"uri": document.uri}, "position": position}),
        );
        let editor = editor.downgrade();
        cx.spawn(async move |_, cx| {
            let Some(answer) = answer.await else {
                return;
            };
            let text = lsp::hover_text(&answer["result"]["contents"]);
            if !text.is_empty() {
                editor
                    .update(cx, |editor, cx| editor.show_hover(offset, &text, cx))
                    .ok();
            }
        })
        .detach();
    }

    /// A completion was accepted: applies the edits that belong with it,
    /// such as the import of what was completed. Servers usually hold those
    /// back until the item is "resolved".
    fn finish_completion(&mut self, editor: &Entity<Editor>, item: &Value, cx: &mut Context<Self>) {
        let id = editor.entity_id();
        let Some((server, encoding)) = self.ready_server(id) else {
            return;
        };
        let apply = move |editor: &WeakEntity<Editor>, item: &Value, cx: &mut gpui::AsyncApp| {
            editor
                .update(cx, |editor, cx| {
                    let edits = lsp::text_edits(encoding, editor.buffer(), &item["additionalTextEdits"]);
                    editor.apply_edits(edits, cx);
                })
                .ok();
        };
        let editor = editor.downgrade();
        let resolves = server.capabilities.borrow()["completionProvider"]["resolveProvider"] == true;
        if !item["additionalTextEdits"].is_null() || !resolves {
            let item = item.clone();
            cx.spawn(async move |_, cx| apply(&editor, &item, cx)).detach();
            return;
        }
        let answer = server.ask(cx.background_executor().clone(), "completionItem/resolve", item.clone());
        cx.spawn(async move |_, cx| {
            if let Some(answer) = answer.await {
                apply(&editor, &answer["result"], cx);
            }
        })
        .detach();
    }

    /// Has the server lay the file out. The task ends when the file has been
    /// changed, or at once if there is no server to ask.
    pub fn format(&mut self, editor: &Entity<Editor>, cx: &mut Context<Self>) -> Task<()> {
        let id = editor.entity_id();
        self.flush(id, cx);
        let (Some((server, encoding)), Some(document)) = (self.ready_server(id), self.documents.get(&id)) else {
            return Task::ready(());
        };
        if server.capabilities.borrow()["documentFormattingProvider"].is_null() {
            return Task::ready(());
        }
        let answer = server.ask(
            cx.background_executor().clone(),
            "textDocument/formatting",
            json!({
                "textDocument": {"uri": document.uri},
                "options": {"tabSize": 4, "insertSpaces": true},
            }),
        );
        let version = editor.read(cx).buffer().version();
        let editor = editor.downgrade();
        cx.spawn(async move |_, cx| {
            let Some(answer) = answer.await else {
                return;
            };
            editor
                .update(cx, |editor, cx| {
                    // The edits are for the text as it was sent; if the user
                    // has typed since, they no longer fit.
                    if editor.buffer().version() == version {
                        let edits = lsp::text_edits(encoding, editor.buffer(), &answer["result"]);
                        editor.apply_edits(edits, cx);
                    }
                })
                .ok();
        })
    }

    /// Whether a rename can be asked of the server of this file.
    pub fn can_rename(&self, editor: &Entity<Editor>) -> bool {
        self.ready_server(editor.entity_id())
            .is_some_and(|(server, _)| !server.capabilities.borrow()["renameProvider"].is_null())
    }

    /// Renames what the cursor is on, everywhere it is used. The files it
    /// touches are opened in tabs with the change in them, unsaved. The task
    /// reports how many files changed, or what went wrong.
    pub fn rename(
        &mut self,
        editor: &Entity<Editor>,
        new_name: &str,
        cx: &mut Context<Self>,
    ) -> Task<Result<usize, String>> {
        let id = editor.entity_id();
        // Unsaved edits in other tabs have to reach the server first.
        let open: Vec<EntityId> = self.documents.keys().copied().collect();
        for document in open {
            self.flush(document, cx);
        }
        let (Some((server, encoding)), Some(document)) = (self.ready_server(id), self.documents.get(&id)) else {
            return Task::ready(Err("No language server is running for this file.".to_string()));
        };
        let position = {
            let editor = editor.read(cx);
            encoding.position(editor.buffer(), editor.selected_range().end)
        };
        let answer = server.ask(
            cx.background_executor().clone(),
            "textDocument/rename",
            json!({"textDocument": {"uri": document.uri}, "position": position, "newName": new_name}),
        );
        let origin = document.path.clone();
        cx.spawn(async move |this, cx| {
            let answer = answer.await.ok_or_else(|| "The language server stopped.".to_string())?;
            if let Some(message) = answer["error"]["message"].as_str() {
                return Err(message.to_string());
            }
            this.update(cx, |this, cx| this.apply_workspace_edit(&answer["result"], encoding, &origin, cx))
                .map_err(|_| "The window was closed.".to_string())
        })
    }

    /// Applies edits a server asked for, in however many files. The files
    /// are opened in tabs with the edits in them, unsaved, and the tab on
    /// `origin` is shown again afterwards. Returns how many files changed.
    fn apply_workspace_edit(
        &mut self,
        edit: &Value,
        encoding: Encoding,
        origin: &Path,
        cx: &mut Context<Self>,
    ) -> usize {
        let mut changed = 0;
        for (path, edits) in lsp::workspace_edits(edit) {
            let opened = self.project.update(cx, |project, cx| project.open(&path, cx));
            let Ok(target) = opened else {
                continue;
            };
            target.update(cx, |target, cx| {
                let edits = lsp::text_edits(encoding, target.buffer(), &edits);
                target.apply_edits(edits, cx);
            });
            changed += 1;
        }
        self.project.update(cx, |project, cx| project.open(origin, cx)).ok();
        changed
    }

    /// Asks the server what can be done at the cursor, or with the selection:
    /// fixes for the problems there, and rewrites it knows.
    pub fn code_actions(&mut self, editor: &Entity<Editor>, cx: &mut Context<Self>) -> Task<Vec<CodeAction>> {
        let id = editor.entity_id();
        self.flush(id, cx);
        let (Some((server, encoding)), Some(document)) = (self.ready_server(id), self.documents.get(&id)) else {
            return Task::ready(Vec::new());
        };
        let (range, line) = {
            let editor = editor.read(cx);
            let (buffer, selection) = (editor.buffer(), editor.selected_range());
            let range = json!({
                "start": encoding.position(buffer, selection.start),
                "end": encoding.position(buffer, selection.end),
            });
            (range, buffer.offset_to_position(selection.end).line as u64)
        };
        // The server ties its fixes to the problems it reported on the line.
        let on_line: Vec<&Value> = document
            .reported
            .iter()
            .filter(|problem| {
                let range = &problem["range"];
                range["start"]["line"].as_u64() <= Some(line) && Some(line) <= range["end"]["line"].as_u64()
            })
            .collect();
        let answer = server.ask(
            cx.background_executor().clone(),
            "textDocument/codeAction",
            json!({
                "textDocument": {"uri": document.uri},
                "range": range,
                "context": {"diagnostics": on_line},
            }),
        );
        let origin = document.path.clone();
        cx.spawn(async move |_, _| {
            let Some(answer) = answer.await else {
                return Vec::new();
            };
            answer["result"]
                .as_array()
                .into_iter()
                .flatten()
                // Only actions that say what to change can be applied here.
                .filter(|action| action["edit"].is_object() && action["disabled"].is_null())
                .filter_map(|action| {
                    Some(CodeAction {
                        title: action["title"].as_str()?.to_string(),
                        edit: action["edit"].clone(),
                        encoding,
                        origin: origin.clone(),
                    })
                })
                .collect()
        })
    }

    /// Carries out an action the server offered. Returns how many files changed.
    pub fn apply_code_action(&mut self, action: &CodeAction, cx: &mut Context<Self>) -> usize {
        self.apply_workspace_edit(&action.edit, action.encoding, &action.origin, cx)
    }

    /// Asks the server where the name at the cursor is used. The answer is
    /// one match per use, with the line it is on, and the name itself.
    pub fn references(&mut self, editor: &Entity<Editor>, cx: &mut Context<Self>) -> Task<Option<(String, FileMatches)>> {
        let id = editor.entity_id();
        self.flush(id, cx);
        let (Some((server, encoding)), Some(document)) = (self.ready_server(id), self.documents.get(&id)) else {
            return Task::ready(None);
        };
        let (position, name) = {
            let editor = editor.read(cx);
            let (buffer, cursor) = (editor.buffer(), editor.selected_range().end);
            (encoding.position(buffer, cursor), buffer.slice(buffer.word_range(cursor)))
        };
        let answer = server.ask(
            cx.background_executor().clone(),
            "textDocument/references",
            json!({
                "textDocument": {"uri": document.uri},
                "position": position,
                "context": {"includeDeclaration": true},
            }),
        );
        cx.spawn(async move |this, cx| {
            let answer = answer.await?;
            // The uses, file by file, in the order the server gave the files.
            let mut files: Vec<(PathBuf, Vec<Value>)> = Vec::new();
            for location in answer["result"].as_array()? {
                let Some(path) = location["uri"].as_str().and_then(lsp::uri_to_path) else {
                    continue;
                };
                match files.iter_mut().find(|(file, _)| *file == path) {
                    Some((_, ranges)) => ranges.push(location["range"].clone()),
                    None => files.push((path, vec![location["range"].clone()])),
                }
            }
            let found = this
                .update(cx, |this, cx| {
                    let project = this.project.read(cx);
                    let mut found = FileMatches::default();
                    for (path, ranges) in files {
                        // A file open in a tab is read as it is there.
                        let open = project.tab_for_path(&path, cx).map(|tab| project.tabs()[tab].read(cx).text());
                        let Some(text) = open.or_else(|| std::fs::read_to_string(&path).ok()) else {
                            continue;
                        };
                        let buffer = crate::buffer::Buffer::from_text(&text);
                        let mut uses: Vec<std::ops::Range<usize>> = ranges
                            .iter()
                            .map(|range| encoding.offset(&buffer, &range["start"])..encoding.offset(&buffer, &range["end"]))
                            .collect();
                        uses.sort_by_key(|range| range.start);
                        let shown = PathBuf::from(project.display_path(&path));
                        for (line, column, text, range) in crate::search::line_matches(&text, &uses) {
                            found.matches.push(FileMatch {
                                path: shown.clone(),
                                line,
                                column,
                                text,
                                range,
                            });
                        }
                    }
                    found
                })
                .ok()?;
            Some((name, found))
        })
    }

    /// Returns to where "go to definition" was last asked from.
    pub fn go_back(&mut self, cx: &mut Context<Self>) {
        let Some((path, offset)) = self.history.pop() else {
            return;
        };
        let opened = self.project.update(cx, |project, cx| project.open(&path, cx));
        if let Ok(editor) = opened {
            editor.update(cx, |editor, cx| editor.select_range(offset..offset, cx));
        }
    }
}

/// Something a server offers to do to the code: a fix or a rewrite.
pub struct CodeAction {
    pub title: String,
    /// The edits it consists of, as the server wrote them.
    edit: Value,
    encoding: Encoding,
    /// The file it was asked for in.
    origin: PathBuf,
}

/// The completions in a server's answer, which is a list of items or an
/// object holding one.
fn completions(result: &Value) -> Vec<Completion> {
    let items = result.as_array().or(result["items"].as_array());
    items
        .into_iter()
        .flatten()
        .take(MAX_COMPLETIONS)
        .filter_map(|item| {
            // Some servers pad the label with a space where an icon would go.
            let label = item["label"].as_str()?.trim().to_string();
            let text = item["textEdit"]["newText"]
                .as_str()
                .or(item["insertText"].as_str())
                .unwrap_or(&label);
            // Format 2 is a snippet with tab stops, which geckon does not have.
            let insert_text = match item["insertTextFormat"].as_u64() {
                Some(2) => lsp::snippet_text(text),
                _ => text.to_string(),
            };
            let detail = item["detail"]
                .as_str()
                .or(item["labelDetails"]["detail"].as_str())
                .unwrap_or_default();
            Some(Completion {
                // Details can run to several lines; the menu has room for one.
                detail: detail.lines().next().unwrap_or_default().to_string(),
                insert_text,
                filter_text: item["filterText"].as_str().unwrap_or(&label).to_lowercase(),
                sort_text: item["sortText"].as_str().unwrap_or(&label).to_string(),
                source: item.clone(),
                label,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use gpui::TestAppContext;

    use super::*;
    use crate::lsp::testing::{FakeServer, connect};
    use crate::project::testing::TempProject;

    /// Lets the app run until `done` holds. The fake server is on a thread
    /// of its own, which the test executor does not wait for.
    fn wait_until(cx: &mut TestAppContext, mut done: impl FnMut(&mut TestAppContext) -> bool) {
        for _ in 0..500 {
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            cx.executor().advance_clock(SYNC_DELAY);
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("timed out");
    }

    /// Waits for a task whose answer comes from the fake server's thread.
    fn wait_for<T: 'static>(cx: &mut TestAppContext, task: Task<T>) -> T {
        let done = std::rc::Rc::new(std::cell::RefCell::new(None));
        cx.update(|cx| {
            let done = done.clone();
            cx.spawn(async move |_| {
                *done.borrow_mut() = Some(task.await);
            })
            .detach();
        });
        wait_until(cx, |_| done.borrow().is_some());
        done.borrow_mut().take().expect("just checked")
    }

    /// A project on `folder` with language servers that are fakes played by
    /// `script`, one run of it per server started.
    fn servers_with(
        folder: &TempProject,
        script: impl Fn(FakeServer) + Send + Sync + 'static,
        cx: &mut TestAppContext,
    ) -> (Entity<Project>, Entity<LanguageServers>) {
        let project = cx.new(|_| Project::new());
        project.update(cx, |project, cx| project.set_root(&folder.root, cx).unwrap());
        let script = Arc::new(script);
        let started = Arc::new(Mutex::new(Vec::new()));
        let start = move |kind: &'static ServerKind, _: &Path| {
            started.lock().unwrap().push(kind.name);
            let (connection, server) = connect();
            let script = script.clone();
            std::thread::spawn(move || script(server));
            Ok((None, connection))
        };
        let servers = cx.new(|cx| LanguageServers::with_start(project.clone(), Arc::new(start), cx));
        (project, servers)
    }

    fn initialize(server: &mut FakeServer) {
        let request = server.expect("initialize");
        assert!(request["params"]["rootUri"].as_str().unwrap().starts_with("file:///"));
        server.reply(&request, json!({"capabilities": {
            "positionEncoding": "utf-8",
            "completionProvider": {"resolveProvider": true},
            "documentFormattingProvider": true,
            "renameProvider": true,
        }}));
        server.expect("initialized");
    }

    #[gpui::test]
    fn a_file_is_kept_in_step_with_its_server_and_shows_its_problems(cx: &mut TestAppContext) {
        let folder = TempProject::new(&[("src/main.rs", "fn main() {\n    wrong();\n}\n"), ("notes.txt", "hi")]);
        let (project, servers) = servers_with(
            &folder,
            |mut server| {
                initialize(&mut server);
                let opened = server.expect("textDocument/didOpen");
                let document = &opened["params"]["textDocument"];
                assert_eq!(document["languageId"], "rust");
                assert_eq!(document["text"], "fn main() {\n    wrong();\n}\n");
                let uri = document["uri"].clone();
                // The server asks for settings before it reports anything.
                server.send(json!({"jsonrpc": "2.0", "id": 7, "method": "workspace/configuration",
                    "params": {"items": [{}, {}]}}));
                let settings = server.receive();
                assert_eq!(settings, json!({"jsonrpc": "2.0", "id": 7, "result": [null, null]}));
                server.send(json!({"jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": {
                    "uri": uri,
                    "diagnostics": [{
                        "range": {"start": {"line": 1, "character": 4}, "end": {"line": 1, "character": 9}},
                        "severity": 1,
                        "message": "cannot find function `wrong`",
                    }],
                }}));
                // An edit arrives as the whole new text, and a save is announced.
                let changed = server.expect("textDocument/didChange");
                assert_eq!(changed["params"]["contentChanges"][0]["text"], "fn main() {\n    right();\n}\n");
                assert_eq!(changed["params"]["textDocument"]["version"], 2);
                server.send(json!({"jsonrpc": "2.0", "method": "textDocument/publishDiagnostics",
                    "params": {"uri": uri, "diagnostics": []}}));
                server.expect("textDocument/didSave");
                server.expect("textDocument/didClose");
                // Kept open until the client hangs up.
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| server.receive()));
            },
            cx,
        );
        let editor = project.update(cx, |project, cx| {
            // A file in a language without a server starts nothing.
            project.open(&folder.path("notes.txt"), cx).unwrap();
            project.open(&folder.path("src/main.rs"), cx).unwrap()
        });
        cx.run_until_parked();
        assert_eq!(servers.read_with(cx, |servers, cx| servers.status(cx)).as_deref(), Some("rust-analyzer is starting…"));

        wait_until(cx, |cx| editor.read_with(cx, |editor, _| editor.problem_counts() == (1, 0)));
        assert_eq!(servers.read_with(cx, |servers, cx| servers.status(cx)), None);
        editor.update(cx, |editor, cx| {
            editor.go_to(2, 6, cx);
            assert_eq!(editor.diagnostic_at_cursor().unwrap().message, "cannot find function `wrong`");
            editor.replace(16..21, "right", cx);
        });
        wait_until(cx, |cx| editor.read_with(cx, |editor, _| editor.problem_counts() == (0, 0)));
        editor.update(cx, |editor, cx| editor.save(cx).unwrap());
        cx.run_until_parked();
        project.update(cx, |project, cx| project.close(1, cx));
        cx.run_until_parked();
        servers.read_with(cx, |servers, _| assert_eq!(servers.documents.len(), 0));
    }

    #[gpui::test]
    fn the_server_completes_words_and_finds_definitions(cx: &mut TestAppContext) {
        let folder = TempProject::new(&[("a.go", "package a\n\nfunc main() {\n\thelper()\n}\n"), ("b.go", "package a\n\nfunc helper() {}\n")]);
        let other = lsp::path_to_uri(&folder.path("b.go"));
        let (project, servers) = servers_with(
            &folder,
            move |mut server| {
                initialize(&mut server);
                server.expect("textDocument/didOpen");
                // A server that is still loading says its answer went stale;
                // the question comes again by itself.
                let asked = server.expect("textDocument/completion");
                server.send(json!({"jsonrpc": "2.0", "id": asked["id"],
                    "error": {"code": -32801, "message": "content modified"}}));
                let asked = server.expect("textDocument/completion");
                // The letter just typed has reached the server before the question.
                assert_eq!(asked["params"]["position"], json!({"line": 3, "character": 3}));
                server.reply(&asked, json!({"isIncomplete": false, "items": [
                    {"label": "hello", "detail": "func()", "sortText": "2"},
                    {"label": "helper", "insertText": "helper($0)", "insertTextFormat": 2, "sortText": "1"},
                    {"label": "main"},
                ]}));
                // Accepting the completion asks what else goes with it.
                let resolved = server.expect("completionItem/resolve");
                assert_eq!(resolved["params"]["label"], "helper");
                server.reply(&resolved, json!({"label": "helper", "additionalTextEdits": [{
                    "range": {"start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 0}},
                    "newText": "import \"fmt\"\n",
                }]}));
                let asked = server.expect("textDocument/hover");
                server.reply(&asked, json!({"contents": {"kind": "markdown", "value": "```go\nfunc helper()\n```"}}));
                let asked = server.expect("textDocument/formatting");
                server.reply(&asked, json!([{
                    "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}},
                    "newText": "// formatted\n",
                }]));
                let asked = server.expect("textDocument/rename");
                assert_eq!(asked["params"]["newName"], "assist");
                let whole_word = |line: u64, from: u64| json!({
                    "range": {"start": {"line": line, "character": from}, "end": {"line": line, "character": from + 6}},
                    "newText": "assist",
                });
                server.reply(&asked, json!({"changes": {
                    asked["params"]["textDocument"]["uri"].as_str().unwrap(): [whole_word(5, 1)],
                    other.as_str(): [whole_word(2, 5)],
                }}));
                let asked = server.expect("textDocument/references");
                assert_eq!(asked["params"]["context"]["includeDeclaration"], true);
                let own = asked["params"]["textDocument"]["uri"].clone();
                let name_at = |line: u64, from: u64| json!({"start": {"line": line, "character": from},
                    "end": {"line": line, "character": from + 6}});
                server.reply(&asked, json!([
                    {"uri": own, "range": name_at(5, 1)},
                    {"uri": other, "range": name_at(2, 5)},
                ]));
                let asked = server.expect("textDocument/codeAction");
                server.reply(&asked, json!([
                    {"title": "Add a comment", "kind": "quickfix", "edit": {"changes": {
                        own.as_str().unwrap(): [{"range": {"start": {"line": 0, "character": 0},
                            "end": {"line": 0, "character": 0}}, "newText": "// fixed\n"}],
                    }}},
                    // An action without edits cannot be applied by the editor.
                    {"title": "Run the server's own command", "command": {"command": "x"}},
                ]));
                // Stale again, this time for the definition.
                let asked = server.expect("textDocument/definition");
                server.send(json!({"jsonrpc": "2.0", "id": asked["id"],
                    "error": {"code": -32801, "message": "content modified"}}));
                let asked = server.expect("textDocument/definition");
                server.reply(&asked, json!([{"uri": other,
                    "range": {"start": {"line": 2, "character": 5}, "end": {"line": 2, "character": 11}}}]));
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| server.receive()));
            },
            cx,
        );
        let editor = project.update(cx, |project, cx| project.open(&folder.path("a.go"), cx).unwrap());
        wait_until(cx, |cx| servers.read_with(cx, |servers, cx| servers.status(cx).is_none()));

        // Typing a word asks for completions, and they come ranked.
        editor.update(cx, |editor, cx| {
            let start = "package a\n\nfunc main() {\n\t".len();
            editor.replace(start..start + "helper()".len(), "he", cx);
            cx.emit(EditorEvent::CompletionRequested);
        });
        wait_until(cx, |cx| editor.read_with(cx, |editor, _| editor.completion_view().is_some() || editor.has_completion_menu()));
        editor.update(cx, |editor, cx| {
            assert_eq!(editor.completion_labels(), ["helper", "hello"]);
            editor.accept_completion_for_test(cx);
            // The snippet's tab stop is gone from what was inserted.
            assert!(editor.text().contains("\thelper()\n"), "{}", editor.text());
        });
        // The import that belongs with the completion follows by itself.
        wait_until(cx, |cx| editor.read_with(cx, |editor, _| editor.text().contains("import \"fmt\"")));
        assert_eq!(
            editor.read_with(cx, |editor, _| editor.text()),
            "package a\nimport \"fmt\"\n\nfunc main() {\n\thelper()\n}\n"
        );

        // Documentation for the name under the cursor.
        editor.update(cx, |editor, cx| {
            editor.go_to(5, 3, cx);
            let cursor = editor.selected_range().end;
            cx.emit(EditorEvent::HoverRequested(cursor));
        });
        wait_until(cx, |cx| editor.read_with(cx, |editor, _| editor.has_hover()));

        // The formatter's edits land in the file.
        let formatted = servers.update(cx, |servers, cx| servers.format(&editor, cx));
        wait_until(cx, |cx| editor.read_with(cx, |editor, _| editor.text().starts_with("// formatted\n")));
        drop(formatted);

        // A rename changes every file that uses the name and leaves them open.
        editor.update(cx, |editor, cx| editor.go_to(6, 3, cx));
        assert!(servers.read_with(cx, |servers, _| servers.can_rename(&editor)));
        let renamed = servers.update(cx, |servers, cx| servers.rename(&editor, "assist", cx));
        wait_until(cx, |cx| editor.read_with(cx, |editor, _| editor.text().contains("\tassist()")));
        cx.run_until_parked();
        assert_eq!(cx.executor().block_test(renamed), Ok(2));
        let texts: Vec<String> = project.read_with(cx, |project, cx| {
            project.tabs().iter().map(|tab| tab.read(cx).text()).collect()
        });
        assert_eq!(texts[1], "package a\n\nfunc assist() {}\n");
        assert_eq!(project.read_with(cx, |project, _| project.active_index()), Some(0));

        // The uses of a name come back as lines to show, file by file.
        let uses = servers.update(cx, |servers, cx| servers.references(&editor, cx));
        cx.run_until_parked();
        let uses = wait_for(cx, uses).expect("references");
        assert_eq!(uses.0, "assist");
        let lines: Vec<String> = uses
            .1
            .matches
            .iter()
            .map(|found| format!("{}:{} {}", found.path.display(), found.line, found.text))
            .collect();
        assert_eq!(lines, ["a.go:6 assist()", "b.go:3 func assist() {}"]);

        // A fix the server offers is applied when chosen.
        let actions = servers.update(cx, |servers, cx| servers.code_actions(&editor, cx));
        let actions = wait_for(cx, actions);
        let titles: Vec<&str> = actions.iter().map(|action| action.title.as_str()).collect();
        assert_eq!(titles, ["Add a comment"]);
        assert_eq!(servers.update(cx, |servers, cx| servers.apply_code_action(&actions[0], cx)), 1);
        assert!(editor.read_with(cx, |editor, _| editor.text().starts_with("// fixed\n// formatted\n")));

        // Going to the definition shows the other file at the name.
        editor.update(cx, |editor, cx| {
            editor.go_to(7, 3, cx);
            cx.emit(EditorEvent::DefinitionRequested);
        });
        wait_until(cx, |cx| project.read_with(cx, |project, _| project.active_index() == Some(1)));
        let target = project.read_with(cx, |project, _| project.active_editor().unwrap().clone());
        assert_eq!(target.read_with(cx, |editor, _| editor.cursor_line_and_column()), (3, 6));
        // And going back returns to where the question was asked.
        servers.update(cx, |servers, cx| servers.go_back(cx));
        assert_eq!(project.read_with(cx, |project, _| project.active_index()), Some(0));
        assert_eq!(editor.read_with(cx, |editor, _| editor.cursor_line_and_column()), (7, 3));
    }

    #[gpui::test]
    fn a_missing_server_is_tried_again_when_the_window_comes_back(cx: &mut TestAppContext) {
        use std::sync::atomic::{AtomicBool, Ordering};
        let folder = TempProject::new(&[("main.rs", "fn main() {}\n")]);
        let project = cx.new(|_| Project::new());
        project.update(cx, |project, cx| project.set_root(&folder.root, cx).unwrap());
        let installed = Arc::new(AtomicBool::new(false));
        let start = {
            let installed = installed.clone();
            move |kind: &'static ServerKind, _: &Path| {
                if !installed.load(Ordering::Relaxed) {
                    return Err(format!("{} is not installed", kind.name));
                }
                let (connection, mut server) = connect();
                std::thread::spawn(move || {
                    initialize(&mut server);
                    server.expect("textDocument/didOpen");
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| server.receive()));
                });
                Ok((None, connection))
            }
        };
        let servers = cx.new(|cx| LanguageServers::with_start(project.clone(), Arc::new(start), cx));
        project.update(cx, |project, cx| project.open(&folder.path("main.rs"), cx).unwrap());
        cx.run_until_parked();
        let status = |cx: &mut TestAppContext| servers.read_with(cx, |servers, cx| servers.status(cx));
        assert_eq!(status(cx).as_deref(), Some("rust-analyzer is not installed"));

        // Nothing changes by itself; once the server is there, the next
        // return to the window finds it and opens the file with it.
        installed.store(true, Ordering::Relaxed);
        project.update(cx, |project, cx| project.files_changed(cx));
        wait_until(cx, |cx| status(cx).is_none());
        servers.read_with(cx, |servers, _| {
            assert!(servers.documents.values().all(|document| document.synced.is_some()));
        });
    }

    fn real_servers(folder: &TempProject, cx: &mut TestAppContext) -> (Entity<Project>, Entity<LanguageServers>) {
        cx.executor().allow_parking();
        let project = cx.new(|_| Project::new());
        project.update(cx, |project, cx| project.set_root(&folder.root, cx).unwrap());
        let start = |kind: &'static ServerKind, folder: &Path| {
            lsp::start(kind, folder).map(|(process, connection)| (Some(process), connection))
        };
        let servers = cx.new(|cx| LanguageServers::with_start(project.clone(), Arc::new(start), cx));
        (project, servers)
    }

    /// Lets the app run for up to two minutes until `done` holds.
    fn wait_long(
        what: &str,
        servers: &Entity<LanguageServers>,
        cx: &mut TestAppContext,
        mut done: impl FnMut(&mut TestAppContext) -> bool,
    ) {
        for _ in 0..1200 {
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            cx.executor().advance_clock(SYNC_DELAY);
            std::thread::sleep(Duration::from_millis(100));
        }
        let status = servers.read_with(cx, |servers, cx| servers.status(cx));
        panic!("timed out waiting for {what}; server status: {status:?}");
    }

    /// Talks to the real clangd, which macOS ships with its developer
    /// tools. It launches a process, so it runs only when asked for by name:
    /// `cargo test real_clangd -- --ignored`.
    #[gpui::test]
    #[ignore]
    fn real_clangd_reports_completes_and_finds(cx: &mut TestAppContext) {
        let folder = TempProject::new(&[(
            "main.c",
            "int helper_function(void) { return 1; }\n\nint main(void) {\n    helper_function();\n    int broken = ;\n    return 0;\n}\n",
        )]);
        let (project, servers) = real_servers(&folder, cx);
        let editor = project.update(cx, |project, cx| project.open(&folder.path("main.c"), cx).unwrap());

        wait_long("a diagnostic", &servers, cx, |cx| editor.read_with(cx, |editor, _| editor.problem_counts().0 > 0));
        let (line, message) = editor.update(cx, |editor, cx| {
            editor.go_to_problem(true, cx);
            (editor.cursor_line_and_column().0, editor.diagnostic_at_cursor().unwrap().message.clone())
        });
        println!("diagnostic on line {line}: {message}");
        assert_eq!(line, 5);

        // Completing "helper_f" offers the function.
        editor.update(cx, |editor, cx| {
            let start = editor.text().find("    helper_function();").unwrap() + 4;
            editor.replace(start..start + "helper_function".len(), "helper_f", cx);
            cx.emit(EditorEvent::CompletionRequested);
        });
        wait_long("completions", &servers, cx, |cx| editor.read_with(cx, |editor, _| editor.has_completion_menu()));
        let labels = editor.read_with(cx, |editor, _| editor.completion_labels());
        println!("completions: {labels:?}");
        assert!(labels.iter().any(|label| label.contains("helper_function")), "{labels:?}");
        editor.update(cx, |editor, cx| {
            editor.accept_completion_for_test(cx);
            println!("after accepting: {:?}", editor.text().lines().nth(3));
            // Then to its definition, on the first line.
            editor.go_to(4, 8, cx);
            cx.emit(EditorEvent::DefinitionRequested);
        });
        wait_long("the definition", &servers, cx, |cx| editor.read_with(cx, |editor, _| editor.cursor_line_and_column().0 == 1));
        assert_eq!(editor.read_with(cx, |editor, _| editor.cursor_line_and_column()), (1, 5));
    }

    /// Talks to the real rust-analyzer. It launches a process and needs the
    /// Rust toolchain, so it runs only when asked for by name:
    /// `cargo test real_rust_analyzer -- --ignored`.
    #[gpui::test]
    #[ignore]
    fn real_rust_analyzer_reports_completes_and_finds(cx: &mut TestAppContext) {
        let folder = TempProject::new(&[
            ("Cargo.toml", "[package]\nname = \"probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
            (
                "src/main.rs",
                "fn helper_function() {}\n\nfn main() {\n    helper_function();\n    let broken = ;\n}\n",
            ),
        ]);
        let (project, servers) = real_servers(&folder, cx);
        let editor = project.update(cx, |project, cx| project.open(&folder.path("src/main.rs"), cx).unwrap());

        // The syntax error is reported without a build.
        wait_long("a diagnostic", &servers, cx, |cx| editor.read_with(cx, |editor, _| editor.problem_counts().0 > 0));
        let (line, message) = editor.update(cx, |editor, cx| {
            editor.go_to_problem(true, cx);
            (editor.cursor_line_and_column().0, editor.diagnostic_at_cursor().unwrap().message.clone())
        });
        println!("diagnostic on line {line}: {message}");
        assert_eq!(line, 5);

        editor.update(cx, |editor, cx| {
            let start = editor.text().find("    helper_function();").unwrap() + 4;
            editor.replace(start..start + "helper_function".len(), "helper_f", cx);
            cx.emit(EditorEvent::CompletionRequested);
        });
        wait_long("completions", &servers, cx, |cx| editor.read_with(cx, |editor, _| editor.has_completion_menu()));
        let labels = editor.read_with(cx, |editor, _| editor.completion_labels());
        println!("completions: {labels:?}");
        assert!(labels.iter().any(|label| label.contains("helper_function")), "{labels:?}");
        editor.update(cx, |editor, cx| {
            editor.accept_completion_for_test(cx);
            println!("after accepting: {:?}", editor.text().lines().nth(3));
            editor.go_to(4, 8, cx);
            cx.emit(EditorEvent::DefinitionRequested);
        });
        wait_long("the definition", &servers, cx, |cx| editor.read_with(cx, |editor, _| editor.cursor_line_and_column().0 == 1));
        assert_eq!(editor.read_with(cx, |editor, _| editor.cursor_line_and_column()), (1, 4));
    }

    #[test]
    fn completions_are_read_from_either_shape_of_answer() {
        let list = json!([{"label": "alpha", "detail": "fn()\nmore"}, {"label": "Beta", "filterText": "beta_filter",
            "textEdit": {"newText": "beta()"}}, {"detail": "no label"}]);
        let read = completions(&list);
        assert_eq!(read.len(), 2);
        assert_eq!((read[0].label.as_str(), read[0].detail.as_str(), read[0].insert_text.as_str()), ("alpha", "fn()", "alpha"));
        assert_eq!((read[1].insert_text.as_str(), read[1].filter_text.as_str()), ("beta()", "beta_filter"));
        assert_eq!(completions(&json!({"items": [{"label": "x"}]})).len(), 1);
        assert_eq!(completions(&Value::Null), []);
    }
}
