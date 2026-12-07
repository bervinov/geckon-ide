//! The settings as a screen: each one with what it does and what it is
//! set to, changed with a click or from the keyboard. What is changed is
//! written to the settings file at once, as if typed there, and anything
//! the file says that the screen does not show is left as it is.

use gpui::{App, ClickEvent, Context, EventEmitter, FocusHandle, Focusable, KeyDownEvent, SharedString, Window, div, prelude::*, px};
use serde_json::{Value, json};

use crate::settings::{Settings, SettingsFile};
use crate::theme::{Role, rgb};

const BACKGROUND: Role = Role::Background;
const BORDER: Role = Role::Border;
const TEXT: Role = Role::Text;
const DIM: Role = Role::Dim;
const ACCENT: Role = Role::Accent;
const SELECTED: Role = Role::Selected;
const ERROR: Role = Role::Error;
const HOVER: Role = Role::Hover;
/// How wide the settings are at most, in a window of any width: a label and
/// its value further apart than this are hard to read as one line.
const COLUMN_WIDTH: f32 = 720.;

pub enum SettingsEvent {
    /// Escape, or the link that closes it.
    Closed,
    /// A setting that is typed in is to be asked for, under its key.
    Edit(&'static str),
    /// The settings file itself is wanted, for what the screen does not show.
    OpenFile,
}

/// How a setting is changed.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// On or off.
    Switch,
    /// One of a few names, taken in turn.
    OneOf(&'static [&'static str]),
    /// A number, a step up or down at a time.
    Steps(f64, f64, f64),
    /// Typed in.
    Typed,
}

struct Row {
    key: &'static str,
    label: &'static str,
    about: &'static str,
    kind: Kind,
}

const ROWS: &[Row] = &[
    Row { key: "theme", label: "Theme", about: "One of 32, dark and light, or \"auto\" for as the system is set. Switch Theme shows them all.", kind: Kind::OneOf(crate::theme::Choice::NAMES) },
    Row { key: "font_family", label: "Font", about: "The font of the code, by family name.", kind: Kind::Typed },
    Row { key: "font_size", label: "Text size", about: "In points. Cmd-+ and Cmd-- change it too.", kind: Kind::Steps(8., 40., 1.) },
    Row { key: "soft_wrap", label: "Wrap long lines", about: "Carry a line too long for the view on in the rows under it.", kind: Kind::Switch },
    Row { key: "sticky_scroll", label: "Sticky scroll", about: "Keep the lines that head what is at the top in view there.", kind: Kind::Switch },
    Row { key: "inlay_hints", label: "Inlay hints", about: "Show the types the language server works out, in the text.", kind: Kind::Switch },
    Row { key: "blame", label: "Who changed the line", about: "Say in the status bar who last changed the cursor's line.", kind: Kind::Switch },
    Row { key: "tidy_on_save", label: "Tidy on save", about: "Take blanks off line ends and end the file with one line break.", kind: Kind::Switch },
    Row { key: "format_on_save", label: "Format on save", about: "Have the language server lay the file out on every save.", kind: Kind::Switch },
    Row { key: "auto_save", label: "Save on its own", about: "Save a file a moment after typing in it stops.", kind: Kind::Switch },
    Row { key: "ai_model", label: "AI model", about: "Claude's, GPT's and DeepSeek's, in turn. The settings file takes any other name.", kind: Kind::OneOf(&crate::ai::KNOWN_MODELS) },
    Row { key: "ai_provider", label: "AI provider", about: "Whose the model is. \"auto\" goes by the model's name.", kind: Kind::OneOf(&["auto", "anthropic", "openai", "deepseek"]) },
    Row { key: "ai_completions", label: "AI suggestions as you type", about: "Tab takes them. Every suggestion is a paid request.", kind: Kind::Switch },
    Row { key: "ai_summarise_at_tokens", label: "Summarise a chat at", about: "Tokens a conversation may come to before its start is summarised.", kind: Kind::Typed },
    Row { key: "git_fetch_minutes", label: "Ask git what is new every", about: "Minutes between fetches while a repository is open; 0 for never.", kind: Kind::Typed },
];

pub struct SettingsView {
    focus: FocusHandle,
    /// The row the keys act on.
    at: usize,
    /// Why the last change could not be made.
    error: Option<SharedString>,
}

impl EventEmitter<SettingsEvent> for SettingsView {}

/// The settings as the file writes them, to read any one by its key.
fn as_json(settings: &Settings) -> Value {
    serde_json::from_str(&settings.to_json()).expect("to_json writes JSON")
}

/// A setting's value as the screen shows it.
fn shown(value: &Value) -> String {
    match value {
        Value::Bool(true) => "On".to_string(),
        Value::Bool(false) => "Off".to_string(),
        Value::String(text) => text.clone(),
        Value::Number(number) => number.as_f64().map_or_else(|| number.to_string(), |number| format!("{number}")),
        other => other.to_string(),
    }
}

/// Sets one setting, if the settings file would take the value: it is
/// written to the file and put in force. The error says why not.
pub fn change(key: &str, value: Value, cx: &mut App) -> Result<(), String> {
    let mut wanted = as_json(&Settings::get(cx));
    wanted[key] = value.clone();
    let settings = Settings::parse(&wanted.to_string())?;
    if let Some(file) = cx.try_global::<SettingsFile>().map(|file| file.0.clone()) {
        settings.save_value(&file, key, value).map_err(|cause| format!("The settings file could not be written: {cause}"))?;
    }
    settings.apply(cx);
    Ok(())
}

/// What a typed value stands for: a number where the setting is one.
pub fn typed_value(key: &str, typed: &str) -> Value {
    let typed = typed.trim();
    match as_json(&Settings::default())[key] {
        Value::Number(_) => typed.replace([',', '_', ' '], "").parse::<u64>().map_or_else(|_| json!(typed), |number| json!(number)),
        _ => json!(typed),
    }
}

/// What a setting that is typed in is set to now, to start from.
pub fn current_text(key: &str, cx: &App) -> String {
    shown(&as_json(&Settings::get(cx))[key])
}

impl SettingsView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self { focus: cx.focus_handle(), at: 0, error: None }
    }

    /// Changes the setting on the row numbered `row`: a switch is turned,
    /// a choice goes on to the next, a number goes a step up, or down
    /// with `back`; one that is typed in is asked for.
    fn act(&mut self, row: usize, back: bool, cx: &mut Context<Self>) {
        let Some(row) = ROWS.get(row) else {
            return;
        };
        let now = as_json(&Settings::get(cx))[row.key].clone();
        let value = match row.kind {
            Kind::Switch => json!(!now.as_bool().unwrap_or(false)),
            Kind::OneOf(names) => {
                let at = names.iter().position(|name| now.as_str() == Some(*name)).unwrap_or(0);
                let next = if back { at + names.len() - 1 } else { at + 1 } % names.len();
                json!(names[next % names.len()])
            }
            Kind::Steps(least, most, step) => {
                let now = now.as_f64().unwrap_or(least);
                json!((if back { now - step } else { now + step }).clamp(least, most))
            }
            Kind::Typed => {
                cx.emit(SettingsEvent::Edit(row.key));
                return;
            }
        };
        self.error = change(row.key, value, cx).err().map(SharedString::from);
        cx.notify();
    }

    /// Says why a typed value was not taken, or that all is well.
    pub fn set_error(&mut self, error: Option<String>, cx: &mut Context<Self>) {
        self.error = error.map(SharedString::from);
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if keystroke.modifiers.platform || keystroke.modifiers.control || keystroke.modifiers.alt {
            return;
        }
        match keystroke.key.as_str() {
            "escape" => cx.emit(SettingsEvent::Closed),
            "down" | "j" => self.at = (self.at + 1).min(ROWS.len() - 1),
            "up" | "k" => self.at = self.at.saturating_sub(1),
            "enter" | "space" | "right" => self.act(self.at, false, cx),
            "left" => self.act(self.at, true, cx),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// What is shown, row by row, for tests to read: the row the keys are
    /// at is marked.
    #[cfg(test)]
    pub fn lines(&self, cx: &App) -> Vec<String> {
        let values = as_json(&Settings::get(cx));
        let mut lines: Vec<String> = ROWS
            .iter()
            .enumerate()
            .map(|(index, row)| format!("{}{}: {}", if index == self.at { "> " } else { "" }, row.label, shown(&values[row.key])))
            .collect();
        lines.extend(self.error.as_ref().map(|error| format!("! {error}")));
        lines
    }
}

impl Focusable for SettingsView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for SettingsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let values = as_json(&Settings::get(cx));
        let link = |id: &'static str, label: &'static str| {
            div().id(id).flex_none().cursor_pointer().text_color(rgb(ACCENT)).hover(|style| style.text_color(rgb(TEXT))).child(label)
        };
        // The screen is the window's; what is on it keeps to a column in
        // the middle, so that a setting and its value stay within one look.
        let column = div()
            .debug_selector(|| "settings-column".into())
            .h_full()
            .w_full()
            .max_w(px(COLUMN_WIDTH))
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_4()
                    .px_4()
                    .pt_6()
                    .pb_1()
                    .child(div().flex_1().text_size(px(20.)).child("Settings"))
                    .child(link("settings-file", "Open settings file").on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(SettingsEvent::OpenFile))))
                    .child(link("settings-close", "Close").on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(SettingsEvent::Closed)))),
            )
            .child(
                div()
                    .flex_none()
                    .px_4()
                    .pb_3()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .text_size(px(12.))
                    .text_color(rgb(DIM))
                    .child("Click a setting to change it, or ↑↓ to move, Enter or → to change, ← back. Esc closes."),
            )
            .children(self.error.clone().map(|error| div().px_4().py_1().text_color(rgb(ERROR)).child(error)))
            .child(
                div().id("settings-rows").flex_1().overflow_y_scroll().py_2().children(ROWS.iter().enumerate().map(|(index, row)| {
                    div()
                        .id(("setting", index))
                        .debug_selector(move || format!("setting-{index}"))
                        .px_4()
                        .py_1()
                        .flex()
                        .items_center()
                        .gap_4()
                        .rounded_md()
                        .cursor_pointer()
                        .hover(|row| row.bg(rgb(HOVER)))
                        .when(index == self.at, |row| row.bg(rgb(SELECTED)))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.at = index;
                            this.act(index, false, cx);
                        }))
                        .child(
                            div()
                                .flex_1()
                                .flex()
                                .flex_col()
                                .child(row.label)
                                .child(div().text_size(px(11.)).text_color(rgb(DIM)).child(row.about)),
                        )
                        .child(div().flex_none().text_color(rgb(ACCENT)).child(shown(&values[row.key])))
                })),
            );
        div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .size_full()
            .flex()
            .justify_center()
            .bg(rgb(BACKGROUND))
            .text_color(rgb(TEXT))
            .text_size(px(13.))
            .child(column)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_row_is_a_setting_the_file_has() {
        let values = as_json(&Settings::default());
        for row in ROWS {
            assert!(!values[row.key].is_null(), "{} is not a setting", row.key);
        }
        assert_eq!(typed_value("git_fetch_minutes", " 15 "), json!(15));
        assert_eq!(typed_value("ai_summarise_at_tokens", "200,000"), json!(200_000));
        assert_eq!(typed_value("ai_model", " claude-x "), json!("claude-x"));
        assert_eq!(typed_value("git_fetch_minutes", "soon"), json!("soon"));
        assert_eq!(shown(&json!(13.0)), "13");
        assert_eq!(shown(&json!(true)), "On");
    }
}
