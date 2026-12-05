//! The plan of an interactive rebase, over the branch graph: the commits
//! after the one it starts from, oldest first, each with what is to be
//! done with it. Keys set what, Alt-Up and Alt-Down change the order, R
//! rewrites a message below the list, Enter runs the plan.

use gpui::{
    App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, KeyDownEvent, SharedString, Window, div, prelude::*, px,
};

use crate::editor::{Editor, EditorEvent};
use crate::git::{self, Action, PlannedCommit};
use crate::theme::{Role, rgb};

const BACKGROUND: Role = Role::Background;
const BORDER: Role = Role::Border;
const TEXT: Role = Role::Text;
const DIM: Role = Role::Dim;
const HOVER: Role = Role::Hover;
const SELECTED: Role = Role::Selected;
const ACCENT: Role = Role::Accent;
const ERROR: Role = Role::Error;
const INPUT: Role = Role::Input;

const ROW_HEIGHT: f32 = 24.;

pub enum PlanEvent {
    /// Enter: the commits, in their new order, with what to do with each.
    Run(Vec<(String, Action)>),
    /// Escape, or the link that goes back to the graph.
    Closed,
}

pub struct RebasePlanView {
    focus: FocusHandle,
    /// The commit the rebase starts from: its id and short id.
    base: (String, String),
    steps: Vec<(PlannedCommit, Action)>,
    selected: usize,
    /// What went wrong with the last thing asked for, until the next key.
    note: Option<SharedString>,
    /// The message being rewritten for the selected commit.
    message: Option<Entity<Editor>>,
}

impl EventEmitter<PlanEvent> for RebasePlanView {}

impl Focusable for RebasePlanView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl RebasePlanView {
    pub fn new(base: (String, String), commits: Vec<PlannedCommit>, cx: &mut Context<Self>) -> Self {
        let steps = commits.into_iter().map(|commit| (commit, Action::Pick)).collect();
        Self { focus: cx.focus_handle(), base, steps, selected: 0, note: None, message: None }
    }

    pub fn base(&self) -> &str {
        &self.base.0
    }

    /// The plan as text, for tests: the pointer, what is done, the short id
    /// and the subject it will have.
    #[cfg(test)]
    pub fn lines(&self) -> Vec<String> {
        self.steps
            .iter()
            .enumerate()
            .map(|(index, (commit, action))| {
                let pointer = if index == self.selected { "›" } else { " " };
                format!("{pointer} {} {} {}", action.word(), commit.short, subject(commit, action))
            })
            .collect()
    }

    #[cfg(test)]
    pub fn note(&self) -> Option<String> {
        self.note.as_ref().map(ToString::to_string)
    }

    /// The editor of the message being rewritten, for tests.
    #[cfg(test)]
    pub fn message_editor(&self) -> Option<Entity<Editor>> {
        self.message.clone()
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected = index.min(self.steps.len().saturating_sub(1));
        self.note = None;
        cx.notify();
    }

    /// Moves the selected commit one place up or down.
    fn shift(&mut self, down: bool, cx: &mut Context<Self>) {
        let to = if down { self.selected + 1 } else { self.selected.wrapping_sub(1) };
        if to < self.steps.len() {
            self.steps.swap(self.selected, to);
            self.selected = to;
        }
        self.note = None;
        cx.notify();
    }

    fn set(&mut self, action: Action, cx: &mut Context<Self>) {
        if let Some(step) = self.steps.get_mut(self.selected) {
            step.1 = action;
        }
        self.note = None;
        cx.notify();
    }

    /// R: the selected commit's message, below the list, to be rewritten.
    fn reword(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((commit, action)) = self.steps.get(self.selected) else {
            return;
        };
        let text = match action {
            Action::Reword(message) => message.clone(),
            _ => commit.message.clone(),
        };
        let editor = cx.new(|cx| {
            let mut editor = Editor::prompt("The commit's message", cx);
            editor.set_text(&text, cx);
            editor
        });
        cx.subscribe_in(&editor, window, |this, editor, event, window, cx| match event {
            EditorEvent::Submitted => {
                let text = editor.read(cx).text();
                this.keep_message(text, window, cx);
            }
            EditorEvent::Escaped => this.close_message(window, cx),
            _ => {}
        })
        .detach();
        window.focus(&editor.focus_handle(cx));
        self.message = Some(editor);
        self.note = None;
        cx.notify();
    }

    /// Enter in the message: the commit is to have it, unless it is the one
    /// it has.
    fn keep_message(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let text = text.trim().to_string();
        if text.is_empty() {
            self.note = Some("A commit needs a message.".into());
            cx.notify();
            return;
        }
        if let Some((commit, action)) = self.steps.get_mut(self.selected) {
            *action = if text == commit.message.trim() { Action::Pick } else { Action::Reword(text) };
        }
        self.close_message(window, cx);
    }

    fn close_message(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.message = None;
        window.focus(&self.focus);
        cx.notify();
    }

    /// Enter: runs the plan, if it can work.
    fn run(&mut self, cx: &mut Context<Self>) {
        let steps: Vec<(String, Action)> = self.steps.iter().map(|(commit, action)| (commit.id.clone(), action.clone())).collect();
        if let Some(problem) = git::plan_problem(&steps) {
            self.note = Some(problem.into());
            cx.notify();
            return;
        }
        cx.emit(PlanEvent::Run(steps));
    }

    /// Says what went wrong, under the heading.
    pub fn set_note(&mut self, note: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.note = Some(note.into());
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // The keys are the message's while it is being rewritten.
        if self.message.is_some() {
            return;
        }
        let keystroke = &event.keystroke;
        let modifiers = &keystroke.modifiers;
        if modifiers.platform || modifiers.control {
            return;
        }
        match (keystroke.key.as_str(), modifiers.alt) {
            ("up", true) => self.shift(false, cx),
            ("down", true) => self.shift(true, cx),
            (_, true) => return,
            ("escape", _) => cx.emit(PlanEvent::Closed),
            ("down" | "j", _) => self.select(self.selected + 1, cx),
            ("up" | "k", _) => self.select(self.selected.saturating_sub(1), cx),
            ("home", _) => self.select(0, cx),
            ("end", _) => self.select(self.steps.len(), cx),
            ("p", _) => self.set(Action::Pick, cx),
            ("s", _) => self.set(Action::Squash, cx),
            ("f", _) => self.set(Action::Fixup, cx),
            ("d", _) => self.set(Action::Drop, cx),
            ("r", _) => self.reword(window, cx),
            ("enter", _) => self.run(cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn render_row(&self, index: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (commit, action) = &self.steps[index];
        let color = match action {
            Action::Pick => TEXT,
            Action::Reword(_) => ACCENT,
            Action::Squash | Action::Fixup => Role::TokenKeyword,
            Action::Drop => DIM,
        };
        // What joins the commit above it is drawn under it.
        let joins = matches!(action, Action::Squash | Action::Fixup);
        let what = match action {
            Action::Squash => "joins the one above, both messages kept".to_string(),
            Action::Fixup => "joins the one above, its message dropped".to_string(),
            Action::Drop => "left out".to_string(),
            Action::Reword(_) => format!("was: {}", commit.subject),
            Action::Pick => String::new(),
        };
        div()
            .id(("step", index))
            .debug_selector(move || format!("step-{index}"))
            .w_full()
            .h(px(ROW_HEIGHT))
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .cursor_pointer()
            .when(index == self.selected, |row| row.bg(rgb(SELECTED)))
            .when(index != self.selected, |row| row.hover(|style| style.bg(rgb(HOVER))))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.select(index, cx)))
            .child(div().flex_none().w(px(56.)).text_color(rgb(color)).font_family("Menlo").child(action.word()))
            .child(div().flex_none().text_color(rgb(DIM)).font_family("Menlo").child(commit.short.clone()))
            .when(joins, |row| row.child(div().flex_none().text_color(rgb(color)).child("↑")))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_color(rgb(if *action == Action::Drop { DIM } else { TEXT }))
                    .child(subject(commit, action).to_string()),
            )
            .child(div().flex_none().text_color(rgb(DIM)).child(what))
    }
}

/// The subject the commit will have.
fn subject<'a>(commit: &'a PlannedCommit, action: &'a Action) -> &'a str {
    match action {
        Action::Reword(message) => message.lines().next().unwrap_or_default(),
        _ => &commit.subject,
    }
}

impl Render for RebasePlanView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let heading = format!(
            "Interactive rebase onto {}  ·  P pick, R reword, S squash, F fixup, D drop, Alt-↑↓ to reorder, Enter to run, Esc to go back",
            self.base.1
        );
        let rows: Vec<_> = (0..self.steps.len()).map(|index| self.render_row(index, cx)).collect();
        let selected_short = self.steps.get(self.selected).map(|(commit, _)| commit.short.clone()).unwrap_or_default();
        div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(BACKGROUND))
            .text_color(rgb(TEXT))
            .text_size(px(13.))
            .child(
                div()
                    .h(px(32.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_4()
                    .px_3()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().child(heading))
                    .child(
                        div()
                            .id("plan-back")
                            .flex_none()
                            .cursor_pointer()
                            .text_color(rgb(ACCENT))
                            .hover(|style| style.text_color(rgb(TEXT)))
                            .child("Back to the graph")
                            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(PlanEvent::Closed))),
                    ),
            )
            .children(self.note.clone().map(|note| div().px_3().py_1().text_color(rgb(ERROR)).child(note)))
            .child(div().px_3().py_1().text_color(rgb(DIM)).child("Oldest first, as they will be made."))
            .child(div().id("plan-rows").flex_1().overflow_y_scroll().children(rows))
            .children(self.message.clone().map(|editor| {
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_3()
                    .border_t_1()
                    .border_color(rgb(BORDER))
                    .child(div().text_color(rgb(DIM)).child(format!(
                        "New message for {selected_short}  ·  Enter to keep it, Shift-Enter for a new line, Esc to leave it as it was"
                    )))
                    .child(div().h(px(120.)).p_2().rounded_sm().border_1().border_color(rgb(BORDER)).bg(rgb(INPUT)).child(editor))
            }))
    }
}
