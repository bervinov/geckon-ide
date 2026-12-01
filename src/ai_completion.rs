//! Suggestions for how the line being typed goes on, shown as dim text after
//! the cursor and taken with Tab.
//!
//! A suggestion is asked for when typing pauses with the cursor at the end
//! of a line. It comes from a small, fast model, and each one is a paid
//! request, so the feature is off until the settings turn it on.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use futures::StreamExt;
use gpui::{Context, Entity, EntityId, Subscription, Task};

use crate::ai::{Client, StreamEvent};
use crate::editor::Editor;
use crate::project::Project;
use crate::settings::Settings;

/// How long typing has to pause before a suggestion is asked for.
const PAUSE: Duration = Duration::from_millis(350);
/// How much of the file around the cursor the model is shown.
const BEFORE_BYTES: usize = 6000;
const AFTER_BYTES: usize = 1500;
/// Files larger than this get no suggestions.
const MAX_FILE_BYTES: usize = 2 * 1024 * 1024;

const SYSTEM_PROMPT: &str = "\
You complete code in an editor as the user types. You are given the file's path, the text \
before the cursor and the text after it. Reply with the text that should be inserted at the \
cursor to finish the line the cursor is on: only that text, at most one line, with no \
explanation and no code fence. Do not repeat what is already before the cursor, and do not \
write what already follows it. Match the style of the surrounding code. If there is nothing \
sensible to add, reply with exactly NONE.";

struct Watched {
    /// The version of the text a suggestion was last asked about, or is
    /// about to be.
    version: u64,
    /// Counts down the pause, then holds the request; replacing it cancels both.
    work: Option<Task<()>>,
    _subscription: Subscription,
}

pub struct AiCompletions {
    project: Entity<Project>,
    watched: HashMap<EntityId, Watched>,
    /// Makes the API client for each request; tests point it at a local server.
    connect: Box<dyn Fn() -> Option<Client>>,
    /// Overrides the setting, for tests.
    enabled: Option<bool>,
}

impl AiCompletions {
    pub fn new(project: Entity<Project>, cx: &mut Context<Self>) -> Self {
        cx.observe(&project, |this, _, cx| this.sync_tabs(cx)).detach();
        let mut completions = Self {
            project,
            watched: HashMap::new(),
            connect: Box::new(Client::connect),
            enabled: None,
        };
        completions.sync_tabs(cx);
        completions
    }

    #[cfg(test)]
    pub fn enable_with(&mut self, connect: impl Fn() -> Option<Client> + 'static) {
        self.connect = Box::new(connect);
        self.enabled = Some(true);
    }

    /// Starts watching tabs that have opened and forgets those that closed.
    fn sync_tabs(&mut self, cx: &mut Context<Self>) {
        let tabs = self.project.read(cx).tabs().to_vec();
        let open: HashSet<EntityId> = tabs.iter().map(|tab| tab.entity_id()).collect();
        self.watched.retain(|id, _| open.contains(id));
        for editor in tabs {
            self.watched.entry(editor.entity_id()).or_insert_with(|| Watched {
                version: editor.read(cx).buffer().version(),
                work: None,
                _subscription: cx.observe(&editor, |this, editor, cx| this.editor_changed(&editor, cx)),
            });
        }
    }

    /// An editor changed. If its text did, a suggestion is due once the
    /// typing pauses; anything already under way is for text that is gone.
    fn editor_changed(&mut self, editor: &Entity<Editor>, cx: &mut Context<Self>) {
        let enabled = self.enabled.unwrap_or_else(|| Settings::get(cx).ai_completions);
        let Some(watched) = self.watched.get_mut(&editor.entity_id()) else {
            return;
        };
        let version = editor.read(cx).buffer().version();
        if version == watched.version {
            return;
        }
        watched.version = version;
        watched.work = None;
        if !enabled {
            return;
        }
        let editor = editor.downgrade();
        watched.work = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PAUSE).await;
            // The request is started from inside the entity, and awaited here
            // so that dropping this task drops it too.
            let Ok(Some(request)) = this.update(cx, |this, cx| {
                let editor = editor.upgrade()?;
                this.request(&editor, version, cx)
            }) else {
                return;
            };
            request.await;
        }));
    }

    /// Asks for a suggestion at the cursor, if this is a place for one.
    fn request(&mut self, editor: &Entity<Editor>, version: u64, cx: &mut Context<Self>) -> Option<Task<()>> {
        let (path, before, after, cursor) = {
            let project = self.project.read(cx);
            let editor = editor.read(cx);
            let buffer = editor.buffer();
            let cursor = editor.suggestion_point()?;
            if buffer.version() != version || buffer.len() > MAX_FILE_BYTES {
                return None;
            }
            buffer.language_name()?;
            let text = buffer.text();
            let mut from = cursor.saturating_sub(BEFORE_BYTES);
            while !text.is_char_boundary(from) {
                from += 1;
            }
            let mut to = (cursor + AFTER_BYTES).min(text.len());
            while !text.is_char_boundary(to) {
                to -= 1;
            }
            let path = buffer.path().map(|path| project.display_path(path))?;
            (path, text[from..cursor].to_string(), text[cursor..to].to_string(), cursor)
        };
        let client = (self.connect)()?;
        let prompt = format!("<path>{path}</path>\n<before>\n{before}</before>\n<after>\n{after}\n</after>");
        let mut events = client.complete(SYSTEM_PROMPT, &prompt);
        let line_start = before.rfind('\n').map_or(0, |newline| newline + 1);
        let typed = before[line_start..].to_string();
        let editor = editor.downgrade();
        Some(cx.spawn(async move |_, cx| {
            let mut reply = String::new();
            while let Some(event) = events.next().await {
                match event {
                    StreamEvent::Text(text) => reply.push_str(&text),
                    StreamEvent::Done(response) if response.is_complete() => break,
                    // A failed or refused request simply suggests nothing.
                    StreamEvent::Done(_) | StreamEvent::Failed(_) => return,
                    StreamEvent::Thinking | StreamEvent::CallingTool => {}
                }
            }
            let Some(suggestion) = suggestion(&reply, &typed) else {
                return;
            };
            editor
                .update(cx, |editor, cx| {
                    if editor.buffer().version() == version {
                        editor.show_suggestion(cursor, &suggestion, cx);
                    }
                })
                .ok();
        }))
    }
}

/// What to offer, from the model's `reply`, when `typed` is what the line
/// holds before the cursor: one line, without a code fence, and without the
/// start of the line said over again.
fn suggestion(reply: &str, typed: &str) -> Option<String> {
    let mut lines = reply.lines().filter(|line| !line.trim_start().starts_with("```"));
    let line = lines.next()?;
    if line.trim() == "NONE" {
        return None;
    }
    // Some replies start over from the beginning of the line.
    let typed_code = typed.trim_start();
    let rest = match line.trim_start().strip_prefix(typed_code) {
        Some(rest) if !typed_code.is_empty() => rest,
        _ => line,
    };
    let rest = rest.trim_end();
    (!rest.trim().is_empty()).then(|| rest.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reply_is_cut_down_to_what_goes_after_the_cursor() {
        assert_eq!(suggestion("ult = compute();", "    let res").as_deref(), Some("ult = compute();"));
        // Only the first line is offered.
        assert_eq!(suggestion("a, b);\nmore();", "call(").as_deref(), Some("a, b);"));
        // A reply that says the start of the line again loses that part.
        assert_eq!(suggestion("    let result = 1;", "    let res").as_deref(), Some("ult = 1;"));
        assert_eq!(suggestion("```rust\nfoo()\n```", "x = ").as_deref(), Some("foo()"));
        // A leading blank is part of the code.
        assert_eq!(suggestion(" = 1;", "let x").as_deref(), Some(" = 1;"));
        assert_eq!(suggestion("NONE", "let x"), None);
        assert_eq!(suggestion("", "let x"), None);
        assert_eq!(suggestion("  \n", "let x"), None);
    }
}
