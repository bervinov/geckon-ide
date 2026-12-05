//! The project's tests, run by the user: the last run in the side bar, how
//! it went and how long it took, then each failure with where it failed and
//! what it said, a click away. When the code does not build, the compiler's
//! errors are listed the same way. The assistant's runs show here too.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui::{
    App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, KeyDownEvent, ScrollStrategy, SharedString, Task,
    UniformListScrollHandle, Window, div, prelude::*, px, uniform_list,
};

use crate::command;
use crate::project::Project;
use crate::test_runs::{self, Failure, Outcome, Runner};
use crate::theme::{Role, rgb};

const BACKGROUND: Role = Role::Panel;
const BORDER: Role = Role::Border;
const TEXT: Role = Role::SoftText;
const BRIGHT: Role = Role::Text;
const DIM: Role = Role::Dim;
const HOVER: Role = Role::Hover;
const SELECTED: Role = Role::Selected;
const ACCENT: Role = Role::Accent;
const FAILED: Role = Role::Error;
const PASSED: Role = Role::Added;

const ROW_HEIGHT: f32 = 22.;
/// A run the user starts is stopped after this long; a build may come first.
const TIMEOUT: Duration = Duration::from_secs(30 * 60);

pub enum TestsEvent {
    /// A failure was chosen: its file, as the runner gave it (relative to
    /// the folder, or whole), and the line, if known.
    Open(PathBuf, Option<usize>),
    /// Escape: back to the file.
    Dismissed,
    /// "Run again": the window saves first, then calls [`TestsPanel::run_again`].
    RunAgain,
}

/// A run that has ended.
#[derive(Clone, Debug)]
pub struct Ran {
    /// What the run came to, or why it has nothing to say: it could not be
    /// started, it ran out of time, it was stopped.
    pub result: Result<Outcome, String>,
    pub took: Duration,
    pub by_assistant: bool,
}

enum State {
    NotRun,
    Running { command: String, started: Instant, by_assistant: bool },
    Ran(Ran),
}

/// A run of the user's going on off the main thread.
struct Running {
    _task: Task<()>,
    /// Set to stop it: the command and all it started are killed.
    stop: Arc<AtomicBool>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// A row of the list.
enum Row {
    /// A failure, or an error of the compiler, by its place in `items`.
    Item(usize),
    /// A line of what an item said.
    Said(usize, SharedString),
    /// A line of output that is not read further.
    Output(SharedString),
}

pub struct TestsPanel {
    project: Entity<Project>,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    state: State,
    running: Option<Running>,
    /// Makes the seconds count while a run goes on.
    _ticking: Option<Task<()>>,
    /// The failures of the last run, or the compiler's errors.
    items: Vec<Failure>,
    /// The items whose message is put away under their name.
    folded: HashSet<usize>,
    rows: Vec<Row>,
    selected: usize,
    /// The last run the user started, to run again: all the tests or one.
    last: Option<(String, Runner)>,
}

impl TestsPanel {
    pub fn new(project: Entity<Project>, cx: &mut Context<Self>) -> Self {
        Self {
            project,
            focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            state: State::NotRun,
            running: None,
            _ticking: None,
            items: Vec::new(),
            folded: HashSet::new(),
            rows: Vec::new(),
            selected: 0,
            last: None,
        }
    }

    pub fn is_running(&self) -> bool {
        matches!(self.state, State::Running { .. })
    }

    /// Runs the folder's tests the project's way. Saving first is for the
    /// window to do. Says why not, if they cannot be run.
    pub fn run(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let (root, runner) = self.root_and_runner(cx)?;
        self.start(test_runs::command(runner, None), runner, root, cx);
        Ok(())
    }

    /// Runs the one test, or the module or class of tests, at a place in
    /// `file`, from the scopes the syntax tree finds there.
    pub fn run_at(&mut self, file: &Path, scopes: &[crate::syntax::Scope], cx: &mut Context<Self>) -> Result<(), String> {
        let (root, runner) = self.root_and_runner(cx)?;
        let picked = test_runs::picked(runner, &root, file, scopes)?;
        self.start(picked.command, runner, root, cx);
        Ok(())
    }

    /// Runs again what the user ran last, or all the tests.
    pub fn run_again(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        match self.last.clone() {
            Some((command, runner)) => {
                let (root, _) = self.root_and_runner(cx)?;
                self.start(command, runner, root, cx);
                Ok(())
            }
            None => self.run(cx),
        }
    }

    fn root_and_runner(&self, cx: &App) -> Result<(PathBuf, Runner), String> {
        let Some(root) = self.project.read(cx).root().map(Path::to_path_buf) else {
            return Err("Open a folder first (Cmd-Shift-O): it is the folder's tests that are run.".to_string());
        };
        let Some(runner) = test_runs::runner(&root) else {
            return Err("geckon does not know how to run this folder's tests: it runs those of Cargo, Go, pytest and npm projects. The terminal (Ctrl-`) runs anything else.".to_string());
        };
        Ok((root, runner))
    }

    fn start(&mut self, command: String, runner: Runner, root: PathBuf, cx: &mut Context<Self>) {
        self.last = Some((command.clone(), runner));
        // A run already going is stopped: the new one is of newer code.
        self.running = None;
        let stop = Arc::new(AtomicBool::new(false));
        let started = Instant::now();
        let task = cx.spawn({
            let (ran, stop) = (command.clone(), stop.clone());
            async move |this, cx| {
                let flag = stop.clone();
                let folder = root.clone();
                let finished = cx.background_spawn(async move { command::run_whole(&ran, &folder, TIMEOUT, &flag) }).await;
                let took = started.elapsed();
                let result = match finished {
                    Ok(_) if stop.load(Ordering::Relaxed) => Err("Stopped.".to_string()),
                    Ok(finished) if finished.timed_out => Err(format!("Stopped: still running after {} minutes.", TIMEOUT.as_secs() / 60)),
                    Ok(finished) => Ok(test_runs::read(runner, &root, &finished.output, finished.exit_code == Some(0))),
                    Err(cause) => Err(format!("The tests could not be started: {cause}.")),
                };
                this.update(cx, |this, cx| {
                    this.running = None;
                    this.show(Ran { result, took, by_assistant: false }, cx);
                    // Tests may write files that are open.
                    this.project.update(cx, |project, cx| project.files_changed(cx));
                })
                .ok();
            }
        });
        self.running = Some(Running { _task: task, stop });
        self.began(command, false, cx);
    }

    /// Stops the user's run, if one is going.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(running) = &self.running {
            running.stop.store(true, Ordering::Relaxed);
            cx.notify();
        }
    }

    /// A run has begun, here or by the assistant: the panel says so and
    /// counts the seconds.
    pub fn began(&mut self, command: String, by_assistant: bool, cx: &mut Context<Self>) {
        // The user's own run is not pushed aside by news of the assistant's.
        if by_assistant && self.running.is_some() {
            return;
        }
        self.state = State::Running { command, started: Instant::now(), by_assistant };
        self._ticking = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let going = this.update(cx, |this, cx| {
                    cx.notify();
                    this.is_running()
                });
                if !going.unwrap_or(false) {
                    break;
                }
            }
        }));
        cx.notify();
    }

    /// A run has ended, here or by the assistant: what it came to is listed.
    pub fn show(&mut self, ran: Ran, cx: &mut Context<Self>) {
        if ran.by_assistant && self.running.is_some() {
            return;
        }
        self.items = match &ran.result {
            Ok(Outcome::Ran { failures, .. }) => failures.clone(),
            Ok(Outcome::Broken { errors, .. }) => errors.clone(),
            _ => Vec::new(),
        };
        self.folded.clear();
        self.state = State::Ran(ran);
        self._ticking = None;
        self.selected = 0;
        self.list(cx);
    }

    /// Lays the rows out afresh.
    fn list(&mut self, cx: &mut Context<Self>) {
        let mut rows = Vec::new();
        for (index, item) in self.items.iter().enumerate() {
            rows.push(Row::Item(index));
            if !self.folded.contains(&index) {
                rows.extend(item.message.lines().map(|line| Row::Said(index, line.to_string().into())));
            }
        }
        if let State::Ran(Ran { result: Ok(outcome), .. }) = &self.state {
            match outcome {
                Outcome::Unread { output, .. } => rows.extend(output.lines().map(|line| Row::Output(line.to_string().into()))),
                // Broken with no errors to list: what the runner said is all there is.
                Outcome::Broken { said, errors } if errors.is_empty() => rows.extend(said.lines().map(|line| Row::Output(line.to_string().into()))),
                _ => {}
            }
        }
        self.selected = self.selected.min(rows.len().saturating_sub(1));
        self.rows = rows;
        cx.notify();
    }

    /// The first line of the panel: what is going on, or how the last run
    /// went and how long it took.
    fn heading(&self) -> String {
        match &self.state {
            State::NotRun => "Not run yet".to_string(),
            State::Running { command, started, by_assistant } => {
                let who = if *by_assistant { "The assistant is running" } else { "Running" };
                format!("{who} {command}  ·  {} s", started.elapsed().as_secs())
            }
            State::Ran(ran) => {
                let said = match &ran.result {
                    Ok(Outcome::Broken { errors, .. }) if !errors.is_empty() => {
                        format!("The code does not build: {} {}", errors.len(), if errors.len() == 1 { "error" } else { "errors" })
                    }
                    Ok(Outcome::Broken { .. }) => "The tests could not be run".to_string(),
                    Ok(outcome) => test_runs::headline(outcome).trim_end_matches('.').to_string(),
                    Err(said) => said.trim_end_matches('.').to_string(),
                };
                let who = if ran.by_assistant { "  ·  run by the assistant" } else { "" };
                format!("{said}  ·  {}{who}", seconds(ran.took))
            }
        }
    }

    /// What is said in place of the list when it has nothing in it.
    fn empty_note(&self, cx: &App) -> Option<String> {
        if !self.rows.is_empty() {
            return None;
        }
        Some(match &self.state {
            State::NotRun => match self.project.read(cx).root().and_then(test_runs::runner) {
                Some(runner) => format!(
                    "Cmd-Shift-T runs {} with everything saved first, and lists what fails here. Cmd-Alt-T runs the test at the cursor.",
                    test_runs::command(runner, None)
                ),
                None => "geckon runs the tests of Cargo, Go, pytest and npm projects. Open one, then Cmd-Shift-T.".to_string(),
            },
            State::Running { .. } => "What fails will be listed here.".to_string(),
            State::Ran(Ran { result: Ok(Outcome::Ran { failures, .. }), .. }) if failures.is_empty() => "Nothing failed.".to_string(),
            State::Ran(_) => "Cmd-Shift-T runs them again.".to_string(),
        })
    }

    /// "Tests", with a sign of how the last run went, for the status bar.
    pub fn label(&self) -> String {
        match &self.state {
            State::NotRun => "Tests".to_string(),
            State::Running { .. } => "Tests …".to_string(),
            State::Ran(Ran { result: Ok(Outcome::Ran { failures, .. }), .. }) if failures.is_empty() => "Tests ✓".to_string(),
            State::Ran(Ran { result: Ok(Outcome::Ran { failures, .. }), .. }) => format!("Tests ✕ {}", failures.len()),
            State::Ran(Ran { result: Ok(Outcome::Unread { succeeded: true, .. }), .. }) => "Tests ✓".to_string(),
            State::Ran(_) => "Tests ✕".to_string(),
        }
    }

    /// What is shown, row by row, for tests to read.
    #[cfg(test)]
    pub fn lines(&self) -> Vec<String> {
        let mut lines = vec![self.heading()];
        lines.extend(self.rows.iter().map(|row| match row {
            Row::Item(index) => {
                let item = &self.items[*index];
                let place = item.place.as_deref().map(|place| format!("  {place}")).unwrap_or_default();
                format!("✕ {}{place}{}", item.name, if self.folded.contains(index) { "  …" } else { "" })
            }
            Row::Said(_, line) => format!("    {line}"),
            Row::Output(line) => line.to_string(),
        }));
        lines
    }

    fn select(&mut self, row: usize, cx: &mut Context<Self>) {
        self.selected = row.min(self.rows.len().saturating_sub(1));
        self.scroll.scroll_to_item(self.selected, ScrollStrategy::Center);
        cx.notify();
    }

    /// Enter or a click: goes to where the failure is, from its name or
    /// from any line of what it said.
    fn take(&mut self, row: usize, cx: &mut Context<Self>) {
        let index = match self.rows.get(row) {
            Some(Row::Item(index) | Row::Said(index, _)) => *index,
            _ => return,
        };
        self.select(row, cx);
        if let Some(place) = &self.items[index].place {
            let (path, line) = test_runs::place_parts(place);
            cx.emit(TestsEvent::Open(PathBuf::from(path), line));
        }
    }

    /// Puts away what the failure at or above `row` said, or brings it out.
    fn set_folded(&mut self, row: usize, folded: bool, cx: &mut Context<Self>) {
        let index = match self.rows.get(row) {
            Some(Row::Item(index) | Row::Said(index, _)) => *index,
            _ => return,
        };
        match folded {
            true => self.folded.insert(index),
            false => self.folded.remove(&index),
        };
        self.list(cx);
        if let Some(at) = self.rows.iter().position(|row| matches!(row, Row::Item(item) if *item == index)) {
            self.select(at, cx);
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if keystroke.modifiers.platform || keystroke.modifiers.control || keystroke.modifiers.alt {
            return;
        }
        match keystroke.key.as_str() {
            "escape" => cx.emit(TestsEvent::Dismissed),
            "down" | "j" => self.select(self.selected + 1, cx),
            "up" | "k" => self.select(self.selected.saturating_sub(1), cx),
            "enter" => self.take(self.selected, cx),
            "left" => self.set_folded(self.selected, true, cx),
            "right" => self.set_folded(self.selected, false, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn render_row(&self, index: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let row = div()
            .id(index)
            .debug_selector(move || format!("test-{index}"))
            .w_full()
            .h(px(ROW_HEIGHT))
            .flex()
            .items_center()
            .gap_2()
            .when(index == self.selected, |row| row.bg(rgb(SELECTED)));
        match &self.rows[index] {
            Row::Item(item) => {
                let item = &self.items[*item];
                let place = item.place.as_deref().map(|place| {
                    let (path, line) = test_runs::place_parts(place);
                    let file = Path::new(path).file_name().map_or(path.to_string(), |name| name.to_string_lossy().into_owned());
                    line.map_or(file.clone(), |line| format!("{file}:{line}"))
                });
                row.px_3()
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(HOVER)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.take(index, cx)))
                    .text_color(rgb(BRIGHT))
                    .child(div().flex_none().w(px(10.)).text_color(rgb(FAILED)).child("✕"))
                    .child(div().flex_1().truncate().child(item.name.clone()))
                    .children(place.map(|place| div().flex_none().text_color(rgb(DIM)).child(place)))
            }
            Row::Said(_, line) => row
                .pl(px(30.))
                .pr_3()
                .cursor_pointer()
                .hover(|style| style.bg(rgb(HOVER)))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.take(index, cx)))
                .text_color(rgb(DIM))
                .child(div().flex_1().truncate().child(line.clone())),
            Row::Output(line) => row.px_3().child(div().flex_1().truncate().child(line.clone())),
        }
    }
}

/// "0.4 s", "12 s", "2 min 5 s".
fn seconds(took: Duration) -> String {
    let whole = took.as_secs();
    match whole {
        0..10 => format!("{:.1} s", took.as_secs_f32()),
        10..60 => format!("{whole} s"),
        _ => format!("{} min {} s", whole / 60, whole % 60),
    }
}

impl EventEmitter<TestsEvent> for TestsPanel {}

impl Focusable for TestsPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for TestsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let color = match &self.state {
            State::Ran(Ran { result: Ok(Outcome::Ran { failures, .. }), .. }) if failures.is_empty() => PASSED,
            State::Ran(Ran { result: Ok(Outcome::Unread { succeeded: true, .. }), .. }) => PASSED,
            State::Ran(_) => FAILED,
            _ => DIM,
        };
        let (button, stopping) = match self.running.is_some() {
            true => ("Stop", true),
            false => (if matches!(self.state, State::NotRun) { "Run" } else { "Run again" }, false),
        };
        div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(BACKGROUND))
            .text_color(rgb(TEXT))
            .text_size(px(12.))
            .child(
                div()
                    .h(px(32.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .child(div().flex_1().truncate().text_color(rgb(color)).child(self.heading()))
                    .child(
                        div()
                            .id("tests-run")
                            .debug_selector(|| "tests-run".to_string())
                            .flex_none()
                            .cursor_pointer()
                            .text_color(rgb(ACCENT))
                            .hover(|style| style.text_color(rgb(BRIGHT)))
                            .child(button)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| match stopping {
                                true => this.stop(cx),
                                false => cx.emit(TestsEvent::RunAgain),
                            })),
                    ),
            )
            .children(self.empty_note(cx).map(|note| div().p_3().text_color(rgb(DIM)).child(note)))
            .child(
                uniform_list(
                    "test-rows",
                    self.rows.len(),
                    cx.processor(|this, range: std::ops::Range<usize>, _, cx| range.map(|index| this.render_row(index, cx)).collect::<Vec<_>>()),
                )
                .track_scroll(self.scroll.clone())
                .flex_1(),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use gpui::TestAppContext;

    use super::*;
    use crate::project::testing::TempProject;

    fn opened_from(panel: &Entity<TestsPanel>, cx: &mut TestAppContext) -> Rc<RefCell<Vec<String>>> {
        let opened = Rc::new(RefCell::new(Vec::new()));
        cx.update(|cx| {
            let opened = opened.clone();
            cx.subscribe(panel, move |_, event, _| {
                if let TestsEvent::Open(path, line) = event {
                    opened.borrow_mut().push(format!("{}:{line:?}", path.display()));
                }
            })
            .detach();
        });
        opened
    }

    #[gpui::test]
    fn what_failed_is_listed_put_away_and_gone_to(cx: &mut TestAppContext) {
        let folder = TempProject::new(&[("Cargo.toml", "[package]\n")]);
        let project = cx.new(|_| Project::new());
        project.update(cx, |project, cx| project.set_root(&folder.root, cx).unwrap());
        let panel = cx.new(|cx| TestsPanel::new(project.clone(), cx));
        let opened = opened_from(&panel, cx);
        let lines = |cx: &mut TestAppContext| panel.read_with(cx, |panel, _| panel.lines());
        assert_eq!(lines(cx), ["Not run yet"]);
        assert!(panel.read_with(cx, |panel, cx| panel.empty_note(cx)).unwrap().contains("cargo test --no-fail-fast"));

        // The assistant's run shows as it goes and when it ends.
        panel.update(cx, |panel, cx| panel.began("cargo test --no-fail-fast".into(), true, cx));
        assert_eq!(lines(cx), ["The assistant is running cargo test --no-fail-fast  ·  0 s"]);
        assert_eq!(panel.read_with(cx, |panel, _| panel.label()), "Tests …");
        let failures = vec![
            Failure { name: "tests::average".into(), place: Some("src/lib.rs:12".into()), message: "assertion failed\n  left: 3".into() },
            Failure { name: "tests::empty".into(), place: None, message: String::new() },
        ];
        let outcome = Outcome::Ran { passed: 3, failures, ignored: 0 };
        panel.update(cx, |panel, cx| panel.show(Ran { result: Ok(outcome), took: Duration::from_millis(1250), by_assistant: true }, cx));
        assert_eq!(
            lines(cx),
            ["2 of 5 tests failed  ·  1.2 s  ·  run by the assistant", "✕ tests::average  src/lib.rs:12", "    assertion failed", "      left: 3", "✕ tests::empty"]
        );
        assert_eq!(panel.read_with(cx, |panel, _| panel.label()), "Tests ✕ 2");

        // A message is put away and brought back; a click on any of its
        // lines goes to the place; a failure with no place goes nowhere.
        panel.update(cx, |panel, cx| {
            panel.set_folded(2, true, cx);
            assert_eq!(panel.lines()[1..], ["✕ tests::average  src/lib.rs:12  …", "✕ tests::empty"]);
            assert_eq!(panel.selected, 0);
            panel.set_folded(0, false, cx);
            panel.take(2, cx);
            panel.take(3, cx);
        });
        assert_eq!(*opened.borrow(), ["src/lib.rs:Some(12)"]);

        // Code that does not build lists the compiler's errors the same way.
        let errors = vec![Failure { name: "error[E0308]: mismatched types".into(), place: Some("src/lib.rs:2:5".into()), message: "2 |     \"x\"".into() }];
        let broken = Outcome::Broken { said: String::new(), errors };
        panel.update(cx, |panel, cx| {
            panel.show(Ran { result: Ok(broken), took: Duration::from_secs(75), by_assistant: false }, cx);
            assert_eq!(panel.lines(), ["The code does not build: 1 error  ·  1 min 15 s", "✕ error[E0308]: mismatched types  src/lib.rs:2:5", "    2 |     \"x\""]);
            panel.take(0, cx);
        });
        assert_eq!(opened.borrow()[1], "src/lib.rs:Some(2)");

        // A run with nothing to read, then one that passed.
        panel.update(cx, |panel, cx| {
            panel.show(Ran { result: Err("Stopped.".into()), took: Duration::from_secs(3), by_assistant: false }, cx);
            assert_eq!(panel.lines(), ["Stopped  ·  3.0 s"]);
            assert_eq!(panel.label(), "Tests ✕");
            let passed = Outcome::Ran { passed: 4, failures: Vec::new(), ignored: 1 };
            panel.show(Ran { result: Ok(passed), took: Duration::from_secs(12), by_assistant: false }, cx);
            assert_eq!(panel.lines(), ["All 4 tests passed (1 ignored)  ·  12 s"]);
            assert_eq!(panel.empty_note(cx).as_deref(), Some("Nothing failed."));
            assert_eq!(panel.label(), "Tests ✓");
        });
    }

    #[gpui::test]
    fn a_run_can_be_stopped_and_is_not_pushed_aside_by_the_assistant(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let folder = TempProject::new(&[("Cargo.toml", "[package]\n")]);
        let project = cx.new(|_| Project::new());
        project.update(cx, |project, cx| project.set_root(&folder.root, cx).unwrap());
        let panel = cx.new(|cx| TestsPanel::new(project.clone(), cx));
        panel.update(cx, |panel, cx| panel.start("sleep 30".into(), Runner::Cargo, folder.root.clone(), cx));
        assert!(panel.read_with(cx, |panel, _| panel.lines()[0].starts_with("Running sleep 30")));

        // News of the assistant's run waits for the user's to end.
        panel.update(cx, |panel, cx| {
            panel.began("cargo test".into(), true, cx);
            panel.show(Ran { result: Err("Stopped.".into()), took: Duration::ZERO, by_assistant: true }, cx);
            assert!(panel.lines()[0].starts_with("Running sleep 30"));
            panel.stop(cx);
        });
        let started = Instant::now();
        while panel.read_with(cx, |panel, _| panel.is_running()) {
            assert!(started.elapsed() < Duration::from_secs(10), "the run was not stopped");
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        let heading = panel.read_with(cx, |panel, _| panel.lines()[0].clone());
        assert!(heading.starts_with("Stopped  ·  "), "{heading}");
    }

    /// The tests are real: a small Cargo project with no dependencies,
    /// built and tested by cargo, which takes about a second.
    #[gpui::test]
    fn the_tests_are_run_and_their_failures_listed(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let library = "pub fn half(value: i32) -> i32 {\n    value / 3\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn half_of_four() {\n        assert_eq!(super::half(4), 2);\n    }\n\n    #[test]\n    fn half_of_nought() {\n        assert_eq!(super::half(0), 0);\n    }\n}\n";
        let folder = TempProject::new(&[
            ("Cargo.toml", "[package]\nname = \"halves\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
            (".gitignore", "target/\n"),
            ("src/lib.rs", library),
        ]);
        let project = cx.new(|_| Project::new());
        project.update(cx, |project, cx| project.set_root(&folder.root, cx).unwrap());
        let panel = cx.new(|cx| TestsPanel::new(project.clone(), cx));
        let opened = opened_from(&panel, cx);
        panel.update(cx, |panel, cx| panel.run(cx)).unwrap();
        let started = Instant::now();
        while panel.read_with(cx, |panel, _| panel.is_running()) {
            assert!(started.elapsed() < Duration::from_secs(120), "the tests never finished");
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(20));
        }
        let lines = panel.read_with(cx, |panel, _| panel.lines());
        assert!(lines[0].starts_with("1 of 2 tests failed  ·  "), "{lines:?}");
        assert_eq!(lines[1], "✕ tests::half_of_four  src/lib.rs:9");
        assert_eq!(lines[2], "    assertion `left == right` failed");
        panel.update(cx, |panel, cx| panel.take(0, cx));
        assert_eq!(*opened.borrow(), ["src/lib.rs:Some(9)"]);
    }
}
