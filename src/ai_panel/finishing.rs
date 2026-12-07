//! What lets the assistant finish a job rather than hand it over half
//! done: it saves its own edits, so that what runs from the disk sees them,
//! and runs the project's tests, getting back what failed, as often as a
//! turn allows.

use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use futures::channel::oneshot;
use gpui::{App, AppContext, Context, Entity, Task, WeakEntity};
use serde_json::Value;

use super::{AiPanel, AiPanelEvent, CancelOnDrop, CommandCard, CommandState, Entry, ToolCallCard, file_name};
use crate::command;
use crate::editor::Editor;
use crate::test_runs;
use crate::tools;

/// How often the tests may be run in one turn. Past this the model is
/// told to stop and say where things stand, rather than go round and round.
pub const MAX_TEST_RUNS_PER_TURN: usize = 10;
/// A run of the tests is stopped after this long. It may have to build
/// the project first.
const TEST_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// How many lines of what the tests came to a card shows.
const SHOWN_TEST_LINES: usize = 12;

/// Writes tabs to their files the way the window does, so that the record
/// of unsaved text, the file list and the rest follow. Says what went wrong
/// with any.
pub type Saver = Rc<dyn Fn(&[Entity<Editor>], &mut App) -> Result<(), String>>;

impl AiPanel {
    /// Has the assistant's saves go through the window.
    pub fn set_saver(&mut self, saver: Saver) {
        self.saver = Some(saver);
    }

    /// Carries out a call of `save_files`.
    pub(super) fn save_files(&mut self, input: &Value, cx: &mut Context<Self>) -> Result<String, String> {
        let mut notes = Vec::new();
        let mut tabs: Vec<Entity<Editor>> = Vec::new();
        match input["paths"].as_array() {
            Some(paths) if !paths.is_empty() => {
                for path in paths {
                    let path = path.as_str().unwrap_or_default();
                    let absolute = self.allowed_path(path, cx)?;
                    let project = self.project.read(cx);
                    match project.tab_for_path(&absolute, cx) {
                        Some(tab) => tabs.push(project.tabs()[tab].clone()),
                        None => notes.push(format!("{path} is not open in the editor, so it has nothing unsaved.")),
                    }
                }
            }
            _ => {
                let edited = self.pending.as_ref().map(|pending| pending.edited_tabs.clone()).unwrap_or_default();
                tabs.extend(edited.iter().filter_map(WeakEntity::upgrade));
            }
        }
        let (names, mut unsaved, failure) = self.save_tabs(tabs, cx);
        notes.append(&mut unsaved);
        let mut said = match names.len() {
            0 => "Nothing needed saving.".to_string(),
            _ => format!("Saved {}.", names.join(", ")),
        };
        if let Some(failure) = failure {
            said = format!("{said} But: {failure}");
        }
        for note in &notes {
            said.push(' ');
            said.push_str(note);
        }
        Ok(said)
    }

    /// Saves what the assistant changed in this turn and has not saved, so
    /// that what is about to be run from the disk sees it: nobody runs the
    /// tests to try the code as it was before their change. Gives the files
    /// saved, and a note for the model that names them and any that could
    /// not be saved; the note is empty when nothing was unsaved.
    pub(super) fn save_before_running(&mut self, cx: &mut Context<Self>) -> (Vec<String>, String) {
        let edited = self.pending.as_ref().map(|pending| pending.edited_tabs.clone()).unwrap_or_default();
        let tabs = edited.iter().filter_map(WeakEntity::upgrade).collect();
        let (names, unsaved, failure) = self.save_tabs(tabs, cx);
        let mut note = String::new();
        if !names.is_empty() {
            note.push_str(&format!("Saved before this ran, so that it saw your edits: {}.\n", names.join(", ")));
        }
        if let Some(failure) = failure {
            note.push_str(&format!("But the saving went wrong: {failure}\n"));
        }
        if !unsaved.is_empty() {
            note.push_str(&format!("This ran without some of your edits. {}\n", unsaved.join(" ")));
        }
        (names, note)
    }

    /// Writes those of `tabs` that have unsaved text, the way the window
    /// does. Gives the names of the files written, a sentence for each that
    /// was left alone and why, and what went wrong with the writing if
    /// something did; and shows a card when anything was written.
    fn save_tabs(&mut self, mut tabs: Vec<Entity<Editor>>, cx: &mut Context<Self>) -> (Vec<String>, Vec<String>, Option<String>) {
        let mut notes = Vec::new();
        let mut seen = std::collections::HashSet::new();
        tabs.retain(|tab| seen.insert(tab.entity_id()));

        let mut saving = Vec::new();
        let mut names = Vec::new();
        for tab in tabs {
            let buffer = tab.read(cx).buffer();
            let name = file_name(self.project.read(cx), buffer);
            if !buffer.is_dirty() {
                continue;
            }
            if buffer.path().is_none() {
                notes.push(format!("{name} has no file yet; the user has to give it a name."));
            } else if buffer.changed_on_disk() {
                notes.push(format!("{name} was not saved: something else has changed it on disk since it was opened. Ask the user which version to keep."));
            } else {
                names.push(name);
                saving.push(tab);
            }
        }
        let outcome = match &self.saver {
            Some(saver) => saver.clone()(&saving, cx),
            None => save_plainly(&saving, cx),
        };
        if !names.is_empty() {
            self.entries.push(Entry::Command(CommandCard {
                command: format!("Saved  ›  {}", names.join(", ")),
                tool: Some(ToolCallCard { api_name: String::new(), arguments: String::new() }),
                state: CommandState::Finished { output: String::new(), status: "Written to disk".to_string() },
            }));
            self.scroll.scroll_to_bottom();
        }
        cx.notify();
        (names, notes, outcome.err())
    }

    /// Carries out a call of `run_tests`: asks, unless the user has said
    /// the tests may always be run, then runs them off the main thread.
    pub(super) fn run_tests(&mut self, input: &Value, cx: &mut Context<Self>) -> Result<Task<Result<String, String>>, String> {
        let Some(root) = self.project.read(cx).root().map(Path::to_path_buf) else {
            return Err("No folder is open, so there are no tests to run.".to_string());
        };
        let Some(runner) = test_runs::runner(&root) else {
            return Err("geckon does not know how to run this project's tests: it is not a Cargo, Go, pytest or npm project. Use run_command with the project's own test command.".to_string());
        };
        let runs = match self.pending.as_mut() {
            Some(pending) => {
                pending.test_runs += 1;
                pending.test_runs
            }
            None => 1,
        };
        if runs > MAX_TEST_RUNS_PER_TURN {
            return Err(format!(
                "The tests have been run {MAX_TEST_RUNS_PER_TURN} times in this turn, which is as often as one turn may. Stop here and tell the user what still fails, what you found and what you tried."
            ));
        }
        let command = test_runs::command(runner, input["filter"].as_str());

        let (allow, allowed) = oneshot::channel();
        let state = if self.mcp_allowed.contains(tools::RUN_TESTS) {
            allow.send(true).ok();
            CommandState::Running
        } else {
            CommandState::Asking(Some(allow))
        };
        let round = if runs > 1 { format!("  ·  run {runs}") } else { String::new() };
        self.entries.push(Entry::Command(CommandCard {
            command: format!("Tests  ›  {command}{round}"),
            tool: Some(ToolCallCard { api_name: tools::RUN_TESTS.to_string(), arguments: String::new() }),
            state,
        }));
        let card = self.entries.len() - 1;
        self.scroll.scroll_to_bottom();

        Ok(cx.spawn(async move |this, cx| {
            let gone = || "The panel was closed.".to_string();
            if !allowed.await.unwrap_or(false) {
                this.update(cx, |this, cx| this.set_command_state(card, CommandState::Refused, cx)).map_err(|_| gone())?;
                return Err("The user did not allow the tests to be run. Do not try to run them another way; say what you wanted to check, and let them decide.".to_string());
            }
            let (_, saved) = this
                .update(cx, |this, cx| {
                    // The tests are there to try what was just changed.
                    let saved = this.save_before_running(cx);
                    this.set_command_state(card, CommandState::Running, cx);
                    cx.emit(AiPanelEvent::TestsBegan(command.clone()));
                    saved
                })
                .map_err(|_| gone())?;
            let started = std::time::Instant::now();
            // Stopping the turn drops this task, and with it the run.
            let cancelled = Arc::new(AtomicBool::new(false));
            let _guard = CancelOnDrop(cancelled.clone());
            let (line, folder) = (command.clone(), root.clone());
            let finished = cx.background_spawn(async move { command::run_whole(&line, &folder, TEST_TIMEOUT, &cancelled) }).await;
            let result = match finished {
                Ok(finished) if finished.timed_out => Err(format!("The tests were stopped: they were still running after {} minutes.", TEST_TIMEOUT.as_secs() / 60)),
                Ok(finished) => Ok(test_runs::read(runner, &root, &finished.output, finished.exit_code == Some(0))),
                Err(cause) => Err(format!("The tests could not be started: {cause}.")),
            };
            let (headline, told) = match &result {
                Ok(outcome) => (test_runs::headline(outcome), test_runs::told(outcome)),
                Err(said) => (said.clone(), said.clone()),
            };
            let ran = crate::tests_panel::Ran { result, took: started.elapsed(), by_assistant: true };
            let mut told = told;
            if !saved.is_empty() {
                told.push_str(&format!("\n{saved}"));
            }
            this.update(cx, |this, cx| {
                let shown: Vec<&str> = told.lines().skip(1).filter(|line| !line.is_empty()).take(SHOWN_TEST_LINES).collect();
                this.set_command_state(card, CommandState::Finished { output: shown.join("\n"), status: headline }, cx);
                cx.emit(AiPanelEvent::TestsRan(ran));
                // Tests may write files the editor has open.
                this.project.update(cx, |project, cx| project.files_changed(cx));
            })
            .map_err(|_| gone())?;
            Ok(told)
        }))
    }
}

/// Writes tabs to their files, with nothing else done: for a panel that
/// is not in a window.
fn save_plainly(tabs: &[Entity<Editor>], cx: &mut App) -> Result<(), String> {
    let mut failures = Vec::new();
    for tab in tabs {
        if let Err(cause) = tab.update(cx, |tab, cx| tab.save(cx)) {
            failures.push(cause.to_string());
        }
    }
    match failures.is_empty() {
        true => Ok(()),
        false => Err(format!("Could not save: {}.", failures.join("; "))),
    }
}
