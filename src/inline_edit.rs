//! Cmd-K: rewrite the selected code by instruction, in place.
//!
//! The model's reply replaces the selection as one edit. It stays tinted
//! until the user keeps it with Enter or takes it back with Escape.

use futures::StreamExt;
use gpui::{
    ClickEvent, Context, Entity, EventEmitter, Focusable, SharedString, Task, WeakEntity, Window,
    div, prelude::*, px, };
use crate::theme::{Role, rgb};
use serde_json::json;

use crate::ai::{Client, StreamEvent};
use crate::editor::{Editor, EditorEvent};
use crate::project::Project;
use crate::rules;

const BACKGROUND: Role = Role::Panel;
const BORDER: Role = Role::Border;
const ACCENT: Role = Role::Accent;
const INPUT: Role = Role::Input;
const TEXT: Role = Role::Text;
const DIM: Role = Role::Dim;
const ERROR: Role = Role::Error;

/// Files larger than this are not sent along as context; the selection is.
const MAX_CONTEXT_BYTES: usize = 300_000;

const SYSTEM_PROMPT: &str = "\
You are the inline edit command of geckon, a code editor. The user selected a passage in a file \
and typed an instruction for it. Rewrite the passage as instructed.

Your whole reply is put into the file in place of the passage, character for character. So \
reply with the new text of the passage and nothing else: no explanation before or after, and \
no Markdown code fence around it. Keep the indentation the passage has now, and keep the lines \
of it that the instruction does not ask you to change. If the passage is empty, write what \
should be inserted at that place.

A <project_instructions> block, when there is one, holds what the project asks of assistants; \
write the passage the way it says.";

pub enum InlineEditEvent {
    /// The bar was closed and the keyboard should go back to the file.
    Dismissed,
}

enum State {
    Closed,
    /// The passage is marked and the instruction is being typed.
    Asking { editor: WeakEntity<Editor>, mark: u64 },
    Working {
        editor: WeakEntity<Editor>,
        mark: u64,
        /// What has arrived of the reply so far.
        reply: String,
        /// Dropping the task cancels the request.
        _request: Task<()>,
    },
    /// The edit is in the file, waiting to be kept or undone.
    Review {
        editor: WeakEntity<Editor>,
        highlight: u64,
        old_text: String,
        new_text: String,
    },
}

pub struct InlineEdit {
    project: Entity<Project>,
    input: Entity<Editor>,
    state: State,
    error: Option<SharedString>,
    /// Makes the API client for each request; tests point it at a local server.
    connect: Box<dyn Fn() -> Option<Client>>,
}

impl InlineEdit {
    pub fn new(project: Entity<Project>, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| Editor::line("How should this change?", cx));
        cx.subscribe(&input, |this, _, event, cx| match event {
            EditorEvent::Submitted => this.confirm(cx),
            EditorEvent::Escaped => this.cancel(cx),
            _ => {}
        })
        .detach();
        Self {
            project,
            input,
            state: State::Closed,
            error: None,
            connect: Box::new(Client::connect),
        }
    }

    #[cfg(test)]
    pub fn connect_with(&mut self, connect: impl Fn() -> Option<Client> + 'static) {
        self.connect = Box::new(connect);
    }

    pub fn is_open(&self) -> bool {
        !matches!(self.state, State::Closed)
    }

    #[cfg(test)]
    pub fn is_reviewing(&self) -> bool {
        matches!(self.state, State::Review { .. })
    }

    /// Opens the bar on the selection of the file on screen, or on the
    /// cursor's line if nothing is selected.
    pub fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // An edit still under review is kept: asking again means going on from it.
        self.settle(true, cx);
        let Some(editor) = self.project.read(cx).active_editor().cloned() else {
            return;
        };
        let mark = editor.update(cx, |editor, cx| {
            let mut range = editor.selected_range();
            if range.is_empty() {
                let buffer = editor.buffer();
                let line = buffer.offset_to_position(range.start).line;
                range = buffer.line_start(line)..buffer.line_end(line);
            }
            editor.mark(range, cx)
        });
        self.state = State::Asking {
            editor: editor.downgrade(),
            mark,
        };
        self.error = None;
        self.input.update(cx, |input, cx| input.set_text("", cx));
        window.focus(&self.input.focus_handle(cx));
        cx.notify();
    }

    /// Enter: sends the instruction, or keeps the edit that is under review.
    fn confirm(&mut self, cx: &mut Context<Self>) {
        match &self.state {
            State::Asking { editor, mark } => {
                let (editor, mark) = (editor.clone(), *mark);
                self.ask(editor, mark, cx);
            }
            State::Review { .. } => self.close(true, cx),
            State::Working { .. } | State::Closed => {}
        }
    }

    /// Escape: gives up the request, or takes back the edit under review.
    fn cancel(&mut self, cx: &mut Context<Self>) {
        self.close(false, cx);
    }

    fn close(&mut self, keep: bool, cx: &mut Context<Self>) {
        self.settle(keep, cx);
        cx.emit(InlineEditEvent::Dismissed);
        cx.notify();
    }

    /// Ends whatever is going on and leaves the file as the user decided:
    /// with the edit kept, or as it was before.
    fn settle(&mut self, keep: bool, cx: &mut Context<Self>) {
        match std::mem::replace(&mut self.state, State::Closed) {
            State::Closed => {}
            State::Asking { editor, mark } | State::Working { editor, mark, .. } => {
                if let Some(editor) = editor.upgrade() {
                    editor.update(cx, |editor, cx| editor.remove_highlight(mark, cx));
                }
            }
            State::Review {
                editor,
                highlight,
                old_text,
                new_text,
            } => {
                let Some(editor) = editor.upgrade() else {
                    return;
                };
                editor.update(cx, |editor, cx| {
                    let range = editor.highlight_range(highlight);
                    editor.remove_highlight(highlight, cx);
                    if keep {
                        return;
                    }
                    // Undo only what is still as the model wrote it.
                    if let Some(range) = range.filter(|range| editor.buffer().slice(range.clone()) == new_text) {
                        let restored = editor.apply_edit(range, &old_text, cx);
                        editor.remove_highlight(restored, cx);
                    }
                });
            }
        }
    }

    fn ask(&mut self, editor: WeakEntity<Editor>, mark: u64, cx: &mut Context<Self>) {
        let instruction = self.input.read(cx).text().trim().to_string();
        if instruction.is_empty() {
            return;
        }
        let Some(target) = editor.upgrade() else {
            self.close(false, cx);
            return;
        };
        let Some(client) = (self.connect)() else {
            self.error = Some("There is no API key yet. Send a message in the AI panel to set one.".into());
            cx.notify();
            return;
        };

        let project = self.project.read(cx);
        let content = {
            let target = target.read(cx);
            let buffer = target.buffer();
            let Some(range) = target.highlight_range(mark) else {
                return;
            };
            let name = match buffer.path() {
                Some(path) => project.display_path(path),
                None => "untitled".to_string(),
            };
            let first_line = buffer.offset_to_position(range.start).line + 1;
            let last_line = buffer.offset_to_position(range.end).line + 1;
            let passage = buffer.slice(range);
            let mut blocks = Vec::new();
            if let Some(rules) = project.root().and_then(rules::read) {
                blocks.push(rules.block());
            }
            if buffer.len() <= MAX_CONTEXT_BYTES {
                blocks.push(format!("<file path=\"{name}\">\n{}\n</file>", buffer.text()));
            }
            blocks.push(format!(
                "<passage lines=\"{first_line}-{last_line}\">\n{passage}\n</passage>"
            ));
            blocks.push(instruction);
            blocks
                .into_iter()
                .map(|text| json!({"type": "text", "text": text}))
                .collect::<Vec<_>>()
        };
        let messages = [json!({"role": "user", "content": content})];
        let mut events = client.stream(SYSTEM_PROMPT, &[], &messages);
        let request = cx.spawn(async move |this, cx| {
            while let Some(event) = events.next().await {
                if this.update(cx, |this, cx| this.on_event(event, cx)).is_err() {
                    break;
                }
            }
        });
        self.state = State::Working {
            editor,
            mark,
            reply: String::new(),
            _request: request,
        };
        self.error = None;
        cx.notify();
    }

    fn on_event(&mut self, event: StreamEvent, cx: &mut Context<Self>) {
        let State::Working { editor, mark, reply, .. } = &mut self.state else {
            return;
        };
        match event {
            StreamEvent::Text(text) => reply.push_str(&text),
            StreamEvent::Thinking | StreamEvent::CallingTool => {}
            StreamEvent::Failed(message) => {
                let (editor, mark) = (editor.clone(), *mark);
                self.state = State::Asking { editor, mark };
                self.error = Some(message.into());
            }
            StreamEvent::Done(response) => {
                let (editor, mark, reply) = (editor.clone(), *mark, std::mem::take(reply));
                if response.is_complete() && !reply.trim().is_empty() {
                    self.apply(editor, mark, &reply, cx);
                } else {
                    self.state = State::Asking { editor, mark };
                    self.error = Some(match response.stop_reason.as_str() {
                        "refusal" => "The model declined this request.".into(),
                        "max_tokens" => "The rewrite was cut off at the length limit.".into(),
                        _ => "The model returned nothing to put in the file.".into(),
                    });
                }
            }
        }
        cx.notify();
    }

    /// Puts the reply in place of the marked passage.
    fn apply(&mut self, editor: WeakEntity<Editor>, mark: u64, reply: &str, cx: &mut Context<Self>) {
        let Some(target) = editor.upgrade() else {
            self.state = State::Closed;
            return;
        };
        let edit = target.update(cx, |target, cx| {
            let range = target.highlight_range(mark)?;
            target.remove_highlight(mark, cx);
            let old_text = target.buffer().slice(range.clone());
            let new_text = replacement(&old_text, reply);
            let highlight = target.apply_edit(range, &new_text, cx);
            Some((highlight, old_text, new_text))
        });
        self.state = match edit {
            Some((highlight, old_text, new_text)) => State::Review {
                editor,
                highlight,
                old_text,
                new_text,
            },
            None => State::Closed,
        };
    }
}

impl EventEmitter<InlineEditEvent> for InlineEdit {}

/// The text to put in place of `old`, from the model's `reply`: without a
/// code fence if it added one all the same, and ending in a line break
/// exactly when the passage did.
fn replacement(old: &str, reply: &str) -> String {
    let mut text = reply.trim_end_matches(['\n', '\r']);
    let fenced = text
        .trim_start()
        .strip_prefix("```")
        .and_then(|rest| rest.strip_suffix("```"))
        // The first line of a fence is the language tag.
        .and_then(|rest| rest.split_once('\n'))
        .map(|(_, body)| body);
    if let Some(body) = fenced {
        text = body.trim_end_matches(['\n', '\r']);
    }
    // The reply starts where the passage starts, so a stray leading line
    // break would add an empty line above.
    let text = text.trim_start_matches(['\n', '\r']);
    if old.ends_with('\n') {
        format!("{text}\n")
    } else {
        text.to_string()
    }
}

impl Render for InlineEdit {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let status: SharedString = match &self.state {
            State::Closed => "".into(),
            State::Asking { .. } => "Enter rewrites the tinted lines, Escape cancels".into(),
            State::Working { reply, .. } if reply.is_empty() => "Thinking…".into(),
            State::Working { .. } => "Writing…".into(),
            State::Review { .. } => "Enter keeps the change, Escape takes it back".into(),
        };
        let reviewing = matches!(self.state, State::Review { .. });
        let link = |id: &'static str, label: &'static str| {
            div()
                .id(id)
                .flex_none()
                .cursor_pointer()
                .hover(|style| style.text_color(rgb(ACCENT)))
                .child(label)
        };
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap_1()
            .px_2()
            .py_1()
            .bg(rgb(BACKGROUND))
            .border_b_1()
            .border_color(rgb(BORDER))
            .text_size(px(12.))
            .text_color(rgb(DIM))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            // The hint beside it gives way first: in a
                            // narrow pane the field was left a few letters
                            // wide, with the words to type cut off.
                            .min_w(px(220.))
                            .h(px(26.))
                            .px_2()
                            .py(px(2.))
                            .rounded_sm()
                            .border_1()
                            .border_color(rgb(ACCENT))
                            .bg(rgb(INPUT))
                            .text_color(rgb(TEXT))
                            .child(self.input.clone()),
                    )
                    .child(div().min_w_0().truncate().child(status))
                    .when(reviewing, |this| {
                        this.child(link("inline-keep", "Keep").on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| this.close(true, cx)),
                        ))
                        .child(link("inline-undo", "Undo").on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| this.close(false, cx)),
                        ))
                    }),
            )
            .children(
                self.error
                    .clone()
                    .map(|error| div().text_color(rgb(ERROR)).child(error)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reply_becomes_the_passage_as_it_stands() {
        assert_eq!(replacement("    old();", "    new();"), "    new();");
        // The passage keeps its final line break, or its lack of one.
        assert_eq!(replacement("    old();\n", "    new();"), "    new();\n");
        assert_eq!(replacement("    old();", "    new();\n\n"), "    new();");
        // A code fence the model was asked not to add is taken off.
        assert_eq!(replacement("a\n", "```rust\nlet b = 1;\nlet c = 2;\n```\n"), "let b = 1;\nlet c = 2;\n");
        assert_eq!(replacement("a", "```\nb\n```"), "b");
        // Backticks inside the code are not a fence.
        assert_eq!(replacement("a", "let s = `x`;"), "let s = `x`;");
        assert_eq!(replacement("", "\nfn new() {}\n"), "fn new() {}");
    }
}
