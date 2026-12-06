//! A snippet being filled in: the places in it to type, which Tab and
//! Shift-Tab go between. A place written more than once in the snippet is
//! typed in at once, with a cursor at each of its ranges.

use super::*;
use crate::snippets;

/// The places of a snippet that has been put into the text.
pub(super) struct SnippetSession {
    /// Each place with its ranges in the text, in the order they are
    /// visited; the last is where the cursor ends up.
    stops: Vec<Vec<Range<usize>>>,
    /// The place being typed in.
    current: usize,
}

/// Where a place's `range` ends up after `edited` was replaced by text of
/// `new_len` bytes. A place grows with what is typed inside it; text put
/// right at its edge is its own only if it is the place being typed in.
fn rebase_stop(range: &Range<usize>, edited: &Range<usize>, new_len: usize, current: bool) -> Range<usize> {
    let inside = edited.start >= range.start && edited.end <= range.end;
    let at_edge = edited.is_empty() && (edited.start == range.start || edited.start == range.end);
    if inside && (current || !at_edge) {
        range.start..range.end - edited.len() + new_len
    } else {
        crate::edits::rebase(range, edited, new_len)
    }
}

impl Editor {
    /// Puts a snippet's body in place of `range`, as one step to undo, and
    /// selects its first place to type in.
    pub(super) fn insert_snippet(&mut self, range: Range<usize>, body: &str, cx: &mut Context<Self>) {
        let line = self.buffer.line(self.buffer.offset_to_position(range.start).line);
        let indent: String = line.chars().take_while(|ch| *ch == ' ' || *ch == '\t').collect();
        let variables = snippets::Variables {
            selected_text: self.selected_text().unwrap_or_default(),
            file: self.buffer.path().map(Path::to_path_buf),
        };
        let expansion = snippets::expand(body, &indent, &variables);
        self.snippet = None;
        self.buffer.break_undo_group();
        self.edit(range.clone(), &expansion.text, cx);
        self.buffer.break_undo_group();
        let at = |stop: Vec<Range<usize>>| stop.into_iter().map(|place| place.start + range.start..place.end + range.start).collect();
        let stops = expansion.stops.into_iter().map(at).collect();
        self.snippet = Some(SnippetSession { stops, current: 0 });
        self.select_stop(0, cx);
    }

    /// Tab after a snippet's prefix: puts the snippet in its place. Returns
    /// whether there was one.
    pub(super) fn expand_snippet(&mut self, cx: &mut Context<Self>) -> bool {
        if self.mode != Mode::Code || !self.selected_range.is_empty() || !self.extra.is_empty() || self.acting_at_many {
            return false;
        }
        let Some(language) = self.buffer.language_name() else {
            return false;
        };
        let cursor = self.cursor();
        let line_start = self.buffer.line_start(self.buffer.offset_to_position(cursor).line);
        let before = self.buffer.slice(line_start..cursor);
        let user = cx.try_global::<snippets::UserSnippets>().map(|user| user.0.as_slice()).unwrap_or_default();
        let Some(snippet) = snippets::at_end_of(&before, language, user) else {
            return false;
        };
        self.insert_snippet(cursor - snippet.prefix.len()..cursor, &snippet.body, cx);
        true
    }

    /// Selects the place at `index`: each of its ranges with a cursor of
    /// its own. The last place ends the snippet.
    fn select_stop(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(session) = self.snippet.as_mut() else {
            return;
        };
        session.current = index;
        let ranges = session.stops[index].clone();
        if index + 1 == session.stops.len() {
            self.snippet = None;
        }
        self.select_ranges(ranges);
        self.auto_closers.clear();
        self.completions = None;
        self.suggestion = None;
        self.goal_column = None;
        self.autoscroll = true;
        self.buffer.break_undo_group();
        cx.notify();
    }

    /// Whether a snippet is being filled in and the cursor is still in the
    /// place being typed in. One the cursor has left is over.
    fn snippet_in_hand(&mut self) -> bool {
        let Some(session) = &self.snippet else {
            return false;
        };
        let place = &session.stops[session.current][0];
        let in_place = place.start <= self.selected_range.start && self.selected_range.end <= place.end;
        if !in_place {
            self.snippet = None;
        }
        in_place
    }

    /// Tab or Shift-Tab in a snippet: goes to the next place to type in, or
    /// back to the one before. Returns `false` if no snippet is in hand.
    pub(super) fn go_to_stop(&mut self, forward: bool, cx: &mut Context<Self>) -> bool {
        if self.has_completions() || self.suggestion.is_some() || !self.snippet_in_hand() {
            return false;
        }
        let current = self.snippet.as_ref().map_or(0, |session| session.current);
        let next = if forward { current + 1 } else { current.saturating_sub(1) };
        self.select_stop(next, cx);
        true
    }

    /// Escape in a snippet: leaves it as it is. Returns whether there was one.
    pub(super) fn end_snippet(&mut self, cx: &mut Context<Self>) -> bool {
        let had_one = self.snippet_in_hand();
        self.snippet = None;
        if had_one {
            cx.notify();
        }
        had_one
    }

    /// Moves the places along with an edit.
    pub(super) fn rebase_snippet(&mut self, edited: &Range<usize>, new_len: usize) {
        let Some(session) = self.snippet.as_mut() else {
            return;
        };
        for (index, stop) in session.stops.iter_mut().enumerate() {
            for range in stop {
                *range = rebase_stop(range, edited, new_len, index == session.current);
            }
        }
    }

    /// The snippets of the file's language as completions: the prefix, and
    /// what the snippet is for.
    pub(super) fn snippet_completions(&self, cx: &App) -> Vec<intel::Completion> {
        let Some(language) = self.buffer.language_name().filter(|_| self.mode == Mode::Code) else {
            return Vec::new();
        };
        let user = cx.try_global::<snippets::UserSnippets>().map(|user| user.0.as_slice()).unwrap_or_default();
        snippets::for_language(language, user)
            .into_iter()
            .map(|snippet| intel::Completion {
                label: snippet.prefix.clone(),
                detail: format!("snippet · {}", snippet.description),
                insert_text: snippets::plain_text(&snippet.body),
                filter_text: snippet.prefix.to_lowercase(),
                // After a server's completions that fit as well.
                sort_text: format!("~{}", snippet.prefix),
                snippet: Some(snippet.body),
                source: serde_json::Value::Null,
            })
            .collect()
    }

    /// Opens a menu of the snippets whose prefix starts with the word being
    /// typed, once it is two letters long, unless a menu is up already.
    /// With `all`, as Ctrl-Space asks, every snippet of the language, the
    /// word or no word.
    pub(super) fn offer_snippets_with(&mut self, all: bool, cx: &mut Context<Self>) {
        if self.completions.is_some() || !self.extra.is_empty() || !self.selected_range.is_empty() {
            return;
        }
        let anchor = self.completion_anchor();
        let typed = self.buffer.slice(anchor..self.cursor()).to_lowercase();
        if !all && typed.chars().count() < 2 {
            return;
        }
        let snippets = self.snippet_completions(cx);
        if snippets.iter().any(|item| item.filter_text.starts_with(&typed)) {
            self.show_completions(anchor, Vec::new(), cx);
        }
    }

    pub(super) fn offer_snippets(&mut self, cx: &mut Context<Self>) {
        self.offer_snippets_with(false, cx);
    }

    /// The ranges of every place of the snippet in hand, for tests.
    #[cfg(test)]
    pub fn snippet_stops(&self) -> Option<(Vec<Vec<Range<usize>>>, usize)> {
        self.snippet.as_ref().map(|session| (session.stops.clone(), session.current))
    }
}

#[cfg(test)]
mod tests {
    use gpui::{TestAppContext, VisualTestContext};

    use super::*;
    use crate::buffer::Buffer;

    fn open(text: &str, file: &str, cx: &mut TestAppContext) -> (Entity<Editor>, VisualTestContext) {
        cx.update(crate::editor::bind_keys);
        let mut buffer = Buffer::new_file(Path::new(file));
        buffer.replace(0..0, text);
        let window = cx.add_window(|window, cx| {
            let editor = Editor::new(buffer, cx);
            window.focus(&editor.focus_handle);
            editor
        });
        let editor = window.root(cx).unwrap();
        (editor, VisualTestContext::from_window(window.into(), cx))
    }

    fn at_end(editor: &Entity<Editor>, cx: &mut VisualTestContext) {
        editor.update(cx, |editor, cx| {
            let end = editor.buffer.len();
            editor.move_to(end, cx);
        });
    }

    fn state(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> (String, Vec<String>) {
        editor.read_with(cx, |editor, _| {
            let (selections, _) = editor.selections();
            let selected = selections.iter().map(|selection| editor.buffer.slice(selection.range.clone())).collect();
            (editor.buffer.text(), selected)
        })
    }

    #[gpui::test]
    fn tab_expands_a_prefix_and_goes_from_place_to_place(cx: &mut TestAppContext) {
        let (editor, mut window) = open("fn main() {\n    for", "/p/main.rs", cx);
        let cx = &mut window;
        at_end(&editor, cx);
        cx.simulate_keystrokes("tab");
        assert_eq!(state(&editor, cx), ("fn main() {\n    for item in items {\n        \n    }".into(), vec!["item".into()]));
        cx.simulate_input("x");
        cx.simulate_keystrokes("tab");
        assert_eq!(state(&editor, cx).1, vec!["items".to_string()]);
        cx.simulate_input("list");
        // Back to the first place, which kept what was typed there.
        cx.simulate_keystrokes("shift-tab");
        assert_eq!(state(&editor, cx).1, vec!["x".to_string()]);
        cx.simulate_keystrokes("tab tab");
        let (text, selected) = state(&editor, cx);
        assert_eq!(text, "fn main() {\n    for x in list {\n        \n    }");
        assert_eq!(selected, vec![String::new()]);
        let cursor = editor.read_with(cx, |editor, _| editor.cursor());
        assert_eq!(cursor, text.find("{\n        ").unwrap() + 10);
        // The snippet is over: Tab indents again.
        assert!(editor.read_with(cx, |editor, _| editor.snippet_stops().is_none()));
        cx.simulate_keystrokes("tab");
        assert!(state(&editor, cx).0.contains("{\n            \n"));
        // One step undoes the indent, the next what was typed, and so on.
        cx.simulate_keystrokes("cmd-z");
        assert_eq!(state(&editor, cx).0, "fn main() {\n    for x in list {\n        \n    }");
    }

    #[gpui::test]
    fn a_place_written_twice_is_typed_in_at_once(cx: &mut TestAppContext) {
        let (editor, mut window) = open("package main\n\nfunc f() {\n\tfor", "/p/main.go", cx);
        let cx = &mut window;
        at_end(&editor, cx);
        cx.simulate_keystrokes("tab");
        assert_eq!(state(&editor, cx).1, vec!["i".to_string(), "i".to_string(), "i".to_string()]);
        cx.simulate_input("index");
        assert_eq!(state(&editor, cx).0, "package main\n\nfunc f() {\n\tfor index := 0; index < n; index++ {\n\t    \n\t}");
        cx.simulate_keystrokes("tab");
        assert_eq!(state(&editor, cx).1, vec!["n".to_string()]);
    }

    #[gpui::test]
    fn escape_or_leaving_the_place_ends_the_snippet(cx: &mut TestAppContext) {
        let (editor, mut window) = open("def", "/p/a.py", cx);
        let cx = &mut window;
        at_end(&editor, cx);
        cx.simulate_keystrokes("tab");
        assert_eq!(state(&editor, cx), ("def name():\n    pass".into(), vec!["name".into()]));
        cx.simulate_keystrokes("escape");
        assert!(editor.read_with(cx, |editor, _| editor.snippet_stops().is_none()));
        // A fresh one, left by moving the cursor away: Tab is Tab again.
        editor.update(cx, |editor, cx| editor.replace(0..editor.buffer.len(), "def", cx));
        cx.simulate_keystrokes("tab");
        assert!(editor.read_with(cx, |editor, _| editor.snippet_stops().is_some()));
        cx.simulate_keystrokes("cmd-down");
        cx.simulate_keystrokes("tab");
        assert_eq!(state(&editor, cx).0, "def name():\n    pass    ");
        assert!(editor.read_with(cx, |editor, _| editor.snippet_stops().is_none()));
    }

    #[gpui::test]
    fn no_prefix_no_language_or_a_word_is_just_tab(app: &mut TestAppContext) {
        let (editor, mut window) = open("before", "/p/a.go", app);
        let cx = &mut window;
        at_end(&editor, cx);
        cx.simulate_keystrokes("tab");
        assert_eq!(state(&editor, cx).0, "before  ");
        let (editor, mut window) = open("for", "/p/notes.txt", app);
        let cx = &mut window;
        at_end(&editor, cx);
        cx.simulate_keystrokes("tab");
        assert_eq!(state(&editor, cx).0, "for ");
    }

    #[gpui::test]
    fn the_users_snippets_come_first(cx: &mut TestAppContext) {
        cx.update(|cx| {
            snippets::apply(r#"{"Mine": {"scope": "rust", "prefix": "for", "body": "loop { $1 }"}}"#, cx);
        });
        let (editor, mut window) = open("for", "/p/a.rs", cx);
        let cx = &mut window;
        at_end(&editor, cx);
        cx.simulate_keystrokes("tab");
        assert_eq!(state(&editor, cx).0, "loop {  }");
    }

    #[gpui::test]
    fn a_completion_sent_as_a_snippet_gives_its_places(cx: &mut TestAppContext) {
        let (editor, mut window) = open("let v = ma", "/p/a.rs", cx);
        let cx = &mut window;
        at_end(&editor, cx);
        editor.update(cx, |editor, cx| {
            let completion = intel::Completion {
                label: "max".into(),
                detail: String::new(),
                insert_text: "max(a, b)".into(),
                snippet: Some("max(${1:a}, ${2:b})$0".into()),
                filter_text: "max".into(),
                sort_text: "max".into(),
                source: serde_json::Value::Null,
            };
            editor.show_completions(8, vec![completion], cx);
        });
        cx.simulate_keystrokes("tab");
        assert_eq!(state(&editor, cx), ("let v = max(a, b)".into(), vec!["a".into()]));
        cx.simulate_input("1");
        cx.simulate_keystrokes("tab");
        cx.simulate_input("2");
        cx.simulate_keystrokes("tab");
        assert_eq!(state(&editor, cx), ("let v = max(1, 2)".into(), vec![String::new()]));
        assert_eq!(editor.read_with(cx, |editor, _| editor.cursor()), "let v = max(1, 2)".len());
    }

    fn labels(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> Vec<String> {
        editor.read_with(cx, |editor, _| editor.completion_labels())
    }

    #[gpui::test]
    fn two_letters_of_a_prefix_open_a_menu_of_snippets_without_a_server(cx: &mut TestAppContext) {
        let (editor, mut window) = open("", "/p/a.py", cx);
        let cx = &mut window;
        // One letter is not enough, and a word no prefix starts with opens nothing.
        cx.simulate_input("d");
        assert!(labels(&editor, cx).is_empty());
        cx.simulate_input("e");
        assert_eq!(labels(&editor, cx), ["def"]);
        // Tab on it expands it, as Tab after its prefix does.
        cx.simulate_keystrokes("tab");
        assert_eq!(state(&editor, cx), ("def name():\n    pass".into(), vec!["name".into()]));
        assert!(labels(&editor, cx).is_empty());
        cx.simulate_keystrokes("escape cmd-down enter");
        cx.simulate_input("xy");
        assert!(labels(&editor, cx).is_empty());
        // Loose matches are not offered: "ws" is in no prefix's start.
        cx.simulate_keystrokes("enter");
        cx.simulate_input("ws");
        assert!(labels(&editor, cx).is_empty());
    }

    #[gpui::test]
    fn ctrl_space_lists_every_snippet_and_enter_takes_one(cx: &mut TestAppContext) {
        let (editor, mut window) = open("package main\n\n", "/p/main.go", cx);
        let cx = &mut window;
        at_end(&editor, cx);
        cx.simulate_keystrokes("ctrl-space");
        assert_eq!(labels(&editor, cx), ["for", "forr", "func", "iferr", "struct", "test"]);
        // Typing narrows it to the prefixes it starts.
        cx.simulate_input("i");
        assert_eq!(labels(&editor, cx), ["iferr"]);
        cx.simulate_keystrokes("enter");
        assert_eq!(state(&editor, cx), ("package main\n\nif err != nil {\n    return err\n}".into(), vec!["err".into()]));
    }

    #[gpui::test]
    fn snippets_follow_a_servers_completions_in_its_menu(cx: &mut TestAppContext) {
        cx.update(|cx| {
            snippets::apply(r#"{"Print": {"scope": "rust", "prefix": "dbg", "body": "dbg!(&$1);", "description": "Print a value"}}"#, cx);
        });
        let (editor, mut window) = open("fn f() {\n    fo", "/p/a.rs", cx);
        let cx = &mut window;
        at_end(&editor, cx);
        editor.update(cx, |editor, cx| {
            let anchor = editor.completion_anchor();
            let from_server = |label: &str| intel::Completion {
                label: label.into(),
                detail: String::new(),
                insert_text: label.into(),
                snippet: None,
                filter_text: label.into(),
                sort_text: label.into(),
                source: serde_json::json!({"label": label}),
            };
            editor.show_completions(anchor, vec![from_server("format"), from_server("from_str")], cx);
        });
        // The server's loose match stays; the snippet that starts with "fo" follows its own.
        assert_eq!(labels(&editor, cx), ["format", "for", "from_str"]);
        // The user's are among them, marked as snippets.
        let mine = editor.read_with(cx, |editor, cx| editor.snippet_completions(cx).into_iter().find(|item| item.label == "dbg"));
        let mine = mine.expect("the user's snippet is offered");
        assert_eq!((mine.detail.as_str(), mine.insert_text.as_str()), ("snippet · Print a value", "dbg!(&);"));
        cx.simulate_keystrokes("escape");
        cx.simulate_input("x db");
        assert_eq!(labels(&editor, cx), ["dbg"]);
    }

    #[test]
    fn places_grow_with_what_is_typed_in_them() {
        // Typed at the edge of the place being typed in: its own.
        assert_eq!(rebase_stop(&(4..4), &(4..4), 3, true), 4..7);
        assert_eq!(rebase_stop(&(4..8), &(8..8), 1, true), 4..9);
        // At the edge of another place: not its own, even an empty one.
        assert_eq!(rebase_stop(&(8..12), &(8..8), 1, false), 9..13);
        assert_eq!(rebase_stop(&(4..8), &(8..8), 1, false), 4..8);
        assert_eq!(rebase_stop(&(8..8), &(8..8), 1, false), 9..9);
        // Replaced whole, or inside.
        assert_eq!(rebase_stop(&(4..8), &(4..8), 2, false), 4..6);
        assert_eq!(rebase_stop(&(4..8), &(5..6), 0, false), 4..7);
        // Before or after it.
        assert_eq!(rebase_stop(&(4..8), &(0..1), 3, false), 6..10);
        assert_eq!(rebase_stop(&(4..8), &(9..9), 3, false), 4..8);
    }
}
