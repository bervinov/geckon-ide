//! Debugging: the program of the open folder run under a debugger, stopped
//! at the breakpoints set in the editor, and looked into while it stands.
//!
//! The debugger itself is another program, a debug adapter, spoken to in
//! the Debug Adapter Protocol: messages framed as a language server's are,
//! but requests, responses and events of their own. What to run comes from
//! `.geckon/debug.json` in the folder, or, in a Cargo project without one,
//! from the project's own programs.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use futures::StreamExt;
use futures::channel::oneshot;
use gpui::{Context, Entity, EntityId, EventEmitter, Subscription, Task, WeakEntity, prelude::*};
use serde_json::{Map, Value, json};

use crate::command;
use crate::editor::{Editor, EditorEvent, Terms};
use crate::lsp::{self, Connection};
use crate::project::Project;

mod agent;

/// How long a build may take before it is given up.
const BUILD_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// A start that has taken this long is probably waiting for the user: the
/// system asks before it lets one program take hold of another.
const SLOW_START: Duration = Duration::from_secs(4);
/// How long an adapter has to end the program when told to, before it is
/// stopped itself.
const GOODBYE: Duration = Duration::from_secs(2);
/// No more frames of a stack than this are asked for.
const MAX_FRAMES: usize = 100;
/// No more of what a variable holds than this is listed under it.
const MAX_CHILDREN: usize = 200;
/// The most of a value that is kept, in characters.
const MAX_VALUE_CHARS: usize = 400;
/// How many lines of what the program printed are kept: the last.
const MAX_OUTPUT_LINES: usize = 2_000;
/// How much of what an adapter writes to its error output is kept: the end.
const KEPT_ERROR_BYTES: usize = 2_000;

/// What a new file of configurations holds: the shape of one.
pub const TEMPLATE: &str = r#"{
  "configurations": [
    {
      "name": "Debug the program",
      "adapter": "lldb",
      "build": "make",
      "program": "build/app",
      "args": [],
      "cwd": "."
    }
  ]
}
"#;

/// The file in a folder that says what to debug there.
pub fn config_file(root: &Path) -> PathBuf {
    root.join(".geckon").join("debug.json")
}

/// The program that is a debug adapter, and what it is started with.
#[derive(Clone, Debug, PartialEq)]
pub struct Adapter {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
}

impl Adapter {
    /// The adapters geckon knows how to start without being told.
    fn known(name: &str) -> Option<Adapter> {
        let (command, args): (&str, &[&str]) = match name {
            "lldb" => ("lldb-dap", &[]),
            "debugpy" => ("python3", &["-m", "debugpy.adapter"]),
            _ => return None,
        };
        Some(Adapter {
            name: name.to_string(),
            command: command.to_string(),
            args: args.iter().map(|arg| arg.to_string()).collect(),
        })
    }
}

/// One way of running the program under a debugger.
#[derive(Clone, Debug, PartialEq)]
pub struct Launch {
    pub name: String,
    pub adapter: Adapter,
    /// A command to run first, in the folder, that makes the program.
    pub build: Option<String>,
    /// `launch` to start the program, `attach` to take hold of a running one.
    pub request: String,
    /// What the adapter is told along with the request, as it wants it.
    pub arguments: Value,
    /// Kinds of error to stop the program at besides those the adapter
    /// stops at unasked, by the names the adapter has for them.
    pub exceptions: Vec<String>,
}

/// The ways of debugging a file of configurations describes. Paths in it
/// are taken from the folder, as is `${workspaceFolder}`.
pub fn parse_config(text: &str, root: &Path) -> Result<Vec<Launch>, String> {
    let file: Value = serde_json::from_str(text).map_err(|cause| format!("debug.json could not be read: {cause}"))?;
    let listed = file["configurations"].as_array().ok_or("debug.json has no \"configurations\" list")?;
    let mut adapters: HashMap<String, Adapter> = HashMap::new();
    for (name, adapter) in file["adapters"].as_object().into_iter().flatten() {
        let command = adapter["command"].as_str().map(str::trim).filter(|command| !command.is_empty());
        let command = command.ok_or_else(|| format!("the adapter {name} has no \"command\""))?;
        let args = adapter["args"].as_array().into_iter().flatten().filter_map(|arg| arg.as_str().map(str::to_string));
        adapters.insert(name.clone(), Adapter { name: name.clone(), command: command.to_string(), args: args.collect() });
    }
    let folder = root.to_string_lossy();
    let mut launches = Vec::new();
    for (index, configuration) in listed.iter().enumerate() {
        let Some(given) = configuration.as_object() else {
            return Err(format!("configuration {} of debug.json is not an object", index + 1));
        };
        let said = |key: &str| given.get(key).and_then(Value::as_str).map(str::trim).filter(|said| !said.is_empty());
        let name = said("name").map_or_else(|| format!("Configuration {}", index + 1), str::to_string);
        let adapter = said("adapter").unwrap_or("lldb");
        let adapter = adapters
            .get(adapter)
            .cloned()
            .or_else(|| Adapter::known(adapter))
            .ok_or_else(|| format!("{name}: there is no adapter named {adapter}; say how to start it under \"adapters\""))?;
        let request = said("request").unwrap_or("launch");
        if !matches!(request, "launch" | "attach") {
            return Err(format!("{name}: \"request\" is launch or attach, not {request}"));
        }
        // The rest is the adapter's own business.
        let mut arguments: Map<String, Value> = given
            .iter()
            .filter(|(key, _)| !matches!(key.as_str(), "name" | "adapter" | "build" | "request" | "exceptions"))
            .map(|(key, value)| (key.clone(), in_folder(value, &folder)))
            .collect();
        for key in ["program", "cwd"] {
            if let Some(path) = arguments.get(key).and_then(Value::as_str) {
                arguments.insert(key.to_string(), json!(root.join(path)));
            }
        }
        arguments.entry("cwd").or_insert_with(|| json!(root));
        launches.push(Launch {
            name,
            adapter,
            build: said("build").map(str::to_string),
            request: request.to_string(),
            arguments: Value::Object(arguments),
            exceptions: given.get("exceptions").and_then(Value::as_array).into_iter().flatten().filter_map(|kind| kind.as_str().map(str::to_string)).collect(),
        });
    }
    if launches.is_empty() {
        return Err("debug.json lists no configurations".to_string());
    }
    Ok(launches)
}

/// A value of a configuration with the folder put where it is asked for.
fn in_folder(value: &Value, folder: &str) -> Value {
    match value {
        Value::String(text) => json!(text.replace("${workspaceFolder}", folder)),
        Value::Array(items) => items.iter().map(|item| in_folder(item, folder)).collect(),
        Value::Object(fields) => fields.iter().map(|(key, field)| (key.clone(), in_folder(field, folder))).collect(),
        other => other.clone(),
    }
}

/// The programs of a Cargo project, each a way of debugging, from what
/// `cargo metadata` says of it. Those of the folder's own package are first.
fn cargo_launches(metadata: &Value, root: &Path) -> Vec<Launch> {
    let Some(target) = metadata["target_directory"].as_str().map(PathBuf::from) else {
        return Vec::new();
    };
    let own = root.join("Cargo.toml");
    let mut packages: Vec<&Value> = metadata["packages"].as_array().into_iter().flatten().collect();
    packages.sort_by_key(|package| package["manifest_path"].as_str().map(Path::new) != Some(own.as_path()));
    let mut launches = Vec::new();
    for package in packages {
        let Some(package_name) = package["name"].as_str() else {
            continue;
        };
        let mut programs: Vec<&str> = package["targets"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|target| target["kind"].as_array().is_some_and(|kinds| kinds.iter().any(|kind| kind == "bin")))
            .filter_map(|target| target["name"].as_str())
            .collect();
        // The one `cargo run` would start leads.
        programs.sort_by_key(|program| package["default_run"].as_str() != Some(*program));
        for program in programs {
            launches.push(Launch {
                name: format!("Debug {program}"),
                adapter: Adapter::known("lldb").expect("a known adapter"),
                build: Some(format!("cargo build --package {package_name} --bin {program}")),
                request: "launch".to_string(),
                arguments: json!({"program": target.join("debug").join(program), "args": [], "cwd": root}),
                exceptions: Vec::new(),
            });
        }
    }
    launches
}

/// The command that teaches LLDB to show Rust's own types, a string as its
/// text and a vector as what is in it, where the compiler brought the
/// means along. Blocks while it asks the compiler where it lives.
fn rust_formatters(root: &Path) -> Option<String> {
    let rustc = lsp::find_program("rustc")?;
    let asked = Command::new(rustc)
        .args(["--print", "sysroot"])
        .current_dir(root)
        .env("PATH", lsp::login_path())
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|asked| asked.status.success())?;
    let script = Path::new(String::from_utf8_lossy(&asked.stdout).trim()).join("lib/rustlib/etc/lldb_lookup.py");
    let script = script.to_str().filter(|script| !script.contains(['"', '\\']))?;
    Path::new(script).is_file().then(|| format!("command script import \"{script}\""))
}

/// The ways of debugging what is in a folder. Blocks while it asks Cargo,
/// so it is called off the main thread.
fn find_launches(root: &Path) -> Result<Vec<Launch>, String> {
    let file = config_file(root);
    if file.is_file() {
        let text = std::fs::read_to_string(&file).map_err(|cause| format!("debug.json could not be read: {cause}"))?;
        return parse_config(&text, root);
    }
    let nothing = "Nothing here says what to debug. This is not a Cargo project with a program in it: \
        describe what to run in .geckon/debug.json (Debug: Open Configurations).";
    if !root.join("Cargo.toml").is_file() {
        return Err(nothing.to_string());
    }
    let cargo = lsp::find_program("cargo").ok_or("cargo is not installed, so the project cannot be built")?;
    let asked = Command::new(cargo)
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .current_dir(root)
        .env("PATH", lsp::login_path())
        .stdin(Stdio::null())
        .output()
        .map_err(|cause| format!("cargo could not be asked about the project: {cause}"))?;
    if !asked.status.success() {
        let said = String::from_utf8_lossy(&asked.stderr);
        return Err(format!("cargo could not read the project: {}", said.lines().last().unwrap_or_default().trim()));
    }
    let metadata: Value = serde_json::from_slice(&asked.stdout).map_err(|cause| format!("cargo's answer could not be read: {cause}"))?;
    let mut launches = cargo_launches(&metadata, root);
    if let Some(import) = rust_formatters(root) {
        for launch in &mut launches {
            launch.arguments["initCommands"] = json!([import]);
        }
    }
    if launches.is_empty() { Err(nothing.to_string()) } else { Ok(launches) }
}

/// The process of an adapter. It is killed, with whatever it started, when
/// this is dropped.
pub struct AdapterProcess {
    child: Child,
    errors: Arc<Mutex<String>>,
}

impl AdapterProcess {
    /// The last thing the adapter wrote to its error output.
    fn last_words(&self) -> Option<String> {
        let errors = self.errors.lock().ok()?;
        let line = errors.lines().rev().find(|line| !line.trim().is_empty())?.trim();
        Some(line.chars().take(300).collect())
    }
}

impl Drop for AdapterProcess {
    fn drop(&mut self) {
        // A negative id addresses the process group, which is the adapter's own.
        Command::new("/bin/kill")
            .args(["-TERM", "--", &format!("-{}", self.child.id())])
            .stderr(Stdio::null())
            .status()
            .ok();
        self.child.kill().ok();
        self.child.wait().ok();
    }
}

/// Where the program of an adapter is. The one that comes with Xcode's
/// tools is not on the `PATH`, and is asked for by name.
fn adapter_program(adapter: &Adapter) -> Result<PathBuf, String> {
    let command = Path::new(&adapter.command);
    if command.components().count() > 1 {
        return if command.is_file() { Ok(command.to_path_buf()) } else { Err(format!("there is no {}", adapter.command)) };
    }
    if let Some(found) = lsp::find_program(&adapter.command) {
        return Ok(found);
    }
    if adapter.command == "lldb-dap" {
        let asked = Command::new("/usr/bin/xcrun").args(["-f", "lldb-dap"]).stdin(Stdio::null()).stderr(Stdio::null()).output();
        let found = asked.ok().filter(|asked| asked.status.success()).map(|asked| PathBuf::from(String::from_utf8_lossy(&asked.stdout).trim()));
        return found
            .filter(|found| found.is_file())
            .ok_or_else(|| "lldb-dap is not installed: it comes with Xcode's command line tools (xcode-select --install)".to_string());
    }
    Err(format!("{} is not installed, so the {} adapter cannot be started", adapter.command, adapter.name))
}

/// Starts an adapter in a folder. Blocks while it looks for the program.
#[cfg(unix)]
fn start_adapter(adapter: &Adapter, folder: &Path) -> Result<(Option<AdapterProcess>, Connection), String> {
    use std::os::unix::process::CommandExt;

    let program = adapter_program(adapter)?;
    let mut child = Command::new(program)
        .args(&adapter.args)
        .current_dir(folder)
        .env("PATH", lsp::login_path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Its own process group, so that the program it runs goes with it.
        .process_group(0)
        .spawn()
        .map_err(|cause| format!("the {} adapter could not be started: {cause}", adapter.name))?;
    let (input, output) = (child.stdin.take(), child.stdout.take());
    let connection = Connection::new(output.expect("piped"), input.expect("piped"));
    let errors = Arc::new(Mutex::new(String::new()));
    if let Some(mut stderr) = child.stderr.take() {
        let errors = errors.clone();
        thread::spawn(move || {
            let mut chunk = [0u8; 1024];
            while let Ok(read @ 1..) = stderr.read(&mut chunk) {
                if let Ok(mut errors) = errors.lock() {
                    errors.push_str(&String::from_utf8_lossy(&chunk[..read]));
                    if errors.len() > KEPT_ERROR_BYTES {
                        let mut cut = errors.len() - KEPT_ERROR_BYTES;
                        while !errors.is_char_boundary(cut) {
                            cut += 1;
                        }
                        errors.drain(..cut);
                    }
                }
            }
        });
    }
    Ok((Some(AdapterProcess { child, errors }), connection))
}

#[cfg(not(unix))]
fn start_adapter(_: &Adapter, _: &Path) -> Result<(Option<AdapterProcess>, Connection), String> {
    Err("debugging is not supported on this system".to_string())
}

type StartAdapter = dyn Fn(&Adapter, &Path) -> Result<(Option<AdapterProcess>, Connection), String> + Send + Sync;
type FindLaunches = dyn Fn(&Path) -> Result<Vec<Launch>, String> + Send + Sync;

/// Whether an adapter is LLDB, which is told some things in its own way.
fn is_lldb(adapter: &Adapter) -> bool {
    Path::new(&adapter.command).file_name().is_some_and(|name| name.to_string_lossy().contains("lldb"))
}

/// The function every panic of a Rust program goes through, which is there
/// for debuggers to stop at.
const PANIC_FUNCTION: &str = "rust_panic";

/// The way in for what the program being debugged reads: a named pipe that
/// the program is started with for its input. What is typed is written to
/// it by a thread of its own, since a program that is not reading would
/// make the writer wait.
struct ProgramInput {
    pipe: PathBuf,
    typed: Option<mpsc::Sender<Vec<u8>>>,
}

impl ProgramInput {
    fn open() -> io::Result<Self> {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let name = format!("geckon-debug-{}-{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed));
        let folder = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&folder)?;
        let pipe = folder.join("input");
        let made = Command::new("mkfifo").args(["-m", "600"]).arg(&pipe).stdin(Stdio::null()).stderr(Stdio::null()).status();
        if !made.is_ok_and(|made| made.success()) {
            std::fs::remove_dir(&folder).ok();
            return Err(io::Error::other("no pipe could be made"));
        }
        // Open both ways, so that neither this nor the program waits for
        // the other to come, and the program is not told the input is
        // over while this is held.
        let mut held = match std::fs::OpenOptions::new().read(true).write(true).open(&pipe) {
            Ok(held) => held,
            Err(cause) => {
                std::fs::remove_file(&pipe).ok();
                std::fs::remove_dir(&folder).ok();
                return Err(cause);
            }
        };
        let (typed, waiting) = mpsc::channel::<Vec<u8>>();
        thread::spawn(move || {
            for text in waiting {
                if held.write_all(&text).is_err() {
                    break;
                }
            }
        });
        Ok(Self { pipe, typed: Some(typed) })
    }

    /// Whether more can still be typed.
    fn is_open(&self) -> bool {
        self.typed.is_some()
    }

    fn send(&self, text: &str) -> bool {
        self.typed.as_ref().is_some_and(|typed| typed.send(text.as_bytes().to_vec()).is_ok())
    }

    /// Lets go of the pipe, which tells the program that reads it that
    /// there is no more to come.
    fn end(&mut self) {
        self.typed = None;
    }
}

impl Drop for ProgramInput {
    fn drop(&mut self) {
        self.typed = None;
        std::fs::remove_file(&self.pipe).ok();
        if let Some(folder) = self.pipe.parent() {
            std::fs::remove_dir(folder).ok();
        }
    }
}

/// Where a program was when it was let go on, to tell a stop on the same
/// line apart from a new one.
struct Left {
    command: String,
    path: PathBuf,
    line: usize,
    depth: usize,
    address: u64,
}

/// The conversation with a started adapter.
struct Session {
    outgoing: mpsc::Sender<Value>,
    next_seq: Cell<i64>,
    /// Requests the adapter has not answered yet.
    waiting: RefCell<HashMap<i64, oneshot::Sender<Value>>>,
    /// What the adapter said it can do.
    capabilities: RefCell<Value>,
    /// Whether the adapter has been given the breakpoints and told to go.
    configured: Cell<bool>,
    /// Whether it has been said that this adapter cannot keep the terms
    /// of a breakpoint.
    terms_refused: Cell<bool>,
    process: Option<AdapterProcess>,
    _reader: Task<()>,
}

impl Session {
    /// Sends a request. The answer is the whole response, which says in
    /// `success` whether it is one.
    fn request(&self, command: &str, arguments: Value) -> oneshot::Receiver<Value> {
        let seq = self.next_seq.get();
        self.next_seq.set(seq + 1);
        let (answer, answered) = oneshot::channel();
        self.waiting.borrow_mut().insert(seq, answer);
        let message = json!({"seq": seq, "type": "request", "command": command, "arguments": arguments});
        self.outgoing.send(message).ok();
        answered
    }

    /// Sends a request whose answer nobody waits for.
    fn tell(&self, command: &str, arguments: Value) {
        drop(self.request(command, arguments));
    }
}

/// Where a debugging session stands.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum State {
    /// Nothing is being debugged.
    Idle,
    /// What to run is being found and built.
    Preparing,
    /// The adapter is starting the program.
    Starting,
    Running,
    /// The program stands still and can be looked into.
    Stopped,
}

/// One call on the way to where the program stands.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub id: i64,
    pub name: String,
    /// The file of the code, where the adapter knows it.
    pub path: Option<PathBuf>,
    /// The line there, counted from one.
    pub line: usize,
    /// Where in the program's memory the call stands, if the adapter says.
    pub address: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Thread {
    pub id: i64,
    pub name: String,
}

/// A variable, or a group of them, and what is under it once asked for.
#[derive(Clone, Debug, PartialEq)]
struct Variable {
    name: String,
    value: String,
    kind: Option<String>,
    /// What to ask the adapter for the parts with; nought if there are none.
    reference: i64,
    children: Option<Vec<Variable>>,
    open: bool,
}

/// A variable as a row of the list of them.
#[derive(Clone, Debug, PartialEq)]
pub struct VariableRow {
    /// Which variable it is: the place of each of its ancestors among
    /// their siblings, and then its own.
    pub path: Vec<usize>,
    pub name: String,
    pub value: String,
    pub kind: Option<String>,
    pub has_parts: bool,
    pub open: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OutputKind {
    /// What the program printed.
    Program,
    /// What it printed as errors.
    Error,
    /// What the debugger has to say.
    Note,
    /// What the user asked to have worked out.
    Asked,
    /// What the user typed for the program to read.
    Typed,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OutputLine {
    pub kind: OutputKind,
    pub text: String,
}

pub enum DebuggerEvent {
    /// There are several ways to debug this folder, and one is to be chosen.
    Choose(Vec<String>),
    /// The program has stopped, and the panel should be looked at.
    Stopped,
    /// The breakpoints are not what they were.
    BreakpointsChanged,
}

pub struct Debugger {
    project: Entity<Project>,
    state: State,
    /// What there is to say about the session, and whether it is bad news.
    status: Option<(String, bool)>,
    session: Option<Rc<Session>>,
    /// Counts sessions, so that what a past one left on its way is dropped.
    run: u64,
    /// The work of getting a session going, or of ending one.
    work: Option<Task<()>>,
    /// Set to give up a build.
    cancel: Arc<AtomicBool>,
    /// The way of debugging used last, to use again, and the one in use.
    chosen: Option<String>,
    launch: Option<Launch>,
    /// The lines with breakpoints in each file, counted from nought. For a
    /// file open in a tab, the tab is asked; this follows it.
    breakpoints: BTreeMap<PathBuf, Vec<usize>>,
    /// What must hold for some of them to stop the program: the line of
    /// each such breakpoint, and its terms.
    terms: BTreeMap<PathBuf, Vec<(usize, Terms)>>,
    /// Breakpoints the adapter could not place.
    unplaced: HashSet<(PathBuf, usize)>,
    /// Whether a program that panics, or throws what nothing catches, is
    /// stopped where it does.
    stop_on_errors: bool,
    /// What the adapter calls the breakpoint that panics run into.
    panic_breakpoint: Option<i64>,
    /// A line the program is to run to and stop at, once: its file, the
    /// line counted from nought, and what the adapter calls the stop there.
    run_to: Option<(PathBuf, usize)>,
    run_to_breakpoint: Option<i64>,
    /// Where the program was let go on from, and how.
    left: Option<Left>,
    /// Whether the stop the program is at is at a breakpoint.
    at_breakpoint: bool,
    /// The way in for what the program reads.
    input: Option<ProgramInput>,
    /// The tabs being watched for breakpoints and for names pointed at.
    tabs: HashMap<EntityId, (WeakEntity<Editor>, [Subscription; 2])>,
    threads: Vec<Thread>,
    thread: Option<i64>,
    frames: Vec<Frame>,
    frame: Option<usize>,
    variables: Vec<Variable>,
    /// The variables the user has opened, by the names down to each, to
    /// open again after the next step.
    opened: HashSet<Vec<String>>,
    /// Whether the user has opened or shut a group of variables. Until
    /// then the first group is shown open.
    groups_touched: bool,
    /// What is on its way for the stop the program is at.
    loading: Option<Task<()>>,
    loading_variables: Vec<Task<()>>,
    /// The tab in which the line the program stands at is marked.
    marked: Option<WeakEntity<Editor>>,
    output: Vec<OutputLine>,
    /// Whether the last line of the output is still being added to.
    output_open: bool,
    /// How many lines of output there have been in all, those dropped
    /// from the start included: a mark to tell what is new since.
    output_total: usize,
    /// Whether all there is to show of the stop the program is at has come
    /// in: the stack, and the variables of the frame shown.
    looked_into: bool,
    /// What the adapter said of its own setting up, before the program
    /// ran. It is worth reading only if the start comes to nothing.
    setup_notes: String,
    exit_code: Option<i64>,
    start_adapter: Arc<StartAdapter>,
    find_launches: Arc<FindLaunches>,
}

impl EventEmitter<DebuggerEvent> for Debugger {}

impl Debugger {
    pub fn new(project: Entity<Project>, cx: &mut Context<Self>) -> Self {
        let start = |adapter: &Adapter, folder: &Path| {
            // Tests of the rest of the app must not start real debuggers.
            if cfg!(test) || crate::bench::is_on() {
                return Err(format!("the {} adapter is not started in tests", adapter.name));
            }
            start_adapter(adapter, folder)
        };
        Self::with(project, Arc::new(start), Arc::new(find_launches), cx)
    }

    fn with(project: Entity<Project>, start_adapter: Arc<StartAdapter>, find_launches: Arc<FindLaunches>, cx: &mut Context<Self>) -> Self {
        cx.observe(&project, |this, _, cx| this.sync_tabs(cx)).detach();
        // The program being debugged does not outlive geckon.
        cx.on_app_quit(|this, _| {
            this.cancel.store(true, Ordering::Relaxed);
            this.session = None;
            async {}
        })
        .detach();
        let mut debugger = Self {
            project,
            state: State::Idle,
            status: None,
            session: None,
            run: 0,
            work: None,
            cancel: Arc::default(),
            chosen: None,
            launch: None,
            breakpoints: BTreeMap::new(),
            terms: BTreeMap::new(),
            unplaced: HashSet::new(),
            stop_on_errors: true,
            panic_breakpoint: None,
            run_to: None,
            run_to_breakpoint: None,
            left: None,
            at_breakpoint: false,
            input: None,
            tabs: HashMap::new(),
            threads: Vec::new(),
            thread: None,
            frames: Vec::new(),
            frame: None,
            variables: Vec::new(),
            opened: HashSet::new(),
            groups_touched: false,
            loading: None,
            loading_variables: Vec::new(),
            marked: None,
            output: Vec::new(),
            output_open: false,
            setup_notes: String::new(),
            exit_code: None,
            output_total: 0,
            looked_into: false,
            start_adapter,
            find_launches,
        };
        debugger.sync_tabs(cx);
        debugger
    }

    pub fn state(&self) -> State {
        self.state
    }

    /// What there is to say about the session, and whether it is bad news.
    pub fn status(&self) -> Option<(&str, bool)> {
        self.status.as_ref().map(|(text, is_error)| (text.as_str(), *is_error))
    }

    /// The name of what is being debugged, or was last.
    pub fn launch_name(&self) -> Option<&str> {
        self.launch.as_ref().map(|launch| launch.name.as_str()).or(self.chosen.as_deref())
    }

    pub fn threads(&self) -> &[Thread] {
        &self.threads
    }

    pub fn thread(&self) -> Option<i64> {
        self.thread
    }

    pub fn frames(&self) -> &[Frame] {
        &self.frames
    }

    pub fn frame(&self) -> Option<usize> {
        self.frame
    }

    pub fn output(&self) -> &[OutputLine] {
        &self.output
    }

    /// Every breakpoint: its file and its line, counted from nought, and
    /// whether the adapter could place it.
    pub fn breakpoints(&self) -> Vec<(PathBuf, usize, bool)> {
        let mut all = Vec::new();
        for (path, lines) in &self.breakpoints {
            for line in lines {
                all.push((path.clone(), *line, !self.unplaced.contains(&(path.clone(), *line))));
            }
        }
        all
    }

    /// The breakpoints as they are written down between launches.
    pub fn saved_breakpoints(&self) -> Vec<(PathBuf, Vec<usize>)> {
        self.breakpoints.iter().map(|(path, lines)| (path.clone(), lines.clone())).collect()
    }

    /// The terms of the breakpoint on a line of a file, if it has any.
    pub fn terms_of(&self, path: &Path, line: usize) -> Terms {
        let terms = self.terms.get(path).and_then(|terms| terms.iter().find(|(of, _)| *of == line));
        terms.map(|(_, terms)| terms.clone()).unwrap_or_default()
    }

    /// The terms of breakpoints as they are written down between launches.
    pub fn saved_terms(&self) -> Vec<(PathBuf, usize, Terms)> {
        let of_file = |(path, terms): (&PathBuf, &Vec<(usize, Terms)>)| terms.iter().map(|(line, terms)| (path.clone(), *line, terms.clone())).collect::<Vec<_>>();
        self.terms.iter().flat_map(of_file).collect()
    }

    /// Puts back the terms of the breakpoints of the last launch, once the
    /// breakpoints themselves are back.
    pub fn restore_terms(&mut self, saved: Vec<(PathBuf, usize, Terms)>, cx: &mut Context<Self>) {
        for (path, line, terms) in saved {
            let has_breakpoint = self.breakpoints.get(&path).is_some_and(|lines| lines.contains(&line));
            if has_breakpoint && !terms.is_empty() && self.terms_of(&path, line).is_empty() {
                let of_file = self.terms.entry(path).or_default();
                of_file.push((line, terms));
                of_file.sort_by_key(|(line, _)| *line);
            }
        }
        let tabs: Vec<Entity<Editor>> = self.tabs.values().filter_map(|(tab, _)| tab.upgrade()).collect();
        for tab in tabs {
            self.give_breakpoints(&tab, cx);
        }
        cx.notify();
    }

    /// Gives the breakpoint on a line of a file its terms, in its tab if
    /// the file is open. A line without a breakpoint gets one.
    pub fn set_terms(&mut self, path: &Path, line: usize, terms: Terms, cx: &mut Context<Self>) {
        let tab = self.tabs.values().filter_map(|(tab, _)| tab.upgrade()).find(|tab| tab.read(cx).buffer().path() == Some(path));
        match tab {
            Some(tab) => tab.update(cx, |tab, cx| tab.set_terms_at(line, terms, cx)),
            None => {
                let mut lines = self.breakpoints.get(path).cloned().unwrap_or_default();
                if let Err(index) = lines.binary_search(&line) {
                    lines.insert(index, line);
                }
                let mut all = self.terms.get(path).cloned().unwrap_or_default();
                all.retain(|(of, _)| *of != line);
                if !terms.is_empty() {
                    all.push((line, terms));
                    all.sort_by_key(|(line, _)| *line);
                }
                self.set_file_breakpoints(path, lines, all, cx);
            }
        }
    }

    /// Whether a program that panics, or throws what nothing catches, is
    /// stopped where it does.
    pub fn stops_on_errors(&self) -> bool {
        self.stop_on_errors
    }

    pub fn set_stop_on_errors(&mut self, stop: bool, cx: &mut Context<Self>) {
        if self.stop_on_errors == stop {
            return;
        }
        self.stop_on_errors = stop;
        // A program being debugged hears of it at once.
        if let Some(session) = self.session.clone().filter(|session| session.configured.get()) {
            self.send_error_stops(&session, cx);
        }
        cx.emit(DebuggerEvent::BreakpointsChanged);
        cx.notify();
    }

    /// Puts back the breakpoints of the last launch.
    pub fn restore_breakpoints(&mut self, saved: Vec<(PathBuf, Vec<usize>)>, cx: &mut Context<Self>) {
        for (path, mut lines) in saved {
            lines.sort_unstable();
            lines.dedup();
            if !lines.is_empty() && path.is_file() {
                self.breakpoints.insert(path, lines);
            }
        }
        // Tabs already open are given theirs.
        let tabs: Vec<Entity<Editor>> = self.tabs.values().filter_map(|(tab, _)| tab.upgrade()).collect();
        for tab in tabs {
            self.give_breakpoints(&tab, cx);
        }
        cx.notify();
    }

    /// Takes away a breakpoint, in its tab if the file is open.
    pub fn remove_breakpoint(&mut self, path: &Path, line: usize, cx: &mut Context<Self>) {
        let tab = self.tabs.values().filter_map(|(tab, _)| tab.upgrade()).find(|tab| tab.read(cx).buffer().path() == Some(path));
        match tab {
            Some(tab) => tab.update(cx, |tab, cx| {
                if tab.breakpoint_lines().contains(&line) {
                    tab.toggle_breakpoint(line, cx);
                }
            }),
            None => {
                let lines: Vec<usize> = self.breakpoints.get(path).into_iter().flatten().copied().filter(|other| *other != line).collect();
                let terms = self.terms.get(path).into_iter().flatten().filter(|(of, _)| *of != line).cloned().collect();
                self.set_file_breakpoints(path, lines, terms, cx);
            }
        }
    }

    /// Takes away every breakpoint there is.
    pub fn clear_breakpoints(&mut self, cx: &mut Context<Self>) {
        let tabs: Vec<Entity<Editor>> = self.tabs.values().filter_map(|(tab, _)| tab.upgrade()).collect();
        for tab in tabs {
            tab.update(cx, |tab, cx| tab.set_breakpoint_lines(&[], cx));
        }
        let files: Vec<PathBuf> = self.breakpoints.keys().cloned().collect();
        for file in files {
            self.set_file_breakpoints(&file, Vec::new(), Vec::new(), cx);
        }
    }

    /// Starts watching tabs that have appeared and forgets those that went.
    fn sync_tabs(&mut self, cx: &mut Context<Self>) {
        let tabs: Vec<Entity<Editor>> = self.project.read(cx).tabs().to_vec();
        let open: HashSet<EntityId> = tabs.iter().map(Entity::entity_id).collect();
        self.tabs.retain(|id, _| open.contains(id));
        for tab in tabs {
            if self.tabs.contains_key(&tab.entity_id()) {
                continue;
            }
            self.give_breakpoints(&tab, cx);
            let watching = cx.observe(&tab, |this, tab, cx| this.tab_changed(&tab, cx));
            let pointing = cx.subscribe(&tab, |this, tab, event, cx| {
                if let EditorEvent::HoverRequested(offset) = event {
                    this.show_value(&tab, *offset, cx);
                }
            });
            self.tabs.insert(tab.entity_id(), (tab.downgrade(), [watching, pointing]));
        }
    }

    /// Shows in a tab the breakpoints known for its file.
    fn give_breakpoints(&mut self, tab: &Entity<Editor>, cx: &mut Context<Self>) {
        let path = tab.read(cx).buffer().path().map(Path::to_path_buf);
        let lines = path.as_ref().and_then(|path| self.breakpoints.get(path)).cloned();
        if let Some(lines) = lines {
            let terms = path.and_then(|path| self.terms.get(&path).cloned()).unwrap_or_default();
            tab.update(cx, |tab, cx| {
                tab.set_breakpoint_lines(&lines, cx);
                tab.set_breakpoint_terms(&terms, cx);
            });
        }
    }

    /// A tab was drawn again: its breakpoints may have been set, taken
    /// away, or moved by an edit.
    fn tab_changed(&mut self, tab: &Entity<Editor>, cx: &mut Context<Self>) {
        let (path, lines, terms) = {
            let tab = tab.read(cx);
            let Some(path) = tab.buffer().path() else {
                return;
            };
            let (lines, terms) = (tab.breakpoint_lines(), tab.breakpoint_terms());
            let same_lines = self.breakpoints.get(path).map_or(lines.is_empty(), |known| *known == lines);
            let same_terms = self.terms.get(path).map_or(terms.is_empty(), |known| *known == terms);
            if same_lines && same_terms {
                return;
            }
            (path.to_path_buf(), lines, terms)
        };
        self.set_file_breakpoints(&path, lines, terms, cx);
    }

    fn set_file_breakpoints(&mut self, path: &Path, lines: Vec<usize>, mut terms: Vec<(usize, Terms)>, cx: &mut Context<Self>) {
        self.unplaced.retain(|(file, _)| file != path);
        terms.retain(|(line, terms)| lines.contains(line) && !terms.is_empty());
        if terms.is_empty() {
            self.terms.remove(path);
        } else {
            self.terms.insert(path.to_path_buf(), terms);
        }
        if lines.is_empty() {
            self.breakpoints.remove(path);
        } else {
            self.breakpoints.insert(path.to_path_buf(), lines);
        }
        // A program being debugged hears of it at once.
        if self.session.as_ref().is_some_and(|session| session.configured.get()) {
            self.send_breakpoints(path, cx).detach();
        }
        cx.emit(DebuggerEvent::BreakpointsChanged);
        cx.notify();
    }

    /// Tells the adapter the breakpoints of one file, and notes those it
    /// could not place. With them goes the line the program is to run to,
    /// if it is in this file; what comes back is whether that one could
    /// be placed.
    fn send_breakpoints(&mut self, path: &Path, cx: &mut Context<Self>) -> Task<bool> {
        let Some(session) = self.session.clone() else {
            return Task::ready(false);
        };
        let lines = self.breakpoints.get(path).cloned().unwrap_or_default();
        let terms = self.terms.get(path).cloned().unwrap_or_default();
        let mut wanted: Vec<Value> = lines
            .iter()
            .map(|line| {
                let mut wanted = json!({"line": line + 1});
                if let Some((_, terms)) = terms.iter().find(|(of, _)| of == line) {
                    if let Some(condition) = &terms.condition {
                        wanted["condition"] = json!(condition);
                    }
                    if let Some(hits) = &terms.hits {
                        wanted["hitCondition"] = json!(hits);
                    }
                }
                wanted
            })
            .collect();
        // An adapter that cannot keep terms stops at such a breakpoint
        // every time, which is worth knowing.
        let capabilities = session.capabilities.borrow().clone();
        let refused = (terms.iter().any(|(_, terms)| terms.condition.is_some()) && capabilities["supportsConditionalBreakpoints"] != true)
            || (terms.iter().any(|(_, terms)| terms.hits.is_some()) && capabilities["supportsHitConditionalBreakpoints"] != true);
        if refused && !session.terms_refused.replace(true) {
            self.note("This debugger does not take the terms of breakpoints: those with terms may stop the program every time.");
        }
        let run_to = self.run_to.as_ref().filter(|(file, _)| file == path).map(|(_, line)| *line);
        let extra = run_to.filter(|line| !lines.contains(line));
        if let Some(line) = extra {
            wanted.push(json!({"line": line + 1}));
        }
        let answered = session.request("setBreakpoints", json!({"source": {"path": path}, "breakpoints": wanted}));
        let (path, run) = (path.to_path_buf(), self.run);
        cx.spawn(async move |this, cx| {
            let Ok(answer) = answered.await else {
                return false;
            };
            this.update(cx, |this, cx| {
                if this.run != run {
                    return false;
                }
                this.unplaced.retain(|(file, _)| *file != path);
                let placed = answer["body"]["breakpoints"].as_array().map(Vec::as_slice).unwrap_or_default();
                for (line, placed) in lines.iter().zip(placed) {
                    if placed["verified"] == false {
                        this.unplaced.insert((path.clone(), *line));
                    }
                }
                cx.notify();
                // The line to run to is the last asked for, or one of the
                // breakpoints there already were.
                match (run_to, extra) {
                    (Some(_), Some(_)) => {
                        let last = placed.get(lines.len());
                        this.run_to_breakpoint = last.and_then(|last| last["id"].as_i64());
                        last.is_some_and(|last| last["verified"] != false)
                    }
                    (Some(line), None) => {
                        let own = lines.iter().position(|other| *other == line).and_then(|index| placed.get(index));
                        this.run_to_breakpoint = own.and_then(|own| own["id"].as_i64());
                        true
                    }
                    (None, _) => true,
                }
            })
            .unwrap_or(false)
        })
    }

    /// Tells the adapter which errors of the program to stop it at.
    fn send_error_stops(&mut self, session: &Rc<Session>, cx: &mut Context<Self>) {
        let capabilities = session.capabilities.borrow().clone();
        let offered = capabilities["exceptionBreakpointFilters"].as_array().map(Vec::as_slice).unwrap_or_default();
        let asked: &[String] = self.launch.as_ref().map(|launch| launch.exceptions.as_slice()).unwrap_or_default();
        let filters: Vec<&Value> = offered
            .iter()
            .filter(|kind| self.stop_on_errors && (kind["default"] == true || asked.iter().any(|asked| kind["filter"] == asked.as_str())))
            .map(|kind| &kind["filter"])
            .collect();
        session.tell("setExceptionBreakpoints", json!({"filters": filters}));
        // A panic of a Rust program is no exception to LLDB; it is caught
        // at the function all panics go through.
        let native = self.launch.as_ref().is_some_and(|launch| is_lldb(&launch.adapter));
        if !native || capabilities["supportsFunctionBreakpoints"] != true {
            return;
        }
        let functions = if self.stop_on_errors { json!([{"name": PANIC_FUNCTION}]) } else { json!([]) };
        let answered = session.request("setFunctionBreakpoints", json!({"breakpoints": functions}));
        let run = self.run;
        cx.spawn(async move |this, cx| {
            let Ok(answer) = answered.await else {
                return;
            };
            this.update(cx, |this, _| {
                if this.run == run {
                    this.panic_breakpoint = answer["body"]["breakpoints"][0]["id"].as_i64();
                }
            })
            .ok();
        })
        .detach();
    }

    /// F5: starts debugging, or lets a stopped program go on.
    pub fn start_or_continue(&mut self, cx: &mut Context<Self>) {
        match self.state {
            State::Idle => {
                self.run_to = None;
                self.start(None, cx)
            }
            State::Stopped => self.resume("continue", cx),
            State::Preparing | State::Starting | State::Running => {}
        }
    }

    /// Lets the program run until it comes to a line of a file, counted
    /// from nought, and stops it there once. A program not yet running is
    /// started for it.
    pub fn run_to(&mut self, path: &Path, line: usize, cx: &mut Context<Self>) {
        match self.state {
            State::Idle => {
                self.run_to = Some((path.to_path_buf(), line));
                self.run_to_breakpoint = None;
                self.start(None, cx);
            }
            State::Stopped => {
                self.run_to = Some((path.to_path_buf(), line));
                self.run_to_breakpoint = None;
                let placed = self.send_breakpoints(path, cx);
                let (path, run) = (path.to_path_buf(), self.run);
                cx.spawn(async move |this, cx| {
                    let placed = placed.await;
                    this.update(cx, |this, cx| {
                        if this.run != run || this.state != State::Stopped {
                            return;
                        }
                        if placed {
                            this.resume("continue", cx);
                        } else {
                            this.run_to = None;
                            this.send_breakpoints(&path, cx).detach();
                            this.note("There is no code on that line for the program to stop at.");
                            cx.notify();
                        }
                    })
                    .ok();
                })
                .detach();
            }
            State::Preparing | State::Starting | State::Running => {}
        }
    }

    /// Starts debugging afresh after asking which way, where there are
    /// several.
    pub fn choose(&mut self, cx: &mut Context<Self>) {
        if self.state != State::Idle {
            let run = self.run;
            self.cancel.store(true, Ordering::Relaxed);
            self.finish(run, None, cx);
        }
        self.chosen = None;
        self.launch = None;
        self.run_to = None;
        self.start(None, cx);
    }

    /// Starts debugging: the way named, or the one used last, or the only
    /// one there is. With several and none named, asks which.
    pub fn start(&mut self, name: Option<String>, cx: &mut Context<Self>) {
        if self.state != State::Idle {
            return;
        }
        let Some(root) = self.project.read(cx).root().map(Path::to_path_buf) else {
            self.status = Some(("Open a folder first: it is the folder's program that is debugged.".to_string(), true));
            cx.notify();
            return;
        };
        // A session still being ended is let go of now.
        self.session = None;
        self.work = None;
        self.run += 1;
        self.state = State::Preparing;
        self.status = Some(("Finding what to debug…".to_string(), false));
        self.exit_code = None;
        self.output.clear();
        self.output_open = false;
        self.setup_notes.clear();
        self.cancel = Arc::default();
        cx.notify();

        let wanted = name.or_else(|| self.chosen.clone());
        let find = self.find_launches.clone();
        let (start, cancel, run) = (self.start_adapter.clone(), self.cancel.clone(), self.run);
        self.work = Some(cx.spawn(async move |this, cx| {
            let folder = root.clone();
            let found = cx.background_spawn(async move { find(&folder) }).await;
            let launches = match found {
                Ok(launches) => launches,
                Err(reason) => {
                    this.update(cx, |this, cx| this.finish(run, Some((reason, true)), cx)).ok();
                    return;
                }
            };
            let launch = match wanted.and_then(|wanted| launches.iter().find(|launch| launch.name == wanted)) {
                Some(launch) => launch.clone(),
                None if launches.len() == 1 => launches[0].clone(),
                None => {
                    this.update(cx, |this, cx| {
                        // The line to run to is still wanted once it is
                        // known what to run.
                        let run_to = this.run_to.take();
                        this.finish(run, None, cx);
                        this.run_to = run_to;
                        cx.emit(DebuggerEvent::Choose(launches.iter().map(|launch| launch.name.clone()).collect()));
                    })
                    .ok();
                    return;
                }
            };
            let stays = this.update(cx, |this, cx| {
                if this.run != run {
                    return false;
                }
                this.chosen = Some(launch.name.clone());
                this.launch = Some(launch.clone());
                if let Some(build) = &launch.build {
                    this.status = Some((format!("Building: {build}"), false));
                    this.note(&format!("$ {build}"));
                }
                cx.notify();
                true
            });
            if !stays.unwrap_or(false) {
                return;
            }

            // The program is made first. What the build says is shown only
            // if it fails.
            if let Some(build) = launch.build.clone() {
                let (folder, cancel) = (root.clone(), cancel.clone());
                let built = cx
                    .background_spawn(async move { command::run(&build, &folder, BUILD_TIMEOUT, &cancel) })
                    .await;
                let failure = match built {
                    Ok(finished) if finished.exit_code == Some(0) => None,
                    Ok(finished) => Some((finished.output, "The build failed, so there is nothing to debug.".to_string())),
                    Err(cause) => Some((String::new(), format!("The build could not be run: {cause}"))),
                };
                if let Some((said, reason)) = failure {
                    this.update(cx, |this, cx| {
                        if this.run == run {
                            this.add_output(OutputKind::Error, &said);
                        }
                        this.finish(run, Some((reason, true)), cx);
                    })
                    .ok();
                    return;
                }
            }

            let begun = this.update(cx, |this, cx| {
                if this.run != run {
                    return false;
                }
                this.state = State::Starting;
                this.status = Some((format!("Starting {}…", launch.name), false));
                cx.notify();
                true
            });
            if !begun.unwrap_or(false) {
                return;
            }
            let (adapter, folder) = (launch.adapter.clone(), root.clone());
            let started = cx.background_spawn(async move { start(&adapter, &folder) }).await;
            this.update(cx, |this, cx| match started {
                Ok((process, connection)) if this.run == run => this.attach(process, connection, &launch, cx),
                Ok(_) => {}
                Err(reason) => this.finish(run, Some((reason, true)), cx),
            })
            .ok();
        }));
    }

    /// Takes up the conversation with a started adapter: says hello and
    /// listens. The rest follows from what it answers.
    fn attach(&mut self, process: Option<AdapterProcess>, connection: Connection, launch: &Launch, cx: &mut Context<Self>) {
        let run = self.run;
        let outgoing = connection.sender();
        let mut incoming = connection.incoming;
        let reader = cx.spawn(async move |this, cx| {
            while let Some(message) = incoming.next().await {
                if this.update(cx, |this, cx| this.on_message(run, message, cx)).is_err() {
                    return;
                }
            }
            // The adapter closed its side: it has exited, or crashed.
            this.update(cx, |this, cx| {
                if this.run != run || this.session.is_none() {
                    return;
                }
                let words = this.session.as_ref().and_then(|session| session.process.as_ref()?.last_words());
                let outcome = match words {
                    // It was being ended, and what there is to say is said.
                    _ if this.state == State::Idle => this.status.clone(),
                    _ if this.exit_code.is_some() => this.farewell(),
                    Some(words) => Some((format!("The debugger has stopped: {words}"), true)),
                    None => Some(("The debugger has stopped.".to_string(), true)),
                };
                this.finish(run, outcome, cx);
            })
            .ok();
        });
        let session = Rc::new(Session {
            outgoing,
            next_seq: Cell::new(1),
            waiting: RefCell::default(),
            capabilities: RefCell::new(Value::Null),
            configured: Cell::new(false),
            terms_refused: Cell::new(false),
            process,
            _reader: reader,
        });
        session.tell(
            "initialize",
            json!({
                "clientID": "geckon",
                "clientName": "Geckon Code",
                "adapterID": launch.adapter.name,
                "locale": "en-US",
                "linesStartAt1": true,
                "columnsStartAt1": true,
                "pathFormat": "path",
                "supportsVariableType": true,
                "supportsRunInTerminalRequest": false,
            }),
        );
        self.session = Some(session);
        self.work = None;
        let slow = cx.background_executor().timer(SLOW_START);
        cx.spawn(async move |this, cx| {
            slow.await;
            this.update(cx, |this, cx| {
                if this.run == run && this.state == State::Starting {
                    let waiting = "Still starting. If macOS is asking for a password to allow debugging, it is waiting for that.";
                    this.status = Some((waiting.to_string(), false));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn on_message(&mut self, run: u64, message: Value, cx: &mut Context<Self>) {
        if self.run != run {
            return;
        }
        let Some(session) = self.session.clone() else {
            return;
        };
        match message["type"].as_str() {
            Some("response") => {
                let waiting = message["request_seq"].as_i64().and_then(|seq| session.waiting.borrow_mut().remove(&seq));
                let failed = message["success"] == false;
                // The start of a session is followed here, in the order
                // things arrive in, and not by whoever waits for answers:
                // an adapter that refuses may be gone the next moment.
                match message["command"].as_str().unwrap_or_default() {
                    "initialize" if failed => {
                        let reason = format!("The debugger would not start: {}", failure(&message));
                        self.finish(run, Some((reason, true)), cx);
                    }
                    "initialize" => {
                        *session.capabilities.borrow_mut() = message["body"].clone();
                        // The answer to this may not come until the
                        // breakpoints have been sent, which the adapter
                        // asks for with an event.
                        if let Some(launch) = self.launch.clone() {
                            let mut arguments = launch.arguments.clone();
                            self.input = program_input(&launch, &mut arguments);
                            session.tell(&launch.request, arguments);
                        }
                    }
                    "launch" | "attach" if failed => {
                        let reason = format!("The program could not be started: {}", failure(&message));
                        self.finish(run, Some((reason, true)), cx);
                    }
                    _ => {
                        if let Some(waiting) = waiting {
                            waiting.send(message).ok();
                        }
                    }
                }
            }
            Some("event") => self.on_event(&session, &message, cx),
            // What the adapter asks of the editor, such as a terminal to
            // run the program in, is not there to give.
            Some("request") => {
                let answer = json!({
                    "seq": 0,
                    "type": "response",
                    "request_seq": message["seq"],
                    "command": message["command"],
                    "success": false,
                    "message": "not supported",
                });
                session.outgoing.send(answer).ok();
            }
            _ => {}
        }
    }

    fn on_event(&mut self, session: &Rc<Session>, message: &Value, cx: &mut Context<Self>) {
        let body = &message["body"];
        match message["event"].as_str().unwrap_or_default() {
            // The adapter is ready to hear where to stop.
            "initialized" => {
                let files: Vec<PathBuf> = self.breakpoints.keys().cloned().collect();
                for file in files {
                    self.send_breakpoints(&file, cx).detach();
                }
                // The line to run to may be in a file without breakpoints.
                if let Some((file, _)) = self.run_to.clone().filter(|(file, _)| !self.breakpoints.contains_key(file)) {
                    self.send_breakpoints(&file, cx).detach();
                }
                self.send_error_stops(session, cx);
                if session.capabilities.borrow()["supportsConfigurationDoneRequest"] == true {
                    session.tell("configurationDone", json!({}));
                }
                session.configured.set(true);
                if self.state == State::Starting {
                    self.state = State::Running;
                    self.status = None;
                }
            }
            "stopped" => {
                self.state = State::Stopped;
                self.thread = body["threadId"].as_i64().or(self.thread);
                let why = body["description"].as_str().or(body["text"].as_str()).map(str::trim).filter(|why| !why.is_empty());
                let hit = |wanted: Option<i64>| {
                    let hit = body["hitBreakpointIds"].as_array().into_iter().flatten().filter_map(Value::as_i64);
                    wanted.is_some_and(|wanted| hit.clone().any(|hit| hit == wanted))
                };
                let panicked = hit(self.panic_breakpoint) || (body["reason"] == "function breakpoint" && self.panic_breakpoint.is_some());
                let ran_to = hit(self.run_to_breakpoint);
                self.at_breakpoint = body["reason"] == "breakpoint";
                // The line to run to has done its work, whether it was
                // there the program stopped or somewhere before.
                self.run_to_breakpoint = None;
                if let Some((file, _)) = self.run_to.take() {
                    self.send_breakpoints(&file, cx).detach();
                }
                let reason = match (body["reason"].as_str().unwrap_or_default(), why) {
                    _ if panicked => "The program panicked.".to_string(),
                    ("breakpoint", _) if ran_to => "Stopped at the line of the cursor.".to_string(),
                    ("breakpoint", _) => "Stopped at a breakpoint.".to_string(),
                    ("step", _) => "Stopped after a step.".to_string(),
                    ("pause", _) => "Paused.".to_string(),
                    ("entry", _) => "Stopped where the program begins.".to_string(),
                    (_, Some(why)) => format!("Stopped: {why}"),
                    ("", None) => "Stopped.".to_string(),
                    (reason, None) => format!("Stopped: {reason}"),
                };
                self.status = Some((reason, panicked || body["reason"] == "exception"));
                self.load_stop(cx);
                cx.emit(DebuggerEvent::Stopped);
            }
            "continued" => self.resumed(cx),
            "output" => {
                let kind = match body["category"].as_str().unwrap_or("console") {
                    "stdout" => Some(OutputKind::Program),
                    "stderr" => Some(OutputKind::Error),
                    "console" | "important" => Some(OutputKind::Note),
                    _ => None,
                };
                match (kind, body["output"].as_str()) {
                    (Some(OutputKind::Note), Some(text)) if self.state == State::Starting => self.setup_notes.push_str(text),
                    (Some(kind), Some(text)) => self.add_output(kind, text),
                    _ => {}
                }
            }
            "exited" => self.exit_code = body["exitCode"].as_i64(),
            "terminated" => {
                let outcome = self.farewell();
                self.end(outcome, cx);
                return;
            }
            // A breakpoint the adapter placed late, or moved.
            "breakpoint" => {}
            _ => return,
        }
        cx.notify();
    }

    /// What to say when the program is over.
    fn farewell(&self) -> Option<(String, bool)> {
        Some(match self.exit_code {
            Some(0) => ("The program finished.".to_string(), false),
            Some(code) => (format!("The program exited with code {code}."), true),
            None => ("The program has ended.".to_string(), false),
        })
    }

    /// Asks for everything there is to show about where the program stands.
    fn load_stop(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        self.looked_into = false;
        let run = self.run;
        let threads = session.request("threads", json!({}));
        self.loading_variables.clear();
        self.loading = Some(cx.spawn(async move |this, cx| {
            if let Ok(answer) = threads.await {
                let known = this.update(cx, |this, cx| {
                    if this.run != run {
                        return;
                    }
                    let listed = answer["body"]["threads"].as_array().map(Vec::as_slice).unwrap_or_default();
                    this.threads = listed
                        .iter()
                        .filter_map(|thread| {
                            let id = thread["id"].as_i64()?;
                            let name = thread["name"].as_str().map_or_else(|| format!("Thread {id}"), str::to_string);
                            Some(Thread { id, name })
                        })
                        .collect();
                    if this.thread.is_none_or(|thread| !this.threads.iter().any(|known| known.id == thread)) {
                        this.thread = this.threads.first().map(|thread| thread.id).or(this.thread);
                    }
                    cx.notify();
                });
                if known.is_err() {
                    return;
                }
            }
            this.update(cx, |this, cx| {
                if this.run == run {
                    this.load_stack(cx);
                }
            })
            .ok();
        }));
    }

    /// Asks for the calls that led to where the chosen thread stands, and
    /// shows the innermost with code to show.
    fn load_stack(&mut self, cx: &mut Context<Self>) {
        let (Some(session), Some(thread)) = (self.session.clone(), self.thread) else {
            return;
        };
        let run = self.run;
        let asked = session.request("stackTrace", json!({"threadId": thread, "startFrame": 0, "levels": MAX_FRAMES}));
        self.loading = Some(cx.spawn(async move |this, cx| {
            let Ok(answer) = asked.await else {
                return;
            };
            this.update(cx, |this, cx| {
                if this.run != run || this.state != State::Stopped {
                    return;
                }
                let listed = answer["body"]["stackFrames"].as_array().map(Vec::as_slice).unwrap_or_default();
                this.frames = listed
                    .iter()
                    .filter_map(|frame| {
                        Some(Frame {
                            id: frame["id"].as_i64()?,
                            name: frame["name"].as_str().unwrap_or("?").to_string(),
                            path: frame["source"]["path"].as_str().filter(|path| !path.is_empty()).map(PathBuf::from),
                            line: frame["line"].as_u64().unwrap_or(0) as usize,
                            address: frame["instructionPointerReference"]
                                .as_str()
                                .and_then(|address| u64::from_str_radix(address.trim_start_matches("0x"), 16).ok()),
                        })
                    })
                    .collect();
                // A breakpoint on a line that the program has code for in
                // several places stops it at each. Having been let go on
                // from the line, it is not stopped again further along the
                // same line: to the user that is the stop it just left.
                let left = this.left.take();
                if let (true, Some(left), Some(top)) = (this.at_breakpoint, left, this.frames.first()) {
                    let same_line = top.path.as_deref() == Some(left.path.as_path()) && top.line == left.line && this.frames.len() == left.depth;
                    if same_line && top.address.is_some_and(|address| address > left.address) {
                        this.resume(&left.command, cx);
                        return;
                    }
                }
                // The program may have stopped deep in code that is not
                // here to read; the nearest call that is, is shown.
                let readable = |frame: &Frame| frame.path.as_deref().is_some_and(Path::is_file);
                let shown = this.frames.iter().position(readable).or((!this.frames.is_empty()).then_some(0));
                match shown {
                    Some(frame) => this.select_frame(frame, cx),
                    None => {
                        this.looked_into = true;
                        cx.notify()
                    }
                }
            })
            .ok();
        }));
    }

    /// Shows another thread of the stopped program.
    pub fn select_thread(&mut self, thread: i64, cx: &mut Context<Self>) {
        if self.state != State::Stopped || self.thread == Some(thread) {
            return;
        }
        self.thread = Some(thread);
        self.frames.clear();
        self.frame = None;
        self.variables.clear();
        self.load_stack(cx);
        cx.notify();
    }

    /// Shows one of the calls on the stack: its line, and its variables.
    pub fn select_frame(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(frame) = self.frames.get(index).cloned() else {
            return;
        };
        self.frame = Some(index);
        self.show_place(&frame, cx);
        self.load_variables(frame.id, cx);
        cx.notify();
    }

    /// Opens the file of a frame at its line and marks the line.
    fn show_place(&mut self, frame: &Frame, cx: &mut Context<Self>) {
        self.unmark(cx);
        let Some(path) = frame.path.as_deref().filter(|path| path.is_file() && frame.line > 0) else {
            return;
        };
        let Ok(tab) = self.project.update(cx, |project, cx| project.open(path, cx)) else {
            return;
        };
        tab.update(cx, |tab, cx| {
            tab.go_to(frame.line, 1, cx);
            tab.set_stopped_line(Some(frame.line - 1), cx);
        });
        self.marked = Some(tab.downgrade());
    }

    fn unmark(&mut self, cx: &mut Context<Self>) {
        if let Some(tab) = self.marked.take().and_then(|tab| tab.upgrade()) {
            tab.update(cx, |tab, cx| tab.set_stopped_line(None, cx));
        }
    }

    /// Asks for the groups of variables of a frame, and for what is in
    /// those that are open.
    fn load_variables(&mut self, frame: i64, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        let run = self.run;
        self.variables.clear();
        self.loading_variables.clear();
        self.looked_into = false;
        let asked = session.request("scopes", json!({"frameId": frame}));
        let task = cx.spawn(async move |this, cx| {
            let Ok(answer) = asked.await else {
                return;
            };
            let open = this.update(cx, |this, cx| {
                if this.run != run {
                    return Vec::new();
                }
                let listed = answer["body"]["scopes"].as_array().map(Vec::as_slice).unwrap_or_default();
                this.variables = listed
                    .iter()
                    .map(|scope| Variable {
                        name: scope["name"].as_str().unwrap_or("Variables").to_string(),
                        value: String::new(),
                        kind: None,
                        reference: scope["variablesReference"].as_i64().unwrap_or(0),
                        children: None,
                        open: false,
                    })
                    .collect();
                // Until the user says otherwise, the first group is open:
                // it is the one with the variables of the function.
                if !this.groups_touched {
                    if let Some(first) = this.variables.first() {
                        this.opened.insert(vec![first.name.clone()]);
                    }
                }
                cx.notify();
                this.remembered_open(&[])
            });
            let Ok(open) = open else {
                return;
            };
            for path in open {
                let loading = this.update(cx, |this, cx| this.load_children(path, cx));
                if let Ok(Some(loading)) = loading {
                    loading.await;
                }
            }
            this.update(cx, |this, cx| {
                if this.run == run {
                    this.looked_into = true;
                    cx.notify();
                }
            })
            .ok();
        });
        self.loading_variables.push(task);
    }

    /// The variables under `parent` that were open when last seen and have
    /// parts to show.
    fn remembered_open(&self, parent: &[usize]) -> Vec<Vec<usize>> {
        let siblings = match parent {
            [] => Some(&self.variables),
            _ => self.variable(parent).and_then(|variable| variable.children.as_ref()),
        };
        let mut names = self.names_to(parent);
        let mut open = Vec::new();
        for (index, variable) in siblings.into_iter().flatten().enumerate() {
            names.push(variable.name.clone());
            if variable.reference > 0 && self.opened.contains(&names) {
                open.push([parent, &[index]].concat());
            }
            names.pop();
        }
        open
    }

    fn variable(&self, path: &[usize]) -> Option<&Variable> {
        let (first, rest) = path.split_first()?;
        let mut variable = self.variables.get(*first)?;
        for index in rest {
            variable = variable.children.as_ref()?.get(*index)?;
        }
        Some(variable)
    }

    fn variable_mut(&mut self, path: &[usize]) -> Option<&mut Variable> {
        let (first, rest) = path.split_first()?;
        let mut variable = self.variables.get_mut(*first)?;
        for index in rest {
            variable = variable.children.as_mut()?.get_mut(*index)?;
        }
        Some(variable)
    }

    /// The names from the top down to a variable.
    fn names_to(&self, path: &[usize]) -> Vec<String> {
        (1..=path.len()).filter_map(|depth| self.variable(&path[..depth]).map(|variable| variable.name.clone())).collect()
    }

    /// Asks for what is in a variable and shows it open, and then for what
    /// is in those of its parts that were open before.
    fn load_children(&mut self, path: Vec<usize>, cx: &mut Context<Self>) -> Option<Task<()>> {
        let session = self.session.clone()?;
        let run = self.run;
        let variable = self.variable_mut(&path)?;
        variable.open = true;
        let reference = Some(variable.reference).filter(|reference| *reference > 0 && variable.children.is_none());
        cx.notify();
        let asked = session.request("variables", json!({"variablesReference": reference?}));
        Some(cx.spawn(async move |this, cx| {
            let mut waiting = vec![(path, asked)];
            while let Some((path, asked)) = waiting.pop() {
                let Ok(answer) = asked.await else {
                    return;
                };
                let more = this.update(cx, |this, cx| {
                    if this.run != run {
                        return Vec::new();
                    }
                    let listed = answer["body"]["variables"].as_array().map(Vec::as_slice).unwrap_or_default();
                    let mut children: Vec<Variable> = listed
                        .iter()
                        .take(MAX_CHILDREN)
                        .map(|variable| Variable {
                            name: variable["name"].as_str().unwrap_or("?").to_string(),
                            value: shortened(variable["value"].as_str().unwrap_or_default()),
                            kind: variable["type"].as_str().filter(|kind| !kind.is_empty()).map(str::to_string),
                            reference: variable["variablesReference"].as_i64().unwrap_or(0),
                            children: None,
                            open: false,
                        })
                        .collect();
                    if listed.len() > MAX_CHILDREN {
                        children.push(Variable {
                            name: format!("… and {} more", listed.len() - MAX_CHILDREN),
                            value: String::new(),
                            kind: None,
                            reference: 0,
                            children: None,
                            open: false,
                        });
                    }
                    let Some(variable) = this.variable_mut(&path) else {
                        return Vec::new();
                    };
                    variable.children = Some(children);
                    cx.notify();
                    // Those that were open before are asked about in turn.
                    let mut more = Vec::new();
                    for open in this.remembered_open(&path) {
                        let Some(variable) = this.variable_mut(&open) else {
                            continue;
                        };
                        variable.open = true;
                        let reference = variable.reference;
                        more.push((open, session.request("variables", json!({"variablesReference": reference}))));
                    }
                    more
                });
                match more {
                    Ok(more) => waiting.extend(more),
                    Err(_) => return,
                }
            }
        }))
    }

    /// Opens a variable to show what is in it, or shuts it.
    pub fn toggle_variable(&mut self, path: &[usize], cx: &mut Context<Self>) {
        let names = self.names_to(path);
        let Some(variable) = self.variable_mut(path) else {
            return;
        };
        if variable.reference <= 0 {
            return;
        }
        if path.len() == 1 {
            self.groups_touched = true;
        }
        let Some(variable) = self.variable_mut(path) else {
            return;
        };
        if variable.open {
            variable.open = false;
            self.opened.remove(&names);
        } else {
            self.opened.insert(names);
            if let Some(loading) = self.load_children(path.to_vec(), cx) {
                self.loading_variables.push(loading);
            }
        }
        cx.notify();
    }

    /// The variables to list: every group, and under each open one what
    /// is in it.
    pub fn variable_rows(&self) -> Vec<VariableRow> {
        fn add(variables: &[Variable], path: &mut Vec<usize>, rows: &mut Vec<VariableRow>) {
            for (index, variable) in variables.iter().enumerate() {
                path.push(index);
                rows.push(VariableRow {
                    path: path.clone(),
                    name: variable.name.clone(),
                    value: variable.value.clone(),
                    kind: variable.kind.clone(),
                    has_parts: variable.reference > 0,
                    open: variable.open,
                });
                if let (true, Some(children)) = (variable.open, &variable.children) {
                    add(children, path, rows);
                }
                path.pop();
            }
        }
        let mut rows = Vec::new();
        add(&self.variables, &mut Vec::new(), &mut rows);
        rows
    }

    /// Lets the program go on in one of the ways there are: `continue`,
    /// `next`, `stepIn` or `stepOut`.
    fn resume(&mut self, command: &str, cx: &mut Context<Self>) {
        let (Some(session), Some(thread)) = (self.session.clone(), self.thread) else {
            return;
        };
        if self.state != State::Stopped {
            return;
        }
        self.left = match (self.frames.first(), command) {
            (Some(Frame { path: Some(path), line, address: Some(address), .. }), "continue" | "next") => {
                Some(Left { command: command.to_string(), path: path.clone(), line: *line, depth: self.frames.len(), address: *address })
            }
            _ => None,
        };
        session.tell(command, json!({"threadId": thread}));
        self.resumed(cx);
    }

    /// The program is running again: what was shown of where it stood is
    /// no longer so.
    fn resumed(&mut self, cx: &mut Context<Self>) {
        if self.state == State::Stopped {
            self.state = State::Running;
            self.status = None;
        }
        self.loading = None;
        self.loading_variables.clear();
        self.frames.clear();
        self.frame = None;
        self.variables.clear();
        self.looked_into = false;
        self.unmark(cx);
        cx.notify();
    }

    /// F10: runs the line the program stands at.
    pub fn step_over(&mut self, cx: &mut Context<Self>) {
        self.resume("next", cx);
    }

    /// F11: goes into the call on the line.
    pub fn step_into(&mut self, cx: &mut Context<Self>) {
        self.resume("stepIn", cx);
    }

    /// Shift-F11: runs to where the function was called from.
    pub fn step_out(&mut self, cx: &mut Context<Self>) {
        self.resume("stepOut", cx);
    }

    /// Stops a running program where it is.
    pub fn pause(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone().filter(|_| self.state == State::Running) else {
            return;
        };
        // Any thread will do for an adapter that stops them all; without
        // one known yet, the adapter is asked which there are.
        match self.thread.or(self.threads.first().map(|thread| thread.id)) {
            Some(thread) => {
                session.tell("pause", json!({"threadId": thread}));
            }
            None => {
                let threads = session.request("threads", json!({}));
                // Held loosely: a session that ends is not kept by this.
                let session = Rc::downgrade(&session);
                cx.spawn(async move |_, _| {
                    let Ok(answer) = threads.await else {
                        return;
                    };
                    if let (Some(session), Some(thread)) = (session.upgrade(), answer["body"]["threads"][0]["id"].as_i64()) {
                        session.tell("pause", json!({"threadId": thread}));
                    }
                })
                .detach();
            }
        }
    }

    /// Shift-F5: ends the program and the session.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if self.state == State::Idle {
            return;
        }
        self.end(Some(("Debugging was stopped.".to_string(), false)), cx);
    }

    /// Ends the program and starts it afresh.
    pub fn restart(&mut self, cx: &mut Context<Self>) {
        let name = self.launch_name().map(str::to_string);
        if self.state != State::Idle {
            let run = self.run;
            self.cancel.store(true, Ordering::Relaxed);
            self.finish(run, None, cx);
        }
        self.run_to = None;
        self.start(name, cx);
    }

    /// Ends the session: the adapter is told to end the program and given
    /// a moment to, and then goes itself.
    fn end(&mut self, outcome: Option<(String, bool)>, cx: &mut Context<Self>) {
        let run = self.run;
        self.cancel.store(true, Ordering::Relaxed);
        let Some(session) = self.session.clone() else {
            self.finish(run, outcome, cx);
            return;
        };
        // From here on the session shows as over; the adapter is kept
        // only until it has said goodbye.
        self.state = State::Idle;
        self.status = outcome.clone();
        self.clear_stop(cx);
        let goodbye = session.request("disconnect", json!({"terminateDebuggee": true}));
        let patience = cx.background_executor().timer(GOODBYE);
        self.work = Some(cx.spawn(async move |this, cx| {
            futures::future::select(goodbye, Box::pin(patience)).await;
            this.update(cx, |this, cx| this.finish(run, outcome, cx)).ok();
        }));
        cx.notify();
    }

    fn clear_stop(&mut self, cx: &mut Context<Self>) {
        self.loading = None;
        self.loading_variables.clear();
        self.threads.clear();
        self.thread = None;
        self.frames.clear();
        self.frame = None;
        self.variables.clear();
        self.unplaced.clear();
        self.panic_breakpoint = None;
        self.run_to = None;
        self.run_to_breakpoint = None;
        self.left = None;
        self.at_breakpoint = false;
        self.input = None;
        self.looked_into = false;
        self.unmark(cx);
    }

    /// The session `run` is over: the adapter goes, and with it the program.
    fn finish(&mut self, run: u64, outcome: Option<(String, bool)>, cx: &mut Context<Self>) {
        if self.run != run {
            return;
        }
        self.run += 1;
        self.session = None;
        // A start that failed shows what the adapter had to say of it.
        let notes = std::mem::take(&mut self.setup_notes);
        if self.state == State::Starting && outcome.as_ref().is_some_and(|(_, is_error)| *is_error) {
            self.add_output(OutputKind::Note, &notes);
        }
        self.state = State::Idle;
        self.status = outcome;
        self.clear_stop(cx);
        self.work = None;
        cx.notify();
    }

    /// Works out an expression where the program stands, and shows what it
    /// comes to with the output.
    pub fn evaluate(&mut self, expression: &str, cx: &mut Context<Self>) {
        self.work_out(expression, cx).detach();
    }

    /// Works out an expression in the frame on show, shows what it comes
    /// to with the output, and gives it, or why it could not be worked out.
    pub fn work_out(&mut self, expression: &str, cx: &mut Context<Self>) -> Task<Result<String, String>> {
        let expression = expression.trim();
        if expression.is_empty() {
            return Task::ready(Err("The expression is empty.".to_string()));
        }
        self.add_output(OutputKind::Asked, &format!("> {expression}\n"));
        let Some(session) = self.session.clone().filter(|_| self.state == State::Stopped) else {
            let reason = "Nothing can be worked out unless the program is stopped.";
            self.note(reason);
            cx.notify();
            return Task::ready(Err(reason.to_string()));
        };
        let mut arguments = json!({"expression": expression, "context": "repl"});
        if let Some(frame) = self.frame.and_then(|frame| self.frames.get(frame)) {
            arguments["frameId"] = json!(frame.id);
        }
        let run = self.run;
        let asked = session.request("evaluate", arguments);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let ended = || "The session ended before the answer came.".to_string();
            let answer = asked.await.map_err(|_| ended())?;
            this.update(cx, |this, cx| {
                if this.run != run {
                    return Err(ended());
                }
                let outcome = if answer["success"] == false {
                    let reason = failure(&answer);
                    this.add_output(OutputKind::Error, &format!("{reason}\n"));
                    Err(reason)
                } else {
                    let result = shortened(answer["body"]["result"].as_str().unwrap_or_default());
                    this.add_output(OutputKind::Note, &format!("{result}\n"));
                    Ok(result)
                };
                cx.notify();
                outcome
            })
            .map_err(|_| ended())?
        })
    }

    /// The pointer rests on a name in a tab: if the program stands in that
    /// file, what the name holds there is shown with it.
    fn show_value(&mut self, tab: &Entity<Editor>, offset: usize, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone().filter(|_| self.state == State::Stopped) else {
            return;
        };
        let Some(frame) = self.frame.and_then(|frame| self.frames.get(frame)) else {
            return;
        };
        let expression = {
            let tab = tab.read(cx);
            if frame.path.is_none() || tab.buffer().path() != frame.path.as_deref() {
                return;
            }
            tab.expression_at(offset)
        };
        let Some(expression) = expression else {
            return;
        };
        let asked = session.request("evaluate", json!({"expression": expression, "context": "hover", "frameId": frame.id}));
        let (tab, run) = (tab.downgrade(), self.run);
        cx.spawn(async move |this, cx| {
            let Ok(answer) = asked.await else {
                return;
            };
            let still = this.read_with(cx, |this, _| this.run == run && this.state == State::Stopped).unwrap_or(false);
            let value = answer["body"]["result"].as_str().map(shortened).filter(|value| !value.is_empty());
            if let (true, true, Some(value)) = (still, answer["success"] != false, value) {
                tab.update(cx, |tab, cx| tab.show_value(offset, &format!("{expression} = {value}"), cx)).ok();
            }
        })
        .detach();
    }

    /// Whether what is typed can be given to the program to read.
    pub fn takes_input(&self) -> bool {
        self.state == State::Running && self.input.as_ref().is_some_and(ProgramInput::is_open)
    }

    /// Gives the program a line to read.
    pub fn send_input(&mut self, text: &str, cx: &mut Context<Self>) {
        let sent = self.takes_input() && self.input.as_ref().is_some_and(|input| input.send(&format!("{text}\n")));
        if sent {
            self.add_output(OutputKind::Typed, &format!("{text}\n"));
        } else {
            self.note("The program cannot be given anything to read just now.");
        }
        cx.notify();
    }

    /// Tells the program there is no more for it to read.
    pub fn end_input(&mut self, cx: &mut Context<Self>) {
        if let Some(input) = self.input.as_mut().filter(|input| input.is_open()) {
            input.end();
            self.note("The program has been told there is no more to read.");
            cx.notify();
        }
    }

    /// A line of the debugger's own among the output.
    fn note(&mut self, text: &str) {
        self.add_output(OutputKind::Note, &format!("{text}\n"));
    }

    /// Adds to the output what came in one piece, which may end in the
    /// middle of a line.
    fn add_output(&mut self, kind: OutputKind, text: &str) {
        if text.is_empty() {
            return;
        }
        // What another kind left unfinished is a line of its own.
        if self.output.last().is_some_and(|last| last.kind != kind) {
            self.output_open = false;
        }
        let ends_line = text.ends_with('\n');
        for piece in text.strip_suffix('\n').unwrap_or(text).split('\n') {
            let piece = piece.strip_suffix('\r').unwrap_or(piece);
            match self.output.last_mut().filter(|_| self.output_open) {
                Some(last) => last.text.push_str(piece),
                None => {
                    self.output.push(OutputLine { kind, text: piece.to_string() });
                    self.output_total += 1;
                }
            }
            self.output_open = false;
        }
        self.output_open = !ends_line;
        if self.output.len() > MAX_OUTPUT_LINES {
            let extra = self.output.len() - MAX_OUTPUT_LINES;
            self.output.drain(..extra);
        }
    }
}

/// Why a request failed, as the adapter put it.
fn failure(answer: &Value) -> String {
    let said = answer["body"]["error"]["format"].as_str().or(answer["message"].as_str()).unwrap_or("it did not say why");
    said.trim().to_string()
}

/// Makes the way in for what a program about to be started will read, and
/// has the adapter start the program with it. Only LLDB is known how to
/// tell, and a configuration that sees to the program's input itself is
/// left alone.
fn program_input(launch: &Launch, arguments: &mut Value) -> Option<ProgramInput> {
    let own = ["stdio", "console", "runInTerminal"].iter().any(|key| arguments.get(*key).is_some_and(|said| !said.is_null() && *said != false));
    if launch.request != "launch" || !is_lldb(&launch.adapter) || own || !arguments.is_object() {
        return None;
    }
    let input = ProgramInput::open().ok()?;
    let pipe = input.pipe.to_str().filter(|pipe| !pipe.contains(['"', '\\']))?;
    let command = json!(format!("settings set target.input-path \"{pipe}\""));
    match arguments.get_mut("preRunCommands").and_then(Value::as_array_mut) {
        Some(commands) => commands.push(command),
        None => arguments["preRunCommands"] = json!([command]),
    }
    Some(input)
}

/// A value cut to what is worth showing in a row, on one line.
fn shortened(value: &str) -> String {
    let mut short: String = value.chars().take(MAX_VALUE_CHARS).map(|ch| if ch == '\n' { ' ' } else { ch }).collect();
    if value.chars().nth(MAX_VALUE_CHARS).is_some() {
        short.push('…');
    }
    short
}

#[cfg(test)]
pub mod testing {
    use std::path::Path;
    use std::sync::Arc;

    use serde_json::{Value, json};

    use super::{Adapter, Debugger, Launch};
    use crate::lsp::testing::{FakeServer, connect};

    /// A way of debugging the program `app` of a folder, with nothing to build.
    pub fn launch(name: &str, root: &Path) -> Launch {
        Launch {
            name: name.to_string(),
            adapter: Adapter::known("lldb").unwrap(),
            build: None,
            request: "launch".to_string(),
            arguments: json!({"program": root.join("app"), "cwd": root}),
            exceptions: Vec::new(),
        }
    }

    /// Gives a debugger these ways of debugging, and for an adapter a fake
    /// played by `script`, one run of it per session.
    pub fn play(debugger: &mut Debugger, launches: Vec<Launch>, script: impl Fn(FakeAdapter) + Send + Sync + 'static) {
        let script = Arc::new(script);
        debugger.start_adapter = Arc::new(move |_: &Adapter, _: &Path| {
            let (connection, server) = connect();
            let script = script.clone();
            std::thread::spawn(move || script(FakeAdapter(server)));
            Ok((None, connection))
        });
        debugger.find_launches = Arc::new(move |_: &Path| Ok(launches.clone()));
    }

    /// The adapter's end of a connection, for a test to play the adapter on.
    pub struct FakeAdapter(pub FakeServer);

    impl FakeAdapter {
        /// Waits for the next request with this command, skipping others.
        pub fn expect(&mut self, command: &str) -> Value {
            loop {
                let message = self.0.receive();
                if message["type"] == "request" && message["command"] == command {
                    return message;
                }
            }
        }

        pub fn reply(&mut self, request: &Value, body: Value) {
            self.0.send(json!({
                "seq": 0,
                "type": "response",
                "request_seq": request["seq"],
                "command": request["command"],
                "success": true,
                "body": body,
            }));
        }

        pub fn refuse(&mut self, request: &Value, message: &str) {
            self.0.send(json!({
                "seq": 0,
                "type": "response",
                "request_seq": request["seq"],
                "command": request["command"],
                "success": false,
                "message": message,
            }));
        }

        pub fn event(&mut self, event: &str, body: Value) {
            self.0.send(json!({"seq": 0, "type": "event", "event": event, "body": body}));
        }

        /// Plays the start of a session up to the program running: the
        /// greeting, the request to launch, and the breakpoints of each of
        /// `files` files. Returns what was asked for each file.
        pub fn begin(&mut self, files: usize) -> Vec<Value> {
            let hello = self.expect("initialize");
            self.reply(&hello, json!({"supportsConfigurationDoneRequest": true}));
            let launch = self.expect("launch");
            self.event("initialized", json!({}));
            let mut asked = Vec::new();
            for _ in 0..files {
                let request = self.expect("setBreakpoints");
                let placed: Vec<Value> = request["arguments"]["breakpoints"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|wanted| json!({"verified": true, "line": wanted["line"]}))
                    .collect();
                self.reply(&request, json!({"breakpoints": placed}));
                asked.push(request["arguments"].clone());
            }
            let done = self.expect("configurationDone");
            self.reply(&done, json!({}));
            self.reply(&launch, json!({}));
            asked
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::testing::{FakeAdapter, launch, play};
    use super::*;
    use crate::project::testing::TempProject;

    /// Lets the app run until `done` holds. The fake adapter is on a thread
    /// of its own, which the test executor does not wait for.
    fn wait_until(cx: &mut TestAppContext, mut done: impl FnMut(&mut TestAppContext) -> bool) {
        for _ in 0..1000 {
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("timed out");
    }

    /// A project on `folder` with a debugger whose adapter is a fake played
    /// by `script`, and whose ways of debugging are `launches`.
    fn debugger_with(
        folder: &TempProject,
        launches: Vec<Launch>,
        script: impl Fn(FakeAdapter) + Send + Sync + 'static,
        cx: &mut TestAppContext,
    ) -> (Entity<Project>, Entity<Debugger>) {
        let project = cx.new(|_| Project::new());
        project.update(cx, |project, cx| project.set_root(&folder.root, cx).unwrap());
        let debugger = cx.new(|cx| {
            let mut debugger = Debugger::new(project.clone(), cx);
            play(&mut debugger, launches, script);
            debugger
        });
        (project, debugger)
    }

    /// The real adapter on a real program. Run by hand, and only where
    /// macOS lets programs be debugged without asking (`DevToolsSecurity
    /// -status`): otherwise it asks for a password in the middle of this.
    #[gpui::test]
    #[ignore]
    fn real_lldb_stops_a_program_at_a_breakpoint(cx: &mut TestAppContext) {
        let program = "fn main() {\n    let total = 2 + 3;\n    let words = vec![\"one\".to_string(), \"two\".to_string()];\n    let count = words.len() + total;\n    println!(\"total {total} {count}\");\n}\n";
        let folder = TempProject::new(&[("main.rs", program)]);
        let built = command::run("rustc -g main.rs -o app", &folder.root, Duration::from_secs(300), &AtomicBool::new(false)).unwrap();
        assert_eq!(built.exit_code, Some(0), "{}", built.output);
        let project = cx.new(|_| Project::new());
        project.update(cx, |project, cx| project.set_root(&folder.root, cx).unwrap());
        let root = folder.root.clone();
        let find = move |_: &Path| {
            let mut launch = launch("Debug app", &root);
            launch.arguments["initCommands"] = json!([rust_formatters(&root).expect("rustc brought no formatters")]);
            Ok(vec![launch])
        };
        let debugger = cx.new(|cx| Debugger::with(project.clone(), Arc::new(start_adapter), Arc::new(find), cx));
        debugger.update(cx, |debugger, cx| {
            debugger.restore_breakpoints(vec![(folder.root.join("main.rs"), vec![3])], cx);
            debugger.start(None, cx);
        });
        cx.executor().allow_parking();
        let wait_long = |cx: &mut TestAppContext, what: &str, done: &dyn Fn(&Debugger) -> bool| {
            for _ in 0..3000 {
                cx.run_until_parked();
                if debugger.read_with(cx, |debugger, _| done(debugger)) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            let seen = debugger.read_with(cx, |debugger, _| {
                format!("{:?} {:?}\n{:#?}\n{:#?}\n{:#?}", debugger.state(), debugger.status(), debugger.frames(), debugger.variable_rows(), debugger.output())
            });
            panic!("timed out waiting for {what}: {seen}");
        };
        let at_line = |debugger: &Debugger, line: usize| {
            let shown = debugger.frame().and_then(|frame| debugger.frames().get(frame));
            let listed = debugger.variable_rows().iter().any(|row| row.path.len() > 1);
            debugger.state() == State::Stopped && shown.is_some_and(|frame| frame.line == line) && listed
        };
        wait_long(cx, "the breakpoint", &|debugger| at_line(debugger, 4));
        debugger.read_with(cx, |debugger, _| {
            assert_eq!(debugger.status(), Some(("Stopped at a breakpoint.", false)));
            let rows = debugger.variable_rows();
            let total = rows.iter().find(|row| row.name == "total").unwrap_or_else(|| panic!("no variable named total in {rows:?}"));
            assert_eq!(total.value, "5");
            // The compiler's own formatters are in force: a vector says
            // how much it holds, not where it is.
            let words = rows.iter().find(|row| row.name == "words").expect("no variable named words");
            assert_eq!((words.value.as_str(), words.has_parts), ("size=2", true));
            let shown = debugger.frame().and_then(|frame| debugger.frames().get(frame)).unwrap();
            assert!(shown.name.ends_with("main"), "{}", shown.name);
            assert!(shown.path.as_deref().is_some_and(|path| path.ends_with("main.rs")));
        });
        // What a variable holds can be opened.
        let words = debugger.read_with(cx, |debugger, _| debugger.variable_rows().into_iter().find(|row| row.name == "words").expect("no words").path);
        debugger.update(cx, |debugger, cx| debugger.toggle_variable(&words, cx));
        wait_long(cx, "the parts of a variable", &|debugger| debugger.variable_rows().iter().any(|row| row.path.len() > words.len() && row.path.starts_with(&words)));
        debugger.update(cx, |debugger, cx| {
            let rows = debugger.variable_rows();
            let parts: Vec<(&str, &str)> =
                rows.iter().filter(|row| row.path.len() > words.len() && row.path.starts_with(&words)).map(|row| (row.name.as_str(), row.value.as_str())).collect();
            assert_eq!(parts, [("[0]", "\"one\""), ("[1]", "\"two\"")]);
            debugger.evaluate("total + 1", cx);
        });
        wait_long(cx, "an answer", &|debugger| debugger.output().iter().any(|line| line.kind == OutputKind::Asked) && debugger.output().last().is_some_and(|line| line.kind != OutputKind::Asked));
        debugger.read_with(cx, |debugger, _| {
            let answer = debugger.output().last().unwrap();
            assert!(answer.kind == OutputKind::Note && answer.text.ends_with("= 6"), "{answer:?}");
            // What the adapter said while it set itself up is not shown.
            assert!(debugger.output().iter().all(|line| !line.text.contains("initCommands")), "{:?}", debugger.output());
        });
        debugger.update(cx, |debugger, cx| debugger.step_over(cx));
        wait_long(cx, "the step", &|debugger| at_line(debugger, 5));
        debugger.read_with(cx, |debugger, _| assert_eq!(debugger.status(), Some(("Stopped after a step.", false))));
        debugger.update(cx, |debugger, cx| debugger.start_or_continue(cx));
        wait_long(cx, "the end", &|debugger| debugger.state() == State::Idle && debugger.session.is_none());
        debugger.read_with(cx, |debugger, _| {
            assert_eq!(debugger.status(), Some(("The program finished.", false)));
            assert!(debugger.output().iter().any(|line| line.text == "total 5 7"), "{:?}", debugger.output());
        });
    }

    /// The real adapter again, on a program that reads, loops and panics.
    #[gpui::test]
    #[ignore]
    fn real_lldb_keeps_terms_gives_input_runs_to_a_line_and_stops_at_a_panic(cx: &mut TestAppContext) {
        let program = [
            "use std::io::BufRead;",
            "fn main() {",
            "    let mut name = String::new();",
            "    std::io::stdin().lock().read_line(&mut name).unwrap();",
            "    let mut total = 0;",
            "    for step in 1..=5 {",
            "        total += step;",
            "        println!(\"step {step}\");",
            "    }",
            "    let words: Vec<&str> = name.split_whitespace().collect();",
            "    if words.len() > 1 {",
            "        panic!(\"too many words: {}\", words.len());",
            "    }",
            "    println!(\"total {total}\");",
            "}",
            "",
        ]
        .join("\n");
        let folder = TempProject::new(&[("main.rs", &program)]);
        let main = folder.root.join("main.rs");
        let built = command::run("rustc -g main.rs -o app", &folder.root, Duration::from_secs(300), &AtomicBool::new(false)).unwrap();
        assert_eq!(built.exit_code, Some(0), "{}", built.output);
        let project = cx.new(|_| Project::new());
        project.update(cx, |project, cx| project.set_root(&folder.root, cx).unwrap());
        let root = folder.root.clone();
        let find = move |_: &Path| {
            let mut launch = launch("Debug app", &root);
            launch.arguments["initCommands"] = json!([rust_formatters(&root).expect("rustc brought no formatters")]);
            Ok(vec![launch])
        };
        let debugger = cx.new(|cx| Debugger::with(project.clone(), Arc::new(start_adapter), Arc::new(find), cx));
        let tab = project.update(cx, |project, cx| project.open(&main, cx).unwrap());
        cx.run_until_parked();
        debugger.update(cx, |debugger, cx| {
            // Line 7, but only on the fourth time round.
            debugger.set_terms(&main, 6, Terms { condition: Some("step == 4".to_string()), hits: None }, cx);
        });
        cx.run_until_parked();
        debugger.update(cx, |debugger, cx| debugger.start(None, cx));
        cx.executor().allow_parking();
        let wait_long = |cx: &mut TestAppContext, what: &str, done: &dyn Fn(&Debugger) -> bool| {
            for _ in 0..1500 {
                cx.run_until_parked();
                if debugger.read_with(cx, |debugger, _| done(debugger)) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            let seen = debugger.read_with(cx, |debugger, _| {
                format!("{:?} {:?}\n{:#?}\n{:#?}\n{:#?}", debugger.state(), debugger.status(), debugger.frames(), debugger.variable_rows(), debugger.output())
            });
            panic!("timed out waiting for {what}: {seen}");
        };
        let held = |debugger: &Debugger, name: &str| debugger.variable_rows().iter().find(|row| row.name == name).map(|row| row.value.clone());
        let at_line = |debugger: &Debugger, line: usize| {
            let shown = debugger.frame().and_then(|frame| debugger.frames().get(frame));
            debugger.state() == State::Stopped && shown.is_some_and(|frame| frame.line == line) && held(debugger, "total").is_some()
        };

        // The program waits to be given a line, and is given one.
        wait_long(cx, "the program to run", &|debugger| debugger.takes_input());
        debugger.update(cx, |debugger, cx| debugger.send_input("one two", cx));

        // The breakpoint with terms lets three rounds pass.
        wait_long(cx, "the breakpoint with terms", &|debugger| at_line(debugger, 7));
        debugger.read_with(cx, |debugger, _| {
            assert_eq!((held(debugger, "step").as_deref(), held(debugger, "total").as_deref()), (Some("4"), Some("6")), "{:#?}", debugger.variable_rows());
            let printed: Vec<&str> = debugger.output().iter().filter(|line| line.kind == OutputKind::Program).map(|line| line.text.as_str()).collect();
            assert_eq!(printed, ["step 1", "step 2", "step 3"]);
        });

        // The pointer on a name shows what it holds.
        tab.update(cx, |_, cx| cx.emit(EditorEvent::HoverRequested(program.find("total += step").unwrap() + 2)));
        for _ in 0..500 {
            cx.run_until_parked();
            if tab.read_with(cx, |tab, _| tab.has_hover()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(tab.read_with(cx, |tab, _| tab.shown_value()).as_deref(), Some("total = 6"));

        // A breakpoint on a line the program has code for in several
        // places stops it once each time round, not once for each place.
        tab.update(cx, |tab, cx| tab.toggle_breakpoint(7, cx));
        cx.run_until_parked();
        debugger.update(cx, |debugger, cx| debugger.start_or_continue(cx));
        wait_long(cx, "the line that prints", &|debugger| at_line(debugger, 8));
        debugger.read_with(cx, |debugger, _| assert_eq!(held(debugger, "step").as_deref(), Some("4")));
        debugger.update(cx, |debugger, cx| debugger.start_or_continue(cx));
        wait_long(cx, "the next round", &|debugger| at_line(debugger, 8) && held(debugger, "step").as_deref() == Some("5"));
        debugger.read_with(cx, |debugger, _| assert!(debugger.output().iter().any(|line| line.text == "step 4"), "{:?}", debugger.output()));
        // A step from it goes to the next line there is.
        debugger.update(cx, |debugger, cx| debugger.step_over(cx));
        wait_long(cx, "the step", &|debugger| debugger.state() == State::Stopped && debugger.frame().is_some() && debugger.status().is_some_and(|(said, _)| said == "Stopped after a step."));
        debugger.read_with(cx, |debugger, _| assert_ne!(debugger.frames()[debugger.frame().unwrap()].line, 8, "{:#?}", debugger.frames()));

        // The program is run to a line.
        debugger.update(cx, |debugger, cx| debugger.run_to(&main, 9, cx));
        wait_long(cx, "the line run to", &|debugger| at_line(debugger, 10));
        debugger.read_with(cx, |debugger, _| assert_eq!(debugger.status(), Some(("Stopped at the line of the cursor.", false))));
        tab.read_with(cx, |tab, _| assert_eq!(tab.breakpoint_lines(), [6, 7]));

        // Let go, it panics, and is stopped where it does.
        debugger.update(cx, |debugger, cx| debugger.start_or_continue(cx));
        wait_long(cx, "the panic", &|debugger| debugger.state() == State::Stopped && debugger.frame().is_some() && debugger.status().is_some_and(|(_, is_error)| is_error));
        debugger.read_with(cx, |debugger, _| {
            assert_eq!(debugger.status(), Some(("The program panicked.", true)));
            let shown = &debugger.frames()[debugger.frame().unwrap()];
            assert_eq!((shown.path.as_deref(), shown.line), (Some(main.as_path()), 12), "{:#?}", debugger.frames());
            // What the panic says has been printed by then. LLDB hands on
            // all the program writes as one stream.
            assert!(debugger.output().iter().any(|line| line.text.contains("too many words: 2")), "{:#?}", debugger.output());
        });
        debugger.update(cx, |debugger, cx| debugger.stop(cx));
        wait_long(cx, "the end", &|debugger| debugger.state() == State::Idle && debugger.session.is_none());
    }

    /// How the real adapter reads the number of times a line must be reached.
    #[gpui::test]
    #[ignore]
    fn real_lldb_counts_the_times_a_line_is_reached(cx: &mut TestAppContext) {
        let program = "fn main() {\n    let mut total = 0;\n    for step in 1..=5 {\n        total += step;\n    }\n    println!(\"total {total}\");\n}\n";
        let folder = TempProject::new(&[("main.rs", program)]);
        let main = folder.root.join("main.rs");
        let built = command::run("rustc -g main.rs -o app", &folder.root, Duration::from_secs(300), &AtomicBool::new(false)).unwrap();
        assert_eq!(built.exit_code, Some(0), "{}", built.output);
        let project = cx.new(|_| Project::new());
        project.update(cx, |project, cx| project.set_root(&folder.root, cx).unwrap());
        let root = folder.root.clone();
        let debugger = cx.new(|cx| Debugger::with(project.clone(), Arc::new(start_adapter), Arc::new(move |_: &Path| Ok(vec![launch("Debug app", &root)])), cx));
        debugger.update(cx, |debugger, cx| {
            debugger.set_terms(&main, 3, Terms { condition: None, hits: Some("3".to_string()) }, cx);
            debugger.start(None, cx);
        });
        cx.executor().allow_parking();
        let held = |debugger: &Debugger, name: &str| debugger.variable_rows().iter().find(|row| row.name == name).map(|row| row.value.clone());
        let mut seen = Vec::new();
        for _ in 0..1500 {
            cx.run_until_parked();
            let (state, step) = debugger.read_with(cx, |debugger, _| (debugger.state(), held(debugger, "step")));
            match (state, step) {
                (State::Idle, _) => break,
                (State::Stopped, Some(step)) => {
                    seen.push(step);
                    debugger.update(cx, |debugger, cx| debugger.start_or_continue(cx));
                }
                _ => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        // From the third time on, every time.
        assert_eq!(seen, ["3", "4", "5"], "{:#?}", debugger.read_with(cx, |debugger, _| debugger.output().to_vec()));
    }

    #[test]
    fn a_program_is_given_a_pipe_to_read_where_that_is_known_how() {
        let root = Path::new("/work/app");
        let told = |launch: &Launch| {
            let mut arguments = launch.arguments.clone();
            let input = program_input(launch, &mut arguments);
            (input.map(|input| input.pipe.clone()), arguments)
        };
        // LLDB is told before it starts the program, after whatever the
        // configuration has it do then. The pipe goes when it is let go of.
        let mut plain = launch("Debug app", root);
        plain.arguments["preRunCommands"] = json!(["settings set target.max-children-count 9"]);
        let (pipe, arguments) = told(&plain);
        let pipe = pipe.expect("no pipe was made");
        assert_eq!(arguments["preRunCommands"], json!(["settings set target.max-children-count 9", format!("settings set target.input-path \"{}\"", pipe.display())]));
        assert!(!pipe.exists() && !pipe.parent().unwrap().exists());
        // A configuration that sees to the input itself is left alone, as
        // are a program already running and an adapter that is not LLDB.
        for (key, said) in [("stdio", json!(["in.txt"])), ("console", json!("integratedTerminal")), ("runInTerminal", json!(true))] {
            let mut own = launch("Debug app", root);
            own.arguments[key] = said;
            assert_eq!(told(&own), (None, own.arguments.clone()));
        }
        let attached = Launch { request: "attach".to_string(), ..launch("Debug app", root) };
        assert_eq!(told(&attached), (None, attached.arguments.clone()));
        let python = Launch { adapter: Adapter::known("debugpy").unwrap(), ..launch("Debug app", root) };
        assert_eq!(told(&python), (None, python.arguments.clone()));
    }

    #[test]
    fn the_file_of_configurations_is_read() {
        let root = Path::new("/work/app");
        let launches = parse_config(
            r#"{
                "adapters": {"mine": {"command": "/opt/dap/mine", "args": ["--stdio"]}},
                "configurations": [
                    {"name": "Run it", "build": " make debug ", "program": "build/app", "args": ["--fast"], "env": ["HOME_DIR=${workspaceFolder}/home"]},
                    {"adapter": "debugpy", "program": "/abs/main.py", "cwd": "scripts", "justMyCode": false, "exceptions": ["raised", 7]},
                    {"name": "Hold", "adapter": "mine", "request": "attach", "pid": 42}
                ]
            }"#,
            root,
        )
        .unwrap();
        assert_eq!(launches.len(), 3);
        assert_eq!((launches[0].name.as_str(), launches[0].build.as_deref()), ("Run it", Some("make debug")));
        assert_eq!(launches[0].adapter, Adapter { name: "lldb".into(), command: "lldb-dap".into(), args: vec![] });
        assert_eq!(
            launches[0].arguments,
            json!({"program": "/work/app/build/app", "args": ["--fast"], "env": ["HOME_DIR=/work/app/home"], "cwd": "/work/app"})
        );
        assert_eq!(launches[1].name, "Configuration 2");
        assert_eq!(launches[1].adapter.args, ["-m", "debugpy.adapter"]);
        assert_eq!(launches[1].arguments, json!({"program": "/abs/main.py", "cwd": "/work/app/scripts", "justMyCode": false}));
        // Which errors to stop at is said to geckon, not to the adapter.
        assert_eq!(launches[1].exceptions, ["raised"]);
        assert!(launches[0].exceptions.is_empty());
        assert_eq!((launches[2].request.as_str(), launches[2].adapter.command.as_str()), ("attach", "/opt/dap/mine"));
        assert_eq!(launches[2].arguments, json!({"pid": 42, "cwd": "/work/app"}));
        // The example a new file starts with can be read.
        assert_eq!(parse_config(TEMPLATE, root).unwrap()[0].build.as_deref(), Some("make"));

        let wrong = |text: &str| parse_config(text, root).unwrap_err();
        assert!(wrong("{").starts_with("debug.json could not be read"));
        assert_eq!(wrong("{}"), "debug.json has no \"configurations\" list");
        assert_eq!(wrong(r#"{"configurations": []}"#), "debug.json lists no configurations");
        assert!(wrong(r#"{"configurations": [{"name": "A", "adapter": "gdb"}]}"#).starts_with("A: there is no adapter named gdb"));
        assert_eq!(wrong(r#"{"configurations": [{"name": "A", "request": "run"}]}"#), "A: \"request\" is launch or attach, not run");
        assert_eq!(wrong(r#"{"adapters": {"x": {}}, "configurations": [{}]}"#), "the adapter x has no \"command\"");
    }

    #[test]
    fn the_programs_of_a_cargo_project_can_each_be_debugged() {
        let root = Path::new("/work/app");
        let metadata = json!({
            "target_directory": "/work/app/target",
            "packages": [
                {"name": "helper", "manifest_path": "/work/app/helper/Cargo.toml", "targets": [
                    {"name": "helper", "kind": ["bin"]},
                ]},
                {"name": "app", "manifest_path": "/work/app/Cargo.toml", "default_run": "serve", "targets": [
                    {"name": "app", "kind": ["lib"]},
                    {"name": "tool", "kind": ["bin"]},
                    {"name": "serve", "kind": ["bin"]},
                    {"name": "checks", "kind": ["test"]},
                ]},
            ],
        });
        let launches = cargo_launches(&metadata, root);
        let names: Vec<&str> = launches.iter().map(|launch| launch.name.as_str()).collect();
        assert_eq!(names, ["Debug serve", "Debug tool", "Debug helper"]);
        assert_eq!(launches[0].build.as_deref(), Some("cargo build --package app --bin serve"));
        assert_eq!(launches[0].arguments, json!({"program": "/work/app/target/debug/serve", "args": [], "cwd": "/work/app"}));
        assert!(cargo_launches(&json!({}), root).is_empty());

        // A folder that says nothing about what to run says so.
        let folder = TempProject::new(&[("notes.txt", "hello\n")]);
        assert!(find_launches(&folder.root).unwrap_err().starts_with("Nothing here says what to debug."));
        std::fs::create_dir_all(folder.root.join(".geckon")).unwrap();
        std::fs::write(config_file(&folder.root), r#"{"configurations": [{"name": "Go", "program": "a.out"}]}"#).unwrap();
        let found = find_launches(&folder.root).unwrap();
        assert_eq!(found[0].arguments["program"], json!(folder.root.join("a.out")));
    }

    #[gpui::test]
    fn a_program_is_stopped_at_a_breakpoint_looked_into_and_stepped(cx: &mut TestAppContext) {
        let folder = TempProject::new(&[("main.rs", "fn main() {\n    let total = add(2, 3);\n    println!(\"{total}\");\n}\n"), ("lib.rs", "pub fn add() {}\n")]);
        let main = folder.root.join("main.rs");
        let root = folder.root.clone();
        let source = main.clone();
        let (project, debugger) = debugger_with(
            &folder,
            vec![launch("Debug app", &folder.root)],
            move |mut adapter| {
                let asked = adapter.begin(1);
                assert_eq!(asked[0], json!({"source": {"path": source}, "breakpoints": [{"line": 2}]}));
                adapter.event("output", json!({"category": "stdout", "output": "starting"}));
                adapter.event("output", json!({"category": "stdout", "output": " up\nready\n"}));
                adapter.event("output", json!({"category": "telemetry", "output": "ignored\n"}));
                adapter.event("stopped", json!({"reason": "breakpoint", "threadId": 7, "allThreadsStopped": true}));
                let threads = adapter.expect("threads");
                adapter.reply(&threads, json!({"threads": [{"id": 7, "name": "main"}, {"id": 8, "name": "worker"}]}));
                let stack = adapter.expect("stackTrace");
                assert_eq!(stack["arguments"]["threadId"], 7);
                adapter.reply(&stack, json!({"stackFrames": [
                    {"id": 100, "name": "core::fmt::write", "source": {"path": "/rustc/abc/library/core/src/fmt/mod.rs"}, "line": 1200, "column": 1},
                    {"id": 101, "name": "app::main", "source": {"path": source}, "line": 2, "column": 5},
                    {"id": 102, "name": "start", "line": 0},
                ]}));
                let scopes = adapter.expect("scopes");
                assert_eq!(scopes["arguments"]["frameId"], 101);
                adapter.reply(&scopes, json!({"scopes": [
                    {"name": "Locals", "variablesReference": 10},
                    {"name": "Globals", "variablesReference": 11, "expensive": true},
                ]}));
                let locals = adapter.expect("variables");
                assert_eq!(locals["arguments"]["variablesReference"], 10);
                adapter.reply(&locals, json!({"variables": [
                    {"name": "total", "value": "5", "type": "i32", "variablesReference": 0},
                    {"name": "words", "value": "size=2", "type": "Vec<String>", "variablesReference": 20},
                ]}));
                // The user opens `words`.
                let words = adapter.expect("variables");
                assert_eq!(words["arguments"]["variablesReference"], 20);
                adapter.reply(&words, json!({"variables": [
                    {"name": "[0]", "value": "\"one\"", "type": "String", "variablesReference": 0},
                    {"name": "[1]", "value": "\"two\"", "type": "String", "variablesReference": 0},
                ]}));
                // And works something out.
                let asked = adapter.expect("evaluate");
                assert_eq!(asked["arguments"], json!({"expression": "total + 1", "context": "repl", "frameId": 101}));
                adapter.reply(&asked, json!({"result": "6", "variablesReference": 0}));
                let asked = adapter.expect("evaluate");
                adapter.refuse(&asked, "use of undeclared identifier 'nope'");

                // A step: the program stops on the next line, with `words`
                // under another reference, and it is opened again unasked.
                let step = adapter.expect("next");
                assert_eq!(step["arguments"]["threadId"], 7);
                adapter.reply(&step, json!({}));
                adapter.event("stopped", json!({"reason": "step", "threadId": 7}));
                let threads = adapter.expect("threads");
                adapter.reply(&threads, json!({"threads": [{"id": 7, "name": "main"}]}));
                let stack = adapter.expect("stackTrace");
                adapter.reply(&stack, json!({"stackFrames": [{"id": 201, "name": "app::main", "source": {"path": source}, "line": 3}]}));
                let scopes = adapter.expect("scopes");
                adapter.reply(&scopes, json!({"scopes": [{"name": "Locals", "variablesReference": 30}]}));
                let locals = adapter.expect("variables");
                adapter.reply(&locals, json!({"variables": [
                    {"name": "total", "value": "5", "type": "i32", "variablesReference": 0},
                    {"name": "words", "value": "size=2", "type": "Vec<String>", "variablesReference": 40},
                ]}));
                let words = adapter.expect("variables");
                assert_eq!(words["arguments"]["variablesReference"], 40);
                adapter.reply(&words, json!({"variables": [{"name": "[0]", "value": "\"one\"", "variablesReference": 0}]}));

                // A breakpoint set while the program stands is sent at once,
                // and one that cannot be placed is said to be so.
                let more = adapter.expect("setBreakpoints");
                assert_eq!(more["arguments"]["breakpoints"], json!([{"line": 2}, {"line": 4}]));
                adapter.reply(&more, json!({"breakpoints": [{"verified": true}, {"verified": false}]}));

                // Going on, the program runs to its end.
                let go = adapter.expect("continue");
                adapter.reply(&go, json!({"allThreadsContinued": true}));
                adapter.event("output", json!({"category": "stderr", "output": "bye\n"}));
                adapter.event("exited", json!({"exitCode": 3}));
                adapter.event("terminated", json!({}));
                let bye = adapter.expect("disconnect");
                assert_eq!(bye["arguments"]["terminateDebuggee"], true);
                adapter.reply(&bye, json!({}));
            },
            cx,
        );

        // A breakpoint is set in the tab of the file, and the debugger knows.
        let tab = project.update(cx, |project, cx| project.open(&main, cx).unwrap());
        tab.update(cx, |tab, cx| tab.toggle_breakpoint(1, cx));
        cx.run_until_parked();
        debugger.read_with(cx, |debugger, _| assert_eq!(debugger.breakpoints(), [(main.clone(), 1, true)]));
        // Another file is on screen when the program stops.
        project.update(cx, |project, cx| project.open(&root.join("lib.rs"), cx).unwrap());

        debugger.update(cx, |debugger, cx| debugger.start_or_continue(cx));
        cx.executor().allow_parking();
        wait_until(cx, |cx| debugger.read_with(cx, |debugger, _| debugger.state() == State::Stopped && debugger.variable_rows().len() == 4));
        debugger.read_with(cx, |debugger, _| {
            assert_eq!(debugger.status(), Some(("Stopped at a breakpoint.", false)));
            assert_eq!(debugger.launch_name(), Some("Debug app"));
            assert_eq!(debugger.threads().len(), 2);
            assert_eq!(debugger.thread(), Some(7));
            // The innermost call whose code is here is the one shown.
            assert_eq!(debugger.frames().len(), 3);
            assert_eq!(debugger.frame(), Some(1));
            let rows = debugger.variable_rows();
            let rows: Vec<(usize, &str, &str, bool, bool)> =
                rows.iter().map(|row| (row.path.len(), row.name.as_str(), row.value.as_str(), row.has_parts, row.open)).collect();
            assert_eq!(rows, [
                (1, "Locals", "", true, true),
                (2, "total", "5", false, false),
                (2, "words", "size=2", true, false),
                (1, "Globals", "", true, false),
            ]);
            let said: Vec<&str> = debugger.output().iter().map(|line| line.text.as_str()).collect();
            assert_eq!(said, ["starting up", "ready"]);
        });
        // Its file is brought up with the line marked and the cursor on it.
        project.read_with(cx, |project, cx| {
            let shown = project.active_editor().unwrap().read(cx);
            assert_eq!(shown.buffer().path(), Some(main.as_path()));
            assert_eq!(shown.stopped_line(), Some(1));
            assert_eq!(shown.cursor_line_and_column().0, 2);
        });

        debugger.update(cx, |debugger, cx| debugger.toggle_variable(&[0, 1], cx));
        wait_until(cx, |cx| debugger.read_with(cx, |debugger, _| debugger.variable_rows().len() == 6));
        debugger.update(cx, |debugger, cx| {
            debugger.evaluate("total + 1", cx);
            debugger.evaluate(" nope ", cx);
        });
        wait_until(cx, |cx| debugger.read_with(cx, |debugger, _| debugger.output().len() == 6));
        debugger.read_with(cx, |debugger, _| {
            let said: Vec<(OutputKind, &str)> = debugger.output()[2..].iter().map(|line| (line.kind, line.text.as_str())).collect();
            assert_eq!(said, [
                (OutputKind::Asked, "> total + 1"),
                (OutputKind::Asked, "> nope"),
                (OutputKind::Note, "6"),
                (OutputKind::Error, "use of undeclared identifier 'nope'"),
            ]);
        });

        // A step: nothing is shown of the old stop, and then all of the new.
        debugger.update(cx, |debugger, cx| {
            debugger.step_over(cx);
            assert_eq!(debugger.state(), State::Running);
            assert!(debugger.frames().is_empty() && debugger.variable_rows().is_empty());
        });
        tab.read_with(cx, |tab, _| assert_eq!(tab.stopped_line(), None));
        wait_until(cx, |cx| debugger.read_with(cx, |debugger, _| debugger.state() == State::Stopped && debugger.variable_rows().len() == 4));
        debugger.read_with(cx, |debugger, _| {
            assert_eq!(debugger.status(), Some(("Stopped after a step.", false)));
            let rows = debugger.variable_rows();
            assert_eq!((rows[2].name.as_str(), rows[2].open), ("words", true));
            assert_eq!((rows[3].name.as_str(), rows[3].path.as_slice()), ("[0]", &[0, 1, 0][..]));
        });
        tab.read_with(cx, |tab, _| assert_eq!(tab.stopped_line(), Some(2)));

        tab.update(cx, |tab, cx| tab.toggle_breakpoint(3, cx));
        wait_until(cx, |cx| debugger.read_with(cx, |debugger, _| debugger.breakpoints().iter().any(|(_, _, placed)| !placed)));
        debugger.read_with(cx, |debugger, _| assert_eq!(debugger.breakpoints(), [(main.clone(), 1, true), (main.clone(), 3, false)]));

        debugger.update(cx, |debugger, cx| debugger.start_or_continue(cx));
        wait_until(cx, |cx| debugger.read_with(cx, |debugger, _| debugger.state() == State::Idle && debugger.session.is_none()));
        debugger.read_with(cx, |debugger, _| {
            assert_eq!(debugger.status(), Some(("The program exited with code 3.", true)));
            assert_eq!(debugger.output().last().map(|line| (line.kind, line.text.as_str())), Some((OutputKind::Error, "bye")));
            assert!(debugger.frames().is_empty() && debugger.threads().is_empty());
        });
        tab.read_with(cx, |tab, _| assert_eq!(tab.stopped_line(), None));
    }

    #[gpui::test]
    fn terms_errors_a_line_to_run_to_values_and_input(cx: &mut TestAppContext) {
        use std::io::BufRead;

        let folder = TempProject::new(&[("main.rs", "fn main() {\n    let total = add(2, 3);\n    println!(\"{total}\");\n    done();\n}\n"), ("lib.rs", "pub fn add() {}\n")]);
        let (main, lib) = (folder.root.join("main.rs"), folder.root.join("lib.rs"));
        let (source, library) = (main.clone(), lib.clone());
        // Plays what is asked at a stop: the threads and the stack, and,
        // of a stop that is shown, the variables.
        let stack = move |adapter: &mut FakeAdapter, line: usize, address: &str, shown: bool| {
            let threads = adapter.expect("threads");
            adapter.reply(&threads, json!({"threads": [{"id": 1, "name": "main"}]}));
            let stack = adapter.expect("stackTrace");
            adapter.reply(&stack, json!({"stackFrames": [{"id": line, "name": "app::main", "source": {"path": source}, "line": line, "instructionPointerReference": address}]}));
            if shown {
                let scopes = adapter.expect("scopes");
                adapter.reply(&scopes, json!({"scopes": []}));
            }
        };
        let source = main.clone();
        // The configuration asks for one more kind of error to stop at.
        let asked_for = Launch { exceptions: vec!["cpp_throw".to_string(), "unheard_of".to_string()], ..launch("Debug app", &folder.root) };
        let (project, debugger) = debugger_with(
            &folder,
            vec![asked_for],
            move |mut adapter| {
                let hello = adapter.expect("initialize");
                adapter.reply(&hello, json!({
                    "supportsConfigurationDoneRequest": true,
                    "supportsConditionalBreakpoints": true,
                    "supportsHitConditionalBreakpoints": true,
                    "supportsFunctionBreakpoints": true,
                    "exceptionBreakpointFilters": [
                        {"filter": "cpp_throw", "label": "C++ Throw", "default": false},
                        {"filter": "cpp_catch", "label": "C++ Catch", "default": false},
                        {"filter": "uncaught", "label": "Uncaught", "default": true},
                    ],
                }));
                // The program is started with a pipe to read from.
                let launch = adapter.expect("launch");
                let told = launch["arguments"]["preRunCommands"][0].as_str().expect("no way in for input").to_string();
                let pipe = told.strip_prefix("settings set target.input-path \"").and_then(|pipe| pipe.strip_suffix('"')).expect(&told).to_string();
                adapter.event("initialized", json!({}));
                // Breakpoints go with their terms.
                let asked = adapter.expect("setBreakpoints");
                assert_eq!(asked["arguments"], json!({"source": {"path": library}, "breakpoints": [{"line": 1, "hitCondition": "3"}]}));
                adapter.reply(&asked, json!({"breakpoints": [{"verified": true, "id": 1}]}));
                let asked = adapter.expect("setBreakpoints");
                assert_eq!(asked["arguments"], json!({"source": {"path": source}, "breakpoints": [{"line": 2, "condition": "total > 3"}]}));
                adapter.reply(&asked, json!({"breakpoints": [{"verified": true, "id": 2}]}));
                // The errors the adapter stops at unasked are asked for,
                // and the function that panics go through.
                let errors = adapter.expect("setExceptionBreakpoints");
                assert_eq!(errors["arguments"], json!({"filters": ["cpp_throw", "uncaught"]}));
                adapter.reply(&errors, json!({}));
                let functions = adapter.expect("setFunctionBreakpoints");
                assert_eq!(functions["arguments"], json!({"breakpoints": [{"name": "rust_panic"}]}));
                adapter.reply(&functions, json!({"breakpoints": [{"verified": true, "id": 9}]}));
                let done = adapter.expect("configurationDone");
                adapter.reply(&done, json!({}));
                adapter.reply(&launch, json!({}));

                // The program asks for a name and reads what is typed.
                adapter.event("output", json!({"category": "stdout", "output": "name? "}));
                let mut reading = std::io::BufReader::new(std::fs::File::open(&pipe).unwrap());
                let mut typed = String::new();
                reading.read_line(&mut typed).unwrap();
                adapter.event("output", json!({"category": "stdout", "output": format!("hello {typed}")}));
                // Told there is no more, it reads nothing further.
                typed.clear();
                assert_eq!(reading.read_line(&mut typed).unwrap(), 0);
                adapter.event("output", json!({"category": "stdout", "output": "no more\n"}));

                // It panics, which stops it where all panics pass.
                adapter.event("stopped", json!({"reason": "function breakpoint", "description": "breakpoint 9.1", "threadId": 1, "hitBreakpointIds": [9]}));
                stack(&mut adapter, 2, "0x1000", true);
                // The pointer rests on a name in the file.
                let asked = adapter.expect("evaluate");
                assert_eq!(asked["arguments"], json!({"expression": "total", "context": "hover", "frameId": 2}));
                adapter.reply(&asked, json!({"result": "5", "type": "i32", "variablesReference": 0}));

                // Run to a line: it is asked for with the breakpoints, the
                // program let go, and once it has stopped taken back.
                let asked = adapter.expect("setBreakpoints");
                assert_eq!(asked["arguments"]["breakpoints"], json!([{"line": 2, "condition": "total > 3"}, {"line": 4}]));
                adapter.reply(&asked, json!({"breakpoints": [{"verified": true, "id": 2}, {"verified": true, "id": 7}]}));
                let go = adapter.expect("continue");
                adapter.reply(&go, json!({}));
                adapter.event("stopped", json!({"reason": "breakpoint", "threadId": 1, "hitBreakpointIds": [7]}));
                let asked = adapter.expect("setBreakpoints");
                assert_eq!(asked["arguments"]["breakpoints"], json!([{"line": 2, "condition": "total > 3"}]));
                adapter.reply(&asked, json!({"breakpoints": [{"verified": true, "id": 2}]}));
                stack(&mut adapter, 4, "0x2000", true);

                // Let go on from a line, the program is not stopped again
                // further along the same line, but is when it comes round
                // to it again.
                let go = adapter.expect("continue");
                adapter.reply(&go, json!({}));
                adapter.event("stopped", json!({"reason": "breakpoint", "threadId": 1}));
                stack(&mut adapter, 4, "0x2010", false);
                let go = adapter.expect("continue");
                adapter.reply(&go, json!({}));
                adapter.event("output", json!({"category": "stdout", "output": "round again\n"}));
                adapter.event("stopped", json!({"reason": "breakpoint", "threadId": 1}));
                stack(&mut adapter, 4, "0x2000", true);

                // A line with nothing to stop at is said to be one.
                let asked = adapter.expect("setBreakpoints");
                assert_eq!(asked["arguments"]["breakpoints"], json!([{"line": 2, "condition": "total > 3"}, {"line": 5}]));
                adapter.reply(&asked, json!({"breakpoints": [{"verified": true, "id": 2}, {"verified": false}]}));
                let asked = adapter.expect("setBreakpoints");
                assert_eq!(asked["arguments"]["breakpoints"], json!([{"line": 2, "condition": "total > 3"}]));
                adapter.reply(&asked, json!({"breakpoints": [{"verified": true, "id": 2}]}));

                // Errors are no longer to stop the program.
                let errors = adapter.expect("setExceptionBreakpoints");
                assert_eq!(errors["arguments"], json!({"filters": []}));
                let functions = adapter.expect("setFunctionBreakpoints");
                assert_eq!(functions["arguments"], json!({"breakpoints": []}));
                adapter.reply(&functions, json!({"breakpoints": []}));
                let bye = adapter.expect("disconnect");
                adapter.reply(&bye, json!({}));
            },
            cx,
        );
        cx.executor().allow_parking();
        let tab = project.update(cx, |project, cx| project.open(&main, cx).unwrap());
        cx.run_until_parked();
        let when = Terms { condition: Some("total > 3".to_string()), hits: None };
        let often = Terms { condition: None, hits: Some("3".to_string()) };
        debugger.update(cx, |debugger, cx| {
            // In an open file the tab is given the terms, and the debugger
            // hears of them from it; a file that is not open is kept here.
            debugger.set_terms(&main, 1, when.clone(), cx);
            debugger.set_terms(&lib, 0, often.clone(), cx);
        });
        cx.run_until_parked();
        tab.read_with(cx, |tab, _| assert_eq!(tab.breakpoint_terms(), [(1, when.clone())]));
        debugger.update(cx, |debugger, cx| {
            assert_eq!(debugger.breakpoints(), [(lib.clone(), 0, true), (main.clone(), 1, true)]);
            assert_eq!(debugger.saved_terms(), [(lib.clone(), 0, often.clone()), (main.clone(), 1, when.clone())]);
            assert_eq!(debugger.terms_of(&main, 1), when);
            assert!(debugger.terms_of(&main, 2).is_empty() && debugger.stops_on_errors() && !debugger.takes_input());
            debugger.start_or_continue(cx);
        });

        // What is typed while the program runs is for the program.
        let printed = |debugger: &Debugger| debugger.output().iter().map(|line| line.text.clone()).collect::<Vec<_>>();
        wait_until(cx, |cx| debugger.read_with(cx, |debugger, _| debugger.takes_input() && printed(debugger) == ["name? "]));
        debugger.update(cx, |debugger, cx| debugger.send_input("Ada", cx));
        wait_until(cx, |cx| debugger.read_with(cx, |debugger, _| printed(debugger).len() == 3));
        debugger.update(cx, |debugger, cx| {
            assert_eq!(printed(debugger), ["name? ", "Ada", "hello Ada"]);
            assert_eq!(debugger.output()[1].kind, OutputKind::Typed);
            debugger.end_input(cx);
            assert!(!debugger.takes_input());
        });

        // A panic stops the program, and says so.
        wait_until(cx, |cx| debugger.read_with(cx, |debugger, _| debugger.state() == State::Stopped && debugger.frame() == Some(0)));
        debugger.read_with(cx, |debugger, _| {
            assert_eq!(debugger.status(), Some(("The program panicked.", true)));
            assert!(printed(debugger).contains(&"no more".to_string()));
        });
        // The pointer on a name shows what the name holds.
        tab.update(cx, |tab, cx| {
            assert_eq!(tab.stopped_line(), Some(1));
            let on_total = tab.text().find("total").unwrap() + 2;
            cx.emit(EditorEvent::HoverRequested(on_total));
        });
        wait_until(cx, |cx| tab.read_with(cx, |tab, _| tab.has_hover()));

        // The program is run to the line of the cursor.
        debugger.update(cx, |debugger, cx| debugger.run_to(&main, 3, cx));
        wait_until(cx, |cx| debugger.read_with(cx, |debugger, _| debugger.state() == State::Stopped && debugger.frames().first().is_some_and(|frame| frame.line == 4)));
        debugger.read_with(cx, |debugger, _| assert_eq!(debugger.status(), Some(("Stopped at the line of the cursor.", false))));
        tab.read_with(cx, |tab, _| assert_eq!((tab.stopped_line(), tab.breakpoint_lines()), (Some(3), vec![1])));

        // Going on from there, the next stop shown is the next time round.
        debugger.update(cx, |debugger, cx| debugger.start_or_continue(cx));
        wait_until(cx, |cx| {
            debugger.read_with(cx, |debugger, _| debugger.state() == State::Stopped && debugger.frame() == Some(0) && printed(debugger).contains(&"round again".to_string()))
        });
        debugger.read_with(cx, |debugger, _| assert_eq!(debugger.frames()[0].address, Some(0x2000)));

        // A line the program has no code for cannot be run to.
        debugger.update(cx, |debugger, cx| debugger.run_to(&main, 4, cx));
        wait_until(cx, |cx| debugger.read_with(cx, |debugger, _| printed(debugger).last().is_some_and(|last| last.starts_with("There is no code"))));
        debugger.update(cx, |debugger, cx| {
            assert_eq!(debugger.state(), State::Stopped);
            debugger.set_stop_on_errors(false, cx);
            debugger.stop(cx);
        });
        wait_until(cx, |cx| debugger.read_with(cx, |debugger, _| debugger.state() == State::Idle && debugger.session.is_none()));
    }

    #[gpui::test]
    fn what_goes_wrong_is_said_and_a_session_can_be_stopped(cx: &mut TestAppContext) {
        let folder = TempProject::new(&[("main.rs", "fn main() {}\n")]);
        let main = folder.root.join("main.rs");
        let mut failing = launch("Fails to build", &folder.root);
        failing.build = Some("echo no such crate; exit 1".to_string());
        let mut built = launch("Builds", &folder.root);
        built.build = Some("true".to_string());
        let refused = launch("Refused", &folder.root);
        let (_project, debugger) = debugger_with(
            &folder,
            vec![failing, built, refused],
            |mut adapter| {
                let hello = adapter.expect("initialize");
                adapter.reply(&hello, json!({}));
                let launch = adapter.expect("launch");
                if launch["arguments"]["refuse"] == true {
                    adapter.refuse(&launch, "no such program");
                    return;
                }
                // An adapter that wants no word that all is set gets none.
                adapter.event("initialized", json!({}));
                adapter.reply(&launch, json!({}));
                let asked = adapter.0.receive();
                assert_eq!(asked["command"], "setExceptionBreakpoints");
                // It asks for a terminal, which there is none of to give.
                adapter.0.send(json!({"seq": 9, "type": "request", "command": "runInTerminal", "arguments": {}}));
                let answer = adapter.0.receive();
                assert_eq!((&answer["type"], &answer["request_seq"], &answer["success"]), (&json!("response"), &json!(9), &json!(false)));
                adapter.event("output", json!({"category": "console", "output": "no terminal\n"}));
                // Paused with no thread known yet, it is asked which there are.
                let threads = adapter.expect("threads");
                adapter.reply(&threads, json!({"threads": [{"id": 4, "name": "main"}]}));
                assert_eq!(adapter.expect("pause")["arguments"]["threadId"], 4);
                adapter.expect("disconnect");
                // It never says goodbye, and is stopped all the same.
            },
            cx,
        );
        cx.executor().allow_parking();
        let settled = |cx: &mut TestAppContext, state: State| {
            wait_until(cx, |cx| debugger.read_with(cx, |debugger, _| debugger.state() == state && debugger.status().is_none_or(|(text, _)| !text.ends_with('…'))));
        };

        // With several ways to debug and none chosen, the choice is asked for.
        let asked = Rc::new(RefCell::new(Vec::new()));
        let heard = asked.clone();
        let _listening = cx.update(|cx| {
            cx.subscribe(&debugger, move |_, event: &DebuggerEvent, _| {
                if let DebuggerEvent::Choose(names) = event {
                    *heard.borrow_mut() = names.clone();
                }
            })
        });
        debugger.update(cx, |debugger, cx| debugger.start_or_continue(cx));
        wait_until(cx, |_| !asked.borrow().is_empty());
        assert_eq!(*asked.borrow(), ["Fails to build", "Builds", "Refused"]);
        debugger.read_with(cx, |debugger, _| assert_eq!((debugger.state(), debugger.status()), (State::Idle, None)));

        // A build that fails shows what it said.
        debugger.update(cx, |debugger, cx| debugger.start(Some("Fails to build".to_string()), cx));
        wait_until(cx, |cx| debugger.read_with(cx, |debugger, _| debugger.state() == State::Idle));
        debugger.read_with(cx, |debugger, _| {
            assert_eq!(debugger.status(), Some(("The build failed, so there is nothing to debug.", true)));
            let said: Vec<&str> = debugger.output().iter().map(|line| line.text.as_str()).collect();
            assert_eq!(said, ["$ echo no such crate; exit 1", "no such crate"]);
        });

        // A program the adapter cannot start says why.
        debugger.update(cx, |debugger, cx| {
            debugger.find_launches = Arc::new({
                let root = folder.root.clone();
                move |_: &Path| {
                    let mut refused = launch("Refused", &root);
                    refused.arguments["refuse"] = json!(true);
                    Ok(vec![refused])
                }
            });
            debugger.start(None, cx);
        });
        wait_until(cx, |cx| debugger.read_with(cx, |debugger, _| debugger.state() == State::Idle));
        debugger.read_with(cx, |debugger, _| {
            assert_eq!(debugger.status(), Some(("The program could not be started: no such program", true)));
        });

        // One that starts runs until it is stopped. Breakpoints of files
        // that are not open are sent too, and those of files that are gone
        // are not kept.
        debugger.update(cx, |debugger, cx| {
            let root = folder.root.clone();
            debugger.find_launches = Arc::new(move |_: &Path| {
                let mut built = launch("Builds", &root);
                built.build = Some("true".to_string());
                Ok(vec![built])
            });
            debugger.restore_breakpoints(vec![(main.clone(), vec![0, 0]), (folder.root.join("gone.rs"), vec![3])], cx);
            assert_eq!(debugger.saved_breakpoints(), [(main.clone(), vec![0])]);
            debugger.remove_breakpoint(&main, 0, cx);
            assert!(debugger.breakpoints().is_empty());
            debugger.start(None, cx);
        });
        settled(cx, State::Running);
        wait_until(cx, |cx| debugger.read_with(cx, |debugger, _| debugger.output().last().is_some_and(|line| line.text == "no terminal")));
        debugger.update(cx, |debugger, cx| {
            assert_eq!(debugger.launch_name(), Some("Builds"));
            debugger.pause(cx);
        });
        cx.run_until_parked();
        debugger.update(cx, |debugger, cx| debugger.stop(cx));
        debugger.read_with(cx, |debugger, _| assert_eq!((debugger.state(), debugger.status()), (State::Idle, Some(("Debugging was stopped.", false)))));
        // The adapter is let go once it has had its moment.
        wait_until(cx, |cx| {
            cx.executor().advance_clock(GOODBYE);
            debugger.read_with(cx, |debugger, _| debugger.session.is_none())
        });

        // A folder is needed.
        let nowhere = cx.new(|_| Project::new());
        let lost = cx.new(|cx| Debugger::new(nowhere, cx));
        lost.update(cx, |lost, cx| {
            lost.start_or_continue(cx);
            assert!(lost.status().is_some_and(|(text, is_error)| is_error && text.starts_with("Open a folder first")));
        });
    }
}
