//! Debugging in the side bar: the controls of the session, the calls that
//! led to where the program stands, its variables, the breakpoints, and
//! what the program printed, with a line to work expressions out on.

use std::path::{Path, PathBuf};

use gpui::{
    App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, ScrollHandle, SharedString, Window, div,
    prelude::*, px,
};

use crate::debugger::{Debugger, DebuggerEvent, OutputKind, State};
use crate::editor::{Editor, EditorEvent, Terms};
use crate::project::Project;
use crate::theme::{Role, rgb};

const BACKGROUND: Role = Role::Panel;
const BORDER: Role = Role::Border;
const INPUT: Role = Role::Input;
const TEXT: Role = Role::SoftText;
const BRIGHT: Role = Role::Text;
const DIM: Role = Role::Dim;
const HOVER: Role = Role::Hover;
const SELECTED: Role = Role::Selected;
const ACCENT: Role = Role::Accent;
const ERROR: Role = Role::Error;
const VALUE: Role = Role::TokenString;
const BREAKPOINT: Role = Role::Breakpoint;
const CONDITIONAL_BREAKPOINT: Role = Role::ConditionalBreakpoint;

/// What the line at the foot says is to be typed into it.
const ASK: &str = "Work out an expression where the program stands";
const TYPE: &str = "Type a line for the program to read";

const ROW_HEIGHT: f32 = 20.;
/// How far a variable is set in from what it is part of.
const INDENT: f32 = 12.;
/// The height of the part with what the program printed.
const OUTPUT_HEIGHT: f32 = 220.;
/// No more lines of output than this are drawn: the last.
const SHOWN_OUTPUT_LINES: usize = 300;

pub enum DebugPanelEvent {
    /// A place in the code was clicked: a file and a line, counted from one.
    Open(PathBuf, usize),
    /// The file that says what to debug is wanted.
    Configure,
    /// The terms of the breakpoint on a line of a file, counted from
    /// nought, are to be changed.
    EditCondition(PathBuf, usize),
    /// Escape: back to the file.
    Dismissed,
}

pub struct DebugPanel {
    project: Entity<Project>,
    debugger: Entity<Debugger>,
    /// Where an expression is typed to be worked out.
    input: Entity<Editor>,
    output_scroll: ScrollHandle,
    /// How many lines of output there were when last looked, to follow
    /// the output as it grows.
    seen_output: usize,
}

impl DebugPanel {
    pub fn new(project: Entity<Project>, debugger: Entity<Debugger>, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| Editor::line(ASK, cx));
        cx.subscribe(&input, |this, input, event, cx| match event {
            // A running program reads what is typed; of a stopped one,
            // things are asked.
            EditorEvent::Submitted => {
                let typed = input.read(cx).text();
                input.update(cx, |input, cx| input.set_text("", cx));
                this.debugger.update(cx, |debugger, cx| match debugger.takes_input() {
                    true => debugger.send_input(&typed, cx),
                    false => debugger.evaluate(&typed, cx),
                });
            }
            EditorEvent::Escaped => cx.emit(DebugPanelEvent::Dismissed),
            _ => {}
        })
        .detach();
        cx.observe(&debugger, |this, debugger, cx| {
            let lines = debugger.read(cx).output().len();
            if lines != this.seen_output {
                this.seen_output = lines;
                this.output_scroll.scroll_to_bottom();
            }
            let wanted = if debugger.read(cx).takes_input() { TYPE } else { ASK };
            this.input.update(cx, |input, cx| input.set_placeholder(wanted, cx));
            cx.notify();
        })
        .detach();
        cx.subscribe(&debugger, |_, _, event, cx| {
            if matches!(event, DebuggerEvent::Stopped) {
                cx.notify();
            }
        })
        .detach();
        Self { project, debugger, input, output_scroll: ScrollHandle::new(), seen_output: 0 }
    }

    /// What the panel says, line by line, for tests to read.
    #[cfg(test)]
    pub fn lines(&self, cx: &App) -> Vec<String> {
        let debugger = self.debugger.read(cx);
        let mut lines = vec![self.heading(cx).to_string(), self.controls(cx).iter().map(|(_, label, _)| *label).collect::<Vec<_>>().join(" | ")];
        lines.extend(debugger.status().map(|(text, _)| text.to_string()));
        if debugger.threads().len() > 1 {
            lines.extend(debugger.threads().iter().map(|thread| format!("thread {}", thread.name)));
        }
        lines.extend(debugger.frames().iter().map(|frame| format!("frame {}  {}", frame.name, self.place(frame.path.as_deref(), frame.line, cx))));
        for row in debugger.variable_rows() {
            let mark = match (row.has_parts, row.open) {
                (false, _) => " ",
                (true, false) => "▸",
                (true, true) => "▾",
            };
            lines.push(format!("{}{mark} {}{}", "  ".repeat(row.path.len() - 1), row.name, if row.value.is_empty() { String::new() } else { format!(" = {}", row.value) }));
        }
        lines.push(format!("[{}] Stop on panics and errors", if debugger.stops_on_errors() { "x" } else { " " }));
        for (path, line, placed) in debugger.breakpoints() {
            let terms = debugger.terms_of(&path, line);
            let terms = if terms.is_empty() { String::new() } else { format!(" {}", terms.describe()) };
            lines.push(format!("breakpoint {}{terms}{}", self.place(Some(&path), line + 1, cx), if placed { "" } else { " (not placed)" }));
        }
        lines.extend(debugger.output().iter().map(|line| format!("out {}", line.text)));
        lines
    }

    fn heading(&self, cx: &App) -> SharedString {
        let debugger = self.debugger.read(cx);
        let state = match debugger.state() {
            State::Idle => "not running",
            State::Preparing => "getting ready",
            State::Starting => "starting",
            State::Running => "running",
            State::Stopped => "stopped",
        };
        match debugger.launch_name() {
            Some(name) => format!("{name}  ·  {state}").into(),
            None => format!("Debug  ·  {state}").into(),
        }
    }

    /// What can be done now: for each, what it is called in tests, what it
    /// says, and what it does.
    fn controls(&self, cx: &App) -> Vec<(&'static str, &'static str, fn(&mut Self, &mut Context<Self>))> {
        let start: fn(&mut Self, &mut Context<Self>) = |this, cx| this.debugger.update(cx, |debugger, cx| debugger.start_or_continue(cx));
        let pause: fn(&mut Self, &mut Context<Self>) = |this, cx| this.debugger.update(cx, |debugger, cx| debugger.pause(cx));
        let over: fn(&mut Self, &mut Context<Self>) = |this, cx| this.debugger.update(cx, |debugger, cx| debugger.step_over(cx));
        let into: fn(&mut Self, &mut Context<Self>) = |this, cx| this.debugger.update(cx, |debugger, cx| debugger.step_into(cx));
        let out: fn(&mut Self, &mut Context<Self>) = |this, cx| this.debugger.update(cx, |debugger, cx| debugger.step_out(cx));
        let restart: fn(&mut Self, &mut Context<Self>) = |this, cx| this.debugger.update(cx, |debugger, cx| debugger.restart(cx));
        let stop: fn(&mut Self, &mut Context<Self>) = |this, cx| this.debugger.update(cx, |debugger, cx| debugger.stop(cx));
        let configure: fn(&mut Self, &mut Context<Self>) = |_, cx| cx.emit(DebugPanelEvent::Configure);
        let end_input: fn(&mut Self, &mut Context<Self>) = |this, cx| this.debugger.update(cx, |debugger, cx| debugger.end_input(cx));
        let takes_input = self.debugger.read(cx).takes_input();
        match self.debugger.read(cx).state() {
            State::Idle => vec![("debug-start", "Start", start), ("debug-configure", "Configure…", configure)],
            State::Preparing | State::Starting => vec![("debug-stop", "Stop", stop)],
            State::Running => {
                let mut controls = vec![("debug-pause", "Pause", pause), ("debug-restart", "Restart", restart), ("debug-stop", "Stop", stop)];
                // For a program that reads until there is no more.
                if takes_input {
                    controls.push(("debug-end-input", "End input", end_input));
                }
                controls
            }
            State::Stopped => vec![
                ("debug-continue", "Continue", start),
                ("debug-step-over", "Step over", over),
                ("debug-step-into", "Step in", into),
                ("debug-step-out", "Step out", out),
                ("debug-restart", "Restart", restart),
                ("debug-stop", "Stop", stop),
            ],
        }
    }

    /// A place in the code as it is shown: the file by its name, and the line.
    fn place(&self, path: Option<&Path>, line: usize, cx: &App) -> String {
        match path {
            Some(path) if path.is_file() => {
                let shown = self.project.read(cx).display_path(path);
                let name = shown.rsplit('/').next().unwrap_or(&shown);
                format!("{name}:{line}")
            }
            // Code that is not here to read: a library's, or the system's.
            Some(path) => path.file_name().map_or_else(String::new, |name| format!("{}:{line}", name.to_string_lossy())),
            None => String::new(),
        }
    }

    fn section(title: &'static str) -> gpui::Div {
        div()
            .flex_none()
            .h(px(ROW_HEIGHT + 4.))
            .flex()
            .items_center()
            .px_3()
            .mt_1()
            .text_size(px(11.))
            .text_color(rgb(DIM))
            .child(title.to_uppercase())
    }
}

impl EventEmitter<DebugPanelEvent> for DebugPanel {}

impl Focusable for DebugPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.focus_handle(cx)
    }
}

impl Render for DebugPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let heading = self.heading(cx);
        let controls = self.controls(cx);
        let debugger = self.debugger.read(cx);
        let status = debugger.status().map(|(text, is_error)| (SharedString::from(text.to_string()), is_error));
        let stopped = debugger.state() == State::Stopped;
        let threads = if debugger.threads().len() > 1 { debugger.threads().to_vec() } else { Vec::new() };
        let thread = debugger.thread();
        let frames: Vec<(String, String, bool)> = debugger
            .frames()
            .iter()
            .enumerate()
            .map(|(index, frame)| (frame.name.clone(), self.place(frame.path.as_deref(), frame.line, cx), debugger.frame() == Some(index)))
            .collect();
        let variables = debugger.variable_rows();
        let breakpoints: Vec<(PathBuf, usize, bool, String, Terms)> = debugger
            .breakpoints()
            .into_iter()
            .map(|(path, line, placed)| {
                let shown = self.place(Some(&path), line + 1, cx);
                let terms = debugger.terms_of(&path, line);
                (path, line, placed, shown, terms)
            })
            .collect();
        let stops_on_errors = debugger.stops_on_errors();
        let output = debugger.output();
        let output: Vec<(OutputKind, SharedString)> = output[output.len().saturating_sub(SHOWN_OUTPUT_LINES)..]
            .iter()
            .map(|line| (line.kind, SharedString::from(line.text.clone())))
            .collect();

        let row = |id: (&'static str, usize)| {
            div()
                .id(id)
                .flex_none()
                .w_full()
                .h(px(ROW_HEIGHT))
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .hover(|style| style.bg(rgb(HOVER)))
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .border_r_1()
            .border_color(rgb(BORDER))
            .bg(rgb(BACKGROUND))
            .text_size(px(12.))
            .text_color(rgb(TEXT))
            .child(
                div()
                    .h(px(32.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .px_3()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .text_color(rgb(DIM))
                    .child(div().truncate().child(heading)),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_2()
                    .px_3()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .child(div().flex().flex_wrap().gap_x_4().gap_y_1().children(controls.into_iter().map(|(id, label, act)| {
                        div()
                            .id(id)
                            .debug_selector(move || id.to_string())
                            .flex_none()
                            .cursor_pointer()
                            .text_color(rgb(ACCENT))
                            .hover(|style| style.text_color(rgb(BRIGHT)))
                            .child(label)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| act(this, cx)))
                    })))
                    .children(status.map(|(text, is_error)| div().text_color(rgb(if is_error { ERROR } else { DIM })).child(text))),
            )
            .child(
                div()
                    .id("debug-state")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .pb_2()
                    .when(stopped && !threads.is_empty(), |this| {
                        this.child(Self::section("Threads")).children(threads.into_iter().enumerate().map(|(index, known)| {
                            let id = known.id;
                            row(("debug-thread", index))
                                .cursor_pointer()
                                .when(thread == Some(id), |this| this.bg(rgb(SELECTED)).text_color(rgb(BRIGHT)))
                                .child(div().truncate().child(known.name))
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.debugger.update(cx, |debugger, cx| debugger.select_thread(id, cx))
                                }))
                        }))
                    })
                    .when(stopped, |this| {
                        this.child(Self::section("Call stack")).children(frames.into_iter().enumerate().map(|(index, (name, place, shown))| {
                            row(("debug-frame", index))
                                .cursor_pointer()
                                .when(shown, |this| this.bg(rgb(SELECTED)).text_color(rgb(BRIGHT)))
                                .child(div().flex_1().truncate().child(name))
                                .child(div().flex_none().text_color(rgb(DIM)).child(place))
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.debugger.update(cx, |debugger, cx| debugger.select_frame(index, cx))
                                }))
                        }))
                    })
                    .when(stopped, |this| {
                        this.child(Self::section("Variables")).children(variables.into_iter().enumerate().map(|(index, variable)| {
                            let mark = match (variable.has_parts, variable.open) {
                                (false, _) => "",
                                (true, false) => "▸",
                                (true, true) => "▾",
                            };
                            let path = variable.path.clone();
                            let kind = variable.kind.filter(|_| variable.value.is_empty() || variable.has_parts);
                            row(("debug-variable", index))
                                .pl(px(12. + INDENT * (variable.path.len() - 1) as f32))
                                .gap_1()
                                .when(variable.has_parts, |this| this.cursor_pointer())
                                .child(div().flex_none().w(px(10.)).text_color(rgb(DIM)).child(mark))
                                .child(div().flex_none().text_color(rgb(BRIGHT)).child(variable.name))
                                .when(!variable.value.is_empty(), |this| {
                                    this.child(div().flex_1().truncate().text_color(rgb(VALUE)).child(variable.value))
                                })
                                .children(kind.map(|kind| div().flex_none().max_w(px(120.)).truncate().text_color(rgb(DIM)).child(kind)))
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.debugger.update(cx, |debugger, cx| debugger.toggle_variable(&path, cx))
                                }))
                        }))
                    })
                    .child(Self::section("Breakpoints").justify_between().when(!breakpoints.is_empty(), |this| {
                        this.child(
                            div()
                                .id("debug-remove-breakpoints")
                                .cursor_pointer()
                                .hover(|style| style.text_color(rgb(BRIGHT)))
                                .child("Remove all")
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.debugger.update(cx, |debugger, cx| debugger.clear_breakpoints(cx))
                                })),
                        )
                    }))
                    .child(
                        // Not a breakpoint on a line, but one all the same:
                        // where the program goes wrong.
                        row(("debug-stop-on-errors", 0))
                            .debug_selector(|| "debug-stop-on-errors".to_string())
                            .cursor_pointer()
                            .child(
                                div()
                                    .flex_none()
                                    .size(px(8.))
                                    .rounded_full()
                                    .border_1()
                                    .border_color(rgb(if stops_on_errors { BREAKPOINT } else { DIM }))
                                    .when(stops_on_errors, |this| this.bg(rgb(BREAKPOINT))),
                            )
                            .child(div().flex_1().truncate().when(!stops_on_errors, |this| this.text_color(rgb(DIM))).child("Panics and uncaught errors"))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.debugger.update(cx, |debugger, cx| debugger.set_stop_on_errors(!stops_on_errors, cx))
                            })),
                    )
                    .when(breakpoints.is_empty(), |this| {
                        this.child(div().px_3().text_color(rgb(DIM)).child("No lines yet. Click the number of a line, or press F9, to set one."))
                    })
                    .children(breakpoints.into_iter().enumerate().map(|(index, (path, line, placed, shown, terms))| {
                        let (opened, removed, edited) = (path.clone(), path.clone(), path);
                        let color = match (placed, terms.is_empty()) {
                            (false, _) => DIM,
                            (true, true) => BREAKPOINT,
                            (true, false) => CONDITIONAL_BREAKPOINT,
                        };
                        // The terms can be clicked to change them; a
                        // breakpoint without any offers to be given some.
                        let said = if terms.is_empty() { "if…".to_string() } else { terms.describe() };
                        row(("debug-breakpoint", index))
                            .cursor_pointer()
                            .child(div().flex_none().size(px(8.)).rounded_full().bg(rgb(color)))
                            .child(div().flex_none().child(shown))
                            .child(
                                div()
                                    .id(("debug-breakpoint-terms", index))
                                    .debug_selector(move || format!("debug-breakpoint-terms-{index}"))
                                    .flex_1()
                                    .truncate()
                                    .text_color(rgb(DIM))
                                    .hover(|style| style.text_color(rgb(BRIGHT)))
                                    .child(said)
                                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                        cx.stop_propagation();
                                        cx.emit(DebugPanelEvent::EditCondition(edited.clone(), line));
                                    })),
                            )
                            .children((!placed).then(|| div().flex_none().text_color(rgb(DIM)).child("not placed")))
                            .child(
                                div()
                                    .id(("debug-remove-breakpoint", index))
                                    .flex_none()
                                    .px_1()
                                    .text_color(rgb(DIM))
                                    .hover(|style| style.text_color(rgb(BRIGHT)))
                                    .child("×")
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        cx.stop_propagation();
                                        this.debugger.update(cx, |debugger, cx| debugger.remove_breakpoint(&removed, line, cx));
                                    })),
                            )
                            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| cx.emit(DebugPanelEvent::Open(opened.clone(), line + 1))))
                    })),
            )
            .child(
                div()
                    .flex_none()
                    .h(px(OUTPUT_HEIGHT))
                    .flex()
                    .flex_col()
                    .border_t_1()
                    .border_color(rgb(BORDER))
                    .child(
                        div()
                            .id("debug-output")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(&self.output_scroll)
                            .px_3()
                            .py_1()
                            .font_family("Menlo")
                            .text_size(px(11.))
                            .when(output.is_empty(), |this| this.child(div().text_color(rgb(DIM)).child("What the program prints is shown here.")))
                            .children(output.into_iter().map(|(kind, text)| {
                                let color = match kind {
                                    OutputKind::Program => TEXT,
                                    OutputKind::Error => ERROR,
                                    OutputKind::Note => DIM,
                                    OutputKind::Asked => ACCENT,
                                    OutputKind::Typed => BRIGHT,
                                };
                                // A line with nothing on it still takes its room.
                                div().min_h(px(14.)).text_color(rgb(color)).child(text)
                            })),
                    )
                    .child(
                        div()
                            .flex_none()
                            .m_2()
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .border_1()
                            .border_color(rgb(BORDER))
                            .bg(rgb(INPUT))
                            .text_color(rgb(BRIGHT))
                            .child(self.input.clone()),
                    ),
            )
    }
}
