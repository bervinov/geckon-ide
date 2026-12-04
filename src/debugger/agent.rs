//! What the assistant is told of a debugging session: where the program
//! stands, how it got there, what its variables hold and what it printed,
//! written for a model to read rather than for a panel to show.

use std::fs;
use std::path::Path;

use gpui::{App, Task};

use super::{Debugger, Launch, OutputKind, State};

/// How many calls of the stack the assistant is told of.
const TOLD_FRAMES: usize = 12;
/// How many lines of the source are shown on each side of the stop.
const SOURCE_AROUND: usize = 3;
/// How many lines of what the program printed are handed over at most.
const TOLD_OUTPUT_LINES: usize = 60;

impl Debugger {
    /// Whether the session has come to rest: nothing is being debugged, or
    /// the program stands still and all there is to show of where is in.
    pub fn is_settled(&self) -> bool {
        match self.state {
            State::Idle => true,
            State::Stopped => self.looked_into,
            State::Preparing | State::Starting | State::Running => false,
        }
    }

    /// The ways of debugging the open folder, as the debugger would find
    /// them when started.
    pub fn launches(&self, cx: &App) -> Task<Result<Vec<Launch>, String>> {
        let Some(root) = self.project.read(cx).root().map(Path::to_path_buf) else {
            return Task::ready(Err("No folder is open, so there is no program to debug.".to_string()));
        };
        let find = self.find_launches.clone();
        cx.background_executor().spawn(async move { find(&root) })
    }

    /// A mark in the output, to be given to [`Self::report`] later so that
    /// only what was printed since is told.
    pub fn output_mark(&self) -> usize {
        self.output_total
    }

    /// Whether a line of a file, counted from nought, has a breakpoint.
    pub fn has_breakpoint(&self, path: &Path, line: usize) -> bool {
        self.breakpoints.get(path).is_some_and(|lines| lines.contains(&line))
    }

    /// Where the session stands, for the assistant: how the program came
    /// to rest, or that it has not; where it stands, with the code around;
    /// the calls that led there; the variables; what it printed since
    /// `since`, a mark from [`Self::output_mark`].
    pub fn report(&self, since: usize, cx: &App) -> String {
        let root = self.project.read(cx).root().map(Path::to_path_buf);
        let shown = |path: &Path| -> String {
            let relative = root.as_deref().and_then(|root| path.strip_prefix(root).ok());
            relative.unwrap_or(path).display().to_string()
        };
        let mut report = String::new();
        let said = self.status().map(|(text, _)| text.to_string());
        match self.state {
            State::Idle => report.push_str(&said.unwrap_or_else(|| "Nothing is being debugged.".to_string())),
            State::Preparing | State::Starting => {
                report.push_str("The program is still being built or started. Call debug with action wait to wait for it, or stop to give up.");
            }
            State::Running => {
                report.push_str("The program is running and has not stopped. Call debug with action wait to wait longer, pause to stop it where it is, or stop to end it.");
            }
            State::Stopped => report.push_str(&said.unwrap_or_else(|| "The program is stopped.".to_string())),
        }
        report.push('\n');

        if self.state == State::Stopped {
            let frame = self.frame.and_then(|frame| self.frames.get(frame));
            if let Some(frame) = frame {
                match &frame.path {
                    Some(path) if frame.line > 0 => {
                        report.push_str(&format!("\nIt stands in {} at {}:{}.\n", frame.name, shown(path), frame.line));
                        report.push_str(&source_around(path, frame.line));
                    }
                    _ => report.push_str(&format!("\nIt stands in {}, in code with no source.\n", frame.name)),
                }
            }
            if !self.frames.is_empty() {
                report.push_str("\nCalls, innermost first:\n");
                for (index, frame) in self.frames.iter().enumerate().take(TOLD_FRAMES) {
                    let mark = if Some(index) == self.frame { "> " } else { "  " };
                    let place = match &frame.path {
                        Some(path) => format!("{}:{}", shown(path), frame.line),
                        None => "no source".to_string(),
                    };
                    report.push_str(&format!("{mark}{}  {place}\n", frame.name));
                }
                if self.frames.len() > TOLD_FRAMES {
                    report.push_str(&format!("  ({} more calls)\n", self.frames.len() - TOLD_FRAMES));
                }
            }
            let mut has_parts = false;
            for group in &self.variables {
                let Some(children) = group.children.as_ref().filter(|_| group.open) else {
                    continue;
                };
                report.push_str(&format!("\n{}:\n", group.name));
                if children.is_empty() {
                    report.push_str("  (none)\n");
                }
                for variable in children {
                    let kind = variable.kind.as_deref().map(|kind| format!(": {kind}")).unwrap_or_default();
                    report.push_str(&format!("  {}{kind} = {}\n", variable.name, variable.value));
                    has_parts |= variable.reference > 0;
                }
            }
            if has_parts {
                report.push_str("(To see inside a value, evaluate an expression such as a field, an element or a length.)\n");
            }
        }

        let unplaced: Vec<String> = self.unplaced.iter().map(|(path, line)| format!("{}:{}", shown(path), line + 1)).collect();
        if !unplaced.is_empty() {
            report.push_str(&format!("\nThese breakpoints could not be placed, as there is no code on their line: {}.\n", unplaced.join(", ")));
        }

        let printed = self.printed_since(since);
        if !printed.is_empty() {
            report.push_str("\nWhat the program printed since the last report:\n");
            report.push_str(&printed);
        }
        report
    }

    /// The lines the program printed after the mark `since`: the last of
    /// them, if there are many.
    fn printed_since(&self, since: usize) -> String {
        let new = self.output_total.saturating_sub(since).min(self.output.len());
        let lines: Vec<&str> = self.output[self.output.len() - new..]
            .iter()
            .filter(|line| matches!(line.kind, OutputKind::Program | OutputKind::Error))
            .map(|line| line.text.as_str())
            .collect();
        let mut printed = String::new();
        if lines.len() > TOLD_OUTPUT_LINES {
            printed.push_str(&format!("({} earlier lines left out)\n", lines.len() - TOLD_OUTPUT_LINES));
        }
        for line in lines.iter().skip(lines.len().saturating_sub(TOLD_OUTPUT_LINES)) {
            printed.push_str(line);
            printed.push('\n');
        }
        printed
    }
}

/// The lines of a file around `line`, counted from one, numbered, with the
/// line itself marked. The file as it is on disk: it is what was built.
fn source_around(path: &Path, line: usize) -> String {
    let Ok(text) = fs::read_to_string(path) else {
        return String::new();
    };
    let first = line.saturating_sub(SOURCE_AROUND + 1);
    let mut excerpt = String::new();
    for (index, content) in text.lines().enumerate().skip(first).take(2 * SOURCE_AROUND + 1) {
        let mark = if index + 1 == line { ">" } else { " " };
        excerpt.push_str(&format!("{mark}{:>5}  {content}\n", index + 1));
    }
    excerpt
}
