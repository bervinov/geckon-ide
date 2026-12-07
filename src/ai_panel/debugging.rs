//! The debug tool: the assistant runs the project's program under the
//! editor's debugger, the one the user has in the debug panel, and is told
//! where it stops.

use std::path::{Path, PathBuf};
use std::time::Duration;

use futures::StreamExt;
use futures::channel::{mpsc, oneshot};
use futures::future::{self, Either};
use gpui::{Context, Entity, Task};
use serde_json::Value;
#[cfg(test)]
use serde_json::json;

use super::{AiPanel, CommandCard, CommandState, Entry, ToolCallCard};
use crate::debugger::{Debugger, Launch, State};
use crate::editor::Terms;

/// How long one call waits for the program to stop or end before it says
/// that it has not.
const DEBUG_WAIT: Duration = Duration::from_secs(60);

/// A breakpoint the assistant asked for: the file, the line counted from
/// nought, and what must hold there.
type Wanted = (PathBuf, usize, Option<String>);

impl AiPanel {
    /// Gives the assistant the window's debugger.
    pub fn set_debugger(&mut self, debugger: Entity<Debugger>) {
        self.debugger = Some(debugger);
    }

    /// Carries out one call of the debug tool.
    pub(super) fn debug(&mut self, input: &Value, cx: &mut Context<Self>) -> Result<Task<Result<String, String>>, String> {
        let Some(debugger) = self.debugger.clone() else {
            return Err("There is no debugger in this window.".to_string());
        };
        let action = input["action"].as_str().unwrap_or_default();
        let wanted = self.wanted_breakpoints(input, cx)?;
        let state = debugger.read(cx).state();
        let stopped = || match state {
            State::Idle => Err("Nothing is being debugged. Start the program first, with action start.".to_string()),
            State::Stopped => Ok(()),
            _ => Err("The program is not stopped. Call debug with action wait, or pause.".to_string()),
        };
        match action {
            "start" => {
                if state != State::Idle {
                    return Err("A program is already being debugged. Go on with it, or end it with action stop first.".to_string());
                }
                let configuration = input["configuration"].as_str().map(str::trim).filter(|name| !name.is_empty()).map(str::to_string);
                Ok(self.start_debugging(debugger, configuration, wanted, cx))
            }
            "continue" | "step_over" | "step_into" | "step_out" => {
                stopped()?;
                self.place_breakpoints(&debugger, wanted, cx);
                debugger.update(cx, |debugger, cx| match action {
                    "continue" => debugger.start_or_continue(cx),
                    "step_over" => debugger.step_over(cx),
                    "step_into" => debugger.step_into(cx),
                    _ => debugger.step_out(cx),
                });
                Ok(self.debug_step(debugger, &action.replace('_', " "), cx))
            }
            "wait" | "pause" => {
                self.place_breakpoints(&debugger, wanted, cx);
                if action == "pause" {
                    debugger.update(cx, |debugger, cx| debugger.pause(cx));
                }
                Ok(self.debug_step(debugger, action, cx))
            }
            "evaluate" => {
                let expression = input["expression"].as_str().map(str::trim).unwrap_or_default().to_string();
                if expression.is_empty() {
                    return Err("evaluate needs a string field: expression.".to_string());
                }
                stopped()?;
                self.place_breakpoints(&debugger, wanted, cx);
                let worked_out = debugger.update(cx, |debugger, cx| debugger.work_out(&expression, cx));
                let card = self.debug_card(format!("evaluate {expression}"), cx);
                Ok(cx.spawn(async move |this, cx| {
                    // An expression that cannot be worked out is an answer
                    // too, not a broken tool.
                    let said = match worked_out.await {
                        Ok(value) => format!("{expression} = {value}"),
                        Err(reason) => format!("{expression} could not be worked out: {reason}"),
                    };
                    this.update(cx, |this, cx| this.finish_debug_card(card, &said, cx)).ok();
                    Ok(said)
                }))
            }
            "stop" => {
                let mut said = match state {
                    State::Idle => "The program had already ended.".to_string(),
                    _ => "Debugging was stopped.".to_string(),
                };
                debugger.update(cx, |debugger, cx| debugger.stop(cx));
                match self.take_own_breakpoints(&debugger, cx) {
                    0 => {}
                    1 => said.push_str(" The breakpoint you set was taken away."),
                    taken => said.push_str(&format!(" The {taken} breakpoints you set were taken away.")),
                }
                let card = self.debug_card("stop".to_string(), cx);
                self.finish_debug_card(card, &said, cx);
                Ok(Task::ready(Ok(said)))
            }
            "" => Err("debug needs a string field: action.".to_string()),
            other => Err(format!("debug has no action {other}.")),
        }
    }

    /// The breakpoints a call asks for, checked: each in a file of the
    /// project, on a line counted from one.
    fn wanted_breakpoints(&self, input: &Value, cx: &mut Context<Self>) -> Result<Vec<Wanted>, String> {
        let mut wanted = Vec::new();
        for breakpoint in input["breakpoints"].as_array().into_iter().flatten() {
            let path = breakpoint["path"].as_str().unwrap_or_default();
            let path = self.allowed_path(path, cx)?;
            if !path.is_file() {
                return Err(format!("{} is not a file of the project.", self.shown_path(&path, cx)));
            }
            let line = breakpoint["line"].as_u64().filter(|line| *line > 0);
            let line = line.ok_or("Each breakpoint needs a line, counted from one.")? as usize;
            let condition = breakpoint["condition"].as_str().map(str::trim).filter(|condition| !condition.is_empty()).map(str::to_string);
            wanted.push((path, line - 1, condition));
        }
        Ok(wanted)
    }

    /// Sets breakpoints, noting those that are the assistant's own so that
    /// they go when it is done.
    fn place_breakpoints(&mut self, debugger: &Entity<Debugger>, wanted: Vec<Wanted>, cx: &mut Context<Self>) {
        for (path, line, condition) in wanted {
            let own = (path.clone(), line);
            if !debugger.read(cx).has_breakpoint(&path, line) && !self.debug_breakpoints.contains(&own) {
                self.debug_breakpoints.push(own);
            }
            debugger.update(cx, |debugger, cx| debugger.set_terms(&path, line, Terms { condition, hits: None }, cx));
        }
    }

    /// Takes away the breakpoints the assistant set. Says how many.
    fn take_own_breakpoints(&mut self, debugger: &Entity<Debugger>, cx: &mut Context<Self>) -> usize {
        let own = std::mem::take(&mut self.debug_breakpoints);
        let mut taken = 0;
        for (path, line) in own {
            if debugger.read(cx).has_breakpoint(&path, line) {
                debugger.update(cx, |debugger, cx| debugger.remove_breakpoint(&path, line, cx));
                taken += 1;
            }
        }
        taken
    }

    /// Finds what to debug, asks the user whether it may be run, and runs
    /// it until it stops or ends.
    fn start_debugging(&mut self, debugger: Entity<Debugger>, configuration: Option<String>, wanted: Vec<Wanted>, cx: &mut Context<Self>) -> Task<Result<String, String>> {
        let launches = debugger.read(cx).launches(cx);
        let last = debugger.read(cx).launch_name().map(str::to_string);
        let root = self.project.read(cx).root().map(Path::to_path_buf).unwrap_or_default();
        let breakpoints: Vec<String> = wanted
            .iter()
            .map(|(path, line, condition)| {
                let place = format!("{}:{}", self.shown_path(path, cx), line + 1);
                condition.as_ref().map_or(place.clone(), |condition| format!("{place} if {condition}"))
            })
            .collect();
        cx.spawn(async move |this, cx| {
            let gone = || "The panel was closed.".to_string();
            let launches = launches.await?;
            let launch = pick_launch(&launches, configuration.as_deref(), last.as_deref())?;
            let (allow, allowed) = oneshot::channel();
            let card = this
                .update(cx, |this, cx| {
                    let mut arguments = described(&launch, &root);
                    if !breakpoints.is_empty() {
                        arguments.push_str(&format!("\nbreakpoints: {}", breakpoints.join(", ")));
                    }
                    this.entries.push(Entry::Command(CommandCard {
                        command: format!("Debugger  ›  {}", launch.name),
                        tool: Some(ToolCallCard { api_name: String::new(), arguments }),
                        state: CommandState::Asking(Some(allow)),
                    }));
                    this.scroll.scroll_to_bottom();
                    cx.notify();
                    this.entries.len() - 1
                })
                .map_err(|_| gone())?;
            if !allowed.await.unwrap_or(false) {
                this.update(cx, |this, cx| this.set_command_state(card, CommandState::Refused, cx)).map_err(|_| gone())?;
                return Err("The user did not allow the program to be debugged. Do not try to get the same thing done another way; say what you wanted to look at and why, and let them decide.".to_string());
            }
            let (saved, settled) = this
                .update(cx, |this, cx| {
                    // The program is built from the disk before it is run.
                    let (_, saved) = this.save_before_running(cx);
                    this.set_command_state(card, CommandState::Running, cx);
                    this.place_breakpoints(&debugger, wanted, cx);
                    this.debug_mark = debugger.read(cx).output_mark();
                    debugger.update(cx, |debugger, cx| debugger.start(Some(launch.name.clone()), cx));
                    (saved, this.settled(debugger.clone(), cx))
                })
                .map_err(|_| gone())?;
            let report = settled.await;
            this.update(cx, |this, cx| this.finish_debug_card(card, &report, cx)).ok();
            Ok(format!("{saved}{report}"))
        })
    }

    /// Shows a step of the session on a card, and waits for the program
    /// to come to rest.
    fn debug_step(&mut self, debugger: Entity<Debugger>, label: &str, cx: &mut Context<Self>) -> Task<Result<String, String>> {
        let card = self.debug_card(label.to_string(), cx);
        let settled = self.settled(debugger, cx);
        cx.spawn(async move |this, cx| {
            let report = settled.await;
            this.update(cx, |this, cx| this.finish_debug_card(card, &report, cx)).ok();
            Ok(report)
        })
    }

    /// Waits until the program stops or ends, or until it has had long
    /// enough, and says where the session stands then.
    fn settled(&mut self, debugger: Entity<Debugger>, cx: &mut Context<Self>) -> Task<String> {
        let (tell, mut told) = mpsc::unbounded();
        let watching = cx.observe(&debugger, move |_, _, _| {
            tell.unbounded_send(()).ok();
        });
        cx.spawn(async move |this, cx| {
            let _watching = watching;
            let mut patience = Box::pin(cx.background_executor().timer(DEBUG_WAIT));
            loop {
                let settled = debugger.read_with(cx, |debugger, _| debugger.is_settled()).unwrap_or(true);
                if settled {
                    break;
                }
                match future::select(told.next(), patience.as_mut()).await {
                    Either::Left((Some(()), _)) => {}
                    _ => break,
                }
            }
            this.update(cx, |this, cx| {
                let debugger = debugger.read(cx);
                let report = debugger.report(this.debug_mark, cx);
                this.debug_mark = debugger.output_mark();
                report
            })
            .unwrap_or_else(|_| "The panel was closed.".to_string())
        })
    }

    /// A card for a step of a debugging session, which needs no leave.
    fn debug_card(&mut self, label: String, cx: &mut Context<Self>) -> usize {
        self.entries.push(Entry::Command(CommandCard {
            command: format!("Debugger  ›  {label}"),
            tool: Some(ToolCallCard { api_name: String::new(), arguments: String::new() }),
            state: CommandState::Running,
        }));
        self.scroll.scroll_to_bottom();
        cx.notify();
        self.entries.len() - 1
    }

    /// Puts on a card the first line of what the assistant was told.
    fn finish_debug_card(&mut self, card: usize, said: &str, cx: &mut Context<Self>) {
        let status = said.lines().next().unwrap_or_default().to_string();
        self.set_command_state(card, CommandState::Finished { output: String::new(), status }, cx);
    }

    /// A path as the assistant is shown it: from the project's root.
    fn shown_path(&self, path: &Path, cx: &Context<Self>) -> String {
        let root = self.project.read(cx).root();
        root.and_then(|root| path.strip_prefix(root).ok()).unwrap_or(path).display().to_string()
    }
}

/// The way of debugging to use: the one named, or else the only one, or
/// else the one used last.
fn pick_launch(launches: &[Launch], named: Option<&str>, last: Option<&str>) -> Result<Launch, String> {
    let names = || launches.iter().map(|launch| format!("\"{}\"", launch.name)).collect::<Vec<_>>().join(", ");
    if launches.is_empty() {
        return Err("There is nothing to debug in this folder: it is not a Cargo project with a program, and .geckon/debug.json does not say what to run. Ask the user to set it up.".to_string());
    }
    if let Some(named) = named {
        return launches.iter().find(|launch| launch.name == named).cloned().ok_or_else(|| format!("There is no configuration named \"{named}\". There are: {}.", names()));
    }
    if launches.len() == 1 {
        return Ok(launches[0].clone());
    }
    match last.and_then(|last| launches.iter().find(|launch| launch.name == last)) {
        Some(launch) => Ok(launch.clone()),
        None => Err(format!("There are several things to debug here; name one in configuration: {}.", names())),
    }
}

/// What the user is shown of a way of debugging before allowing it: what
/// is built, and what is run.
fn described(launch: &Launch, root: &Path) -> String {
    let mut described = String::new();
    if let Some(build) = &launch.build {
        described.push_str(&format!("build: {build}\n"));
    }
    let program = launch.arguments["program"].as_str().map(|program| {
        let program = Path::new(program);
        program.strip_prefix(root).unwrap_or(program).display().to_string()
    });
    match program {
        Some(program) => described.push_str(&format!("run: {program}")),
        None => described.push_str(&format!("{} with {}", launch.request, launch.adapter.name)),
    }
    let args: Vec<&str> = launch.arguments["args"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    if !args.is_empty() {
        described.push(' ');
        described.push_str(&args.join(" "));
    }
    described
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::debugger::testing::launch;

    #[test]
    fn the_way_of_debugging_is_named_or_found() {
        let root = Path::new("/work");
        let one = launch("app", root);
        let mut tool = launch("tool", root);
        tool.build = Some("cargo build --bin tool".to_string());
        tool.arguments["program"] = json!("/work/target/debug/tool");
        tool.arguments["args"] = json!(["--fast", "in.txt"]);
        let both = [one.clone(), tool.clone()];

        assert_eq!(pick_launch(std::slice::from_ref(&one), None, None), Ok(one.clone()));
        assert_eq!(pick_launch(&both, Some("tool"), Some("app")), Ok(tool.clone()));
        assert_eq!(pick_launch(&both, None, Some("tool")), Ok(tool.clone()));
        assert_eq!(pick_launch(&both, None, None), Err("There are several things to debug here; name one in configuration: \"app\", \"tool\".".to_string()));
        assert_eq!(pick_launch(&both, Some("web"), None), Err("There is no configuration named \"web\". There are: \"app\", \"tool\".".to_string()));
        assert!(pick_launch(&[], None, None).unwrap_err().starts_with("There is nothing to debug in this folder"));

        assert_eq!(described(&one, root), "run: app");
        assert_eq!(described(&tool, root), "build: cargo build --bin tool\nrun: target/debug/tool --fast in.txt");
    }
}
