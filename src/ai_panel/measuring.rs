//! What lets the assistant check that a change made something faster or
//! lighter, rather than say that it should have: it runs a command several
//! times, keeps what the runs cost for the rest of the conversation, and
//! is told whether a later measurement differs from it by more than the
//! runs differ among themselves.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use futures::channel::oneshot;
use gpui::{AppContext, Context, Task};
use serde_json::Value;

use super::{AiPanel, COMMAND_TIMEOUT, CancelOnDrop, CommandCard, CommandState, Entry, SHOWN_OUTPUT_LINES, ToolCallCard, last_lines};
use crate::command;
use crate::timing::{self, Against, FEWEST_RUNS, MOST_RUNS, Measurement, USUAL_RUNS};
use crate::tools;

/// How the card of a measurement begins, before its command.
const CARD_BEGINS: &str = "Measure  ›  ";
/// What stands on the card between the command and how often it is run.
const CARD_RUNS: &str = "  ·  ";
/// How the card names the command the measured one is run in turn with.
const CARD_IN_TURN: &str = "in turn with  ›  ";

/// The commands the card of a measurement asks leave to run: the one
/// measured, and the one it is run in turn with, if there is one.
pub(super) fn commands_of(card: &CommandCard) -> Vec<String> {
    let measured = card.command.strip_prefix(CARD_BEGINS).unwrap_or(&card.command);
    let measured = measured.rsplit_once(CARD_RUNS).map_or(measured, |(command, _)| command);
    let other = card.tool.as_ref().and_then(|tool| tool.arguments.strip_prefix(CARD_IN_TURN));
    std::iter::once(measured).chain(other).map(str::to_string).collect()
}

/// How long one measurement may take with all its runs. Fewer runs are
/// made to keep under it.
const MEASURE_BUDGET: Duration = Duration::from_secs(10 * 60);

impl AiPanel {
    /// Carries out a call of `measure`: shows what is to be run and how
    /// often, and once the user allows it, runs it off the main thread.
    pub(super) fn measure(&mut self, input: &Value, cx: &mut Context<Self>) -> Result<Task<Result<String, String>>, String> {
        let text = |field: &str| input[field].as_str().map(str::trim).filter(|text| !text.is_empty()).map(str::to_string);
        let Some(command) = text("command") else {
            return Err("measure needs a string field: command.".to_string());
        };
        let Some(root) = self.project.read(cx).root().map(Path::to_path_buf) else {
            return Err("No folder is open, so there is nowhere to run commands.".to_string());
        };
        let runs = match &input["runs"] {
            Value::Null => USUAL_RUNS,
            runs => match runs.as_u64().map(|runs| runs as usize) {
                Some(runs) if (FEWEST_RUNS..=MOST_RUNS).contains(&runs) => runs,
                _ => return Err(format!("runs has to be a whole number from {FEWEST_RUNS} to {MOST_RUNS}: fewer cannot show a difference.")),
            },
        };
        let (save_as, compare_to, other) = (text("save_as"), text("compare_to"), text("compare_command"));
        if compare_to.is_some() && other.is_some() {
            return Err("Give compare_to or compare_command, not both: a measurement is compared to one thing.".to_string());
        }
        let earlier = match &compare_to {
            Some(name) => match self.measurements.get(name) {
                Some(earlier) => Some((name.clone(), earlier.clone())),
                None => {
                    let mut kept: Vec<String> = self.measurements.keys().map(|name| format!("\"{name}\"")).collect();
                    kept.sort();
                    let kept = match kept.is_empty() {
                        true => "None is kept: they last as long as the conversation and geckon stay open".to_string(),
                        false => format!("Those kept are {}", kept.join(", ")),
                    };
                    return Err(format!("There is no measurement named \"{name}\". {kept}. Measure with save_as first."));
                }
            },
            None => None,
        };
        let (allow, allowed) = oneshot::channel();
        let against = match (&compare_to, &other) {
            (Some(name), _) => format!("against \"{name}\""),
            (_, Some(other)) => format!("{CARD_IN_TURN}{other}"),
            _ => String::new(),
        };
        self.entries.push(Entry::Command(CommandCard {
            command: format!("{CARD_BEGINS}{command}{CARD_RUNS}{runs} runs"),
            tool: Some(ToolCallCard { api_name: tools::MEASURE.to_string(), arguments: against }),
            state: CommandState::Asking(Some(allow)),
        }));
        let card = self.entries.len() - 1;
        self.scroll.scroll_to_bottom();

        Ok(cx.spawn(async move |this, cx| {
            let gone = || "The panel was closed.".to_string();
            if !allowed.await.unwrap_or(false) {
                this.update(cx, |this, cx| this.set_command_state(card, CommandState::Refused, cx)).map_err(|_| gone())?;
                return Err("The user did not allow this measurement. Do not try to get the same thing done another way; say what you wanted to measure and why, and let them decide.".to_string());
            }
            let (saved, saved_note) = this
                .update(cx, |this, cx| {
                    // What is measured is what was just changed.
                    let saved = this.save_before_running(cx);
                    this.set_command_state(card, CommandState::Running, cx);
                    saved
                })
                .map_err(|_| gone())?;
            // Stopping the turn drops this task, and with it the runs.
            let cancelled = Arc::new(AtomicBool::new(false));
            let _guard = CancelOnDrop(cancelled.clone());
            let (first, second, folder) = (command.clone(), other.clone(), root.clone());
            let (taken, at) = cx
                .background_spawn(async move {
                    let commands: Vec<&str> = std::iter::once(first.as_str()).chain(second.as_deref()).collect();
                    let taken = timing::take(&commands, runs, MEASURE_BUDGET, |command| command::run_timed(command, &folder, COMMAND_TIMEOUT, &cancelled));
                    (taken, Instant::now())
                })
                .await;
            let taken = match taken {
                Ok(taken) => taken,
                Err(why) => {
                    // Why, and the end of what the failed run printed.
                    let (reason, printed) = why.split_once('\n').unwrap_or((&why, ""));
                    let output = format!("{reason}\n{}", last_lines(printed, SHOWN_OUTPUT_LINES));
                    this.update(cx, |this, cx| {
                        let state = CommandState::Finished { output: output.trim_end().to_string(), status: "Not measured".to_string() };
                        this.set_command_state(card, state, cx);
                        this.project.update(cx, |project, cx| project.files_changed(cx));
                    })
                    .map_err(|_| gone())?;
                    return Err(why);
                }
            };
            let mut each = taken.runs.into_iter();
            let mut measurement = |command: String| Measurement { command, runs: each.next().unwrap_or_default(), taken: at };
            let measured = measurement(command);
            let in_turn = other.map(&mut measurement);
            let against = match (&earlier, &in_turn) {
                (Some((name, earlier)), _) => Against::Earlier(name, earlier),
                (_, Some(other)) => Against::InTurn(other),
                _ => Against::Nothing,
            };
            let report = timing::report(&measured, taken.shell, taken.asked, against);
            let mut told = report.told;
            if let Some(name) = &save_as {
                told.push_str(&format!("Kept as \"{name}\", to compare a later measurement to with compare_to.\n"));
            }
            told.push_str(&saved_note);
            if !saved.is_empty() {
                // A stale build measures as "no difference", wrongly.
                told.push_str("A program built from them was not built again by this: if that is what was measured, build it and measure again.\n");
            }
            this.update(cx, |this, cx| {
                this.set_command_state(card, CommandState::Finished { output: report.shown, status: report.headline }, cx);
                if let Some(name) = save_as {
                    this.measurements.insert(name, measured);
                }
                // What was measured may have written files the editor has open.
                this.project.update(cx, |project, cx| project.files_changed(cx));
            })
            .map_err(|_| gone())?;
            Ok(told)
        }))
    }
}
