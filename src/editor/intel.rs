//! What a language server contributes to an editor: problems underlined in
//! the text, and a menu of completions for the word being typed.

use super::*;

/// How serious a problem is. The order is from most to least serious.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Error,
    Warning,
    Info,
}

impl Severity {
    pub fn color(self) -> u32 {
        match self {
            Severity::Error => 0xe06c75,
            Severity::Warning => 0xe5c07b,
            Severity::Info => 0x61afef,
        }
    }
}

/// A problem a language server found in the file.
#[derive(Clone, Debug, PartialEq)]
pub struct Diagnostic {
    pub range: Range<usize>,
    pub severity: Severity,
    pub message: String,
}

/// One way to complete the word at the cursor.
#[derive(Clone, Debug, PartialEq)]
pub struct Completion {
    /// What the menu shows.
    pub label: String,
    /// Shown dimmed beside the label: a type or a signature.
    pub detail: String,
    /// What is put into the file.
    pub insert_text: String,
    /// What the typed letters are matched against, in lowercase.
    pub filter_text: String,
    /// The server's ranking: completions sort by this, smallest first.
    pub sort_text: String,
    /// The item as the server sent it. The server is asked about it again
    /// when it is accepted, for edits that go with it such as an import.
    pub source: serde_json::Value,
}

/// The completions on offer while a word is being typed.
pub(super) struct CompletionMenu {
    /// Where the word being completed starts.
    anchor: usize,
    items: Vec<Completion>,
    /// Indices of the items that fit what has been typed, best first.
    fitting: Vec<usize>,
    selected: usize,
}

/// The completion menu as the window should draw it.
pub struct CompletionView {
    /// The window position of the menu's top left corner: just under the
    /// start of the word.
    pub origin: Point<Pixels>,
    /// Label and detail of the rows on show.
    pub rows: Vec<(SharedString, SharedString)>,
    /// Which of `rows` is selected.
    pub selected: usize,
}

/// Rows the completion menu shows at once.
const MENU_ROWS: usize = 8;
/// How long the pointer rests on a name before its documentation is asked for.
const HOVER_DELAY: std::time::Duration = std::time::Duration::from_millis(500);
/// How much of a hover text is shown.
const MAX_HOVER_LINES: usize = 24;

fn is_identifier_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

impl Editor {
    /// Replaces the problems shown in the text.
    pub fn set_diagnostics(&mut self, mut diagnostics: Vec<Diagnostic>, cx: &mut Context<Self>) {
        for diagnostic in &mut diagnostics {
            let end = diagnostic.range.end.min(self.buffer.len());
            let start = diagnostic.range.start.min(end);
            // A problem at a point still needs something to underline.
            let end = if start == end { self.buffer.next_boundary(end) } else { end };
            diagnostic.range = start..end;
        }
        diagnostics.sort_by_key(|diagnostic| (diagnostic.range.start, diagnostic.severity));
        self.diagnostics = diagnostics;
        cx.notify();
    }

    /// The most serious problem at the cursor, if it stands on one.
    pub fn diagnostic_at_cursor(&self) -> Option<&Diagnostic> {
        let cursor = self.cursor();
        self.diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.range.start <= cursor && cursor <= diagnostic.range.end)
            .min_by_key(|diagnostic| diagnostic.severity)
    }

    /// How many errors and how many warnings the file has.
    pub fn problem_counts(&self) -> (usize, usize) {
        let count = |severity| {
            self.diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.severity == severity)
                .count()
        };
        (count(Severity::Error), count(Severity::Warning))
    }

    /// F8 and Shift-F8: moves the cursor to the next problem, or the one
    /// before, wrapping around the file.
    pub fn go_to_problem(&mut self, forward: bool, cx: &mut Context<Self>) {
        let cursor = self.cursor();
        let starts = self.diagnostics.iter().map(|diagnostic| diagnostic.range.start);
        let target = if forward {
            starts.clone().find(|start| *start > cursor).or(starts.clone().next())
        } else {
            starts.clone().rev().find(|start| *start < cursor).or(starts.clone().next_back())
        };
        if let Some(target) = target {
            self.select_range(target..target, cx);
        }
    }

    /// Where the word the cursor is at the end of begins; completions
    /// replace the text from there to the cursor.
    pub fn completion_anchor(&self) -> usize {
        let cursor = self.cursor();
        let position = self.buffer.offset_to_position(cursor);
        let line = self.buffer.line(position.line);
        let word: usize = line[..position.column]
            .chars()
            .rev()
            .take_while(|ch| is_identifier_char(*ch))
            .map(char::len_utf8)
            .sum();
        cursor - word
    }

    /// Offers `items` for the word that starts at `anchor`. The offer is
    /// dropped if the cursor has left that word in the meantime.
    pub fn show_completions(&mut self, anchor: usize, items: Vec<Completion>, cx: &mut Context<Self>) {
        self.completions = Some(CompletionMenu {
            anchor,
            items,
            fitting: Vec::new(),
            selected: 0,
        });
        self.refit_completions();
        cx.notify();
    }

    /// Narrows the menu to what fits the word as typed so far, and closes it
    /// when nothing does or the cursor is no longer in that word.
    pub(super) fn refit_completions(&mut self) {
        let Some(mut menu) = self.completions.take() else {
            return;
        };
        let cursor = self.cursor();
        if !self.selected_range.is_empty() || menu.anchor > cursor || self.completion_anchor() != menu.anchor {
            return;
        }
        let typed = self.buffer.slice(menu.anchor..cursor).to_lowercase();
        // Every typed letter has to appear, in order; a completion that
        // starts with them comes before one that merely contains them.
        let fits = |candidate: &str| {
            let mut letters = typed.chars().peekable();
            for ch in candidate.chars() {
                if letters.peek() == Some(&ch) {
                    letters.next();
                }
            }
            letters.peek().is_none()
        };
        let mut fitting: Vec<usize> = (0..menu.items.len())
            .filter(|index| fits(&menu.items[*index].filter_text))
            .collect();
        fitting.sort_by(|a, b| {
            let key = |index: &usize| {
                let item = &menu.items[*index];
                (!item.filter_text.starts_with(&typed), &item.sort_text, &item.label)
            };
            key(a).cmp(&key(b))
        });
        // A menu whose only offer is what is already typed has nothing to add.
        let nothing_new = fitting.len() == 1 && menu.items[fitting[0]].insert_text.to_lowercase() == typed;
        if fitting.is_empty() || nothing_new {
            return;
        }
        menu.fitting = fitting;
        menu.selected = 0;
        self.completions = Some(menu);
    }

    pub(super) fn has_completions(&self) -> bool {
        self.completions.is_some()
    }

    pub(super) fn close_completions(&mut self, cx: &mut Context<Self>) {
        if self.completions.take().is_some() {
            cx.notify();
        }
    }

    pub(super) fn select_completion(&mut self, down: bool, cx: &mut Context<Self>) {
        if let Some(menu) = &mut self.completions {
            let count = menu.fitting.len();
            menu.selected = if down { (menu.selected + 1) % count } else { (menu.selected + count - 1) % count };
            cx.notify();
        }
    }

    /// Puts the selected completion in place of the word typed so far.
    pub(super) fn accept_completion(&mut self, cx: &mut Context<Self>) {
        let Some(menu) = self.completions.take() else {
            return;
        };
        let item = &menu.items[menu.fitting[menu.selected]];
        let cursor = self.cursor();
        self.buffer.break_undo_group();
        self.edit(menu.anchor..cursor, &item.insert_text, cx);
        self.buffer.break_undo_group();
        if !item.source.is_null() {
            cx.emit(EditorEvent::CompletionAccepted(item.source.clone()));
        }
    }

    /// Applies several edits at once, as one undo step. The ranges are in
    /// terms of the text as it is now and must not overlap. The cursor stays
    /// on the text it was on.
    pub fn apply_edits(&mut self, mut edits: Vec<(Range<usize>, String)>, cx: &mut Context<Self>) {
        edits.retain(|(range, text)| self.buffer.slice(range.clone()) != *text);
        edits.sort_by_key(|(range, _)| (range.start, range.end));
        let (Some(first), Some(last)) = (edits.first(), edits.last()) else {
            return;
        };
        // One replacement from the first edit to the last, with the text
        // between the edits carried over.
        let span = first.0.start..last.0.end;
        let mut text = String::new();
        let mut copied_to = span.start;
        let cursor = self.cursor();
        let mut new_cursor = cursor;
        for (range, replacement) in &edits {
            text.push_str(&self.buffer.slice(copied_to..range.start));
            if range.end <= cursor {
                new_cursor = new_cursor + replacement.len() - range.len();
            } else if range.start < cursor {
                // The cursor was inside what this edit replaces.
                new_cursor = span.start + text.len() + replacement.len().min(cursor - range.start);
            }
            text.push_str(replacement);
            copied_to = range.end;
        }
        self.buffer.break_undo_group();
        self.buffer.replace(span.clone(), &text);
        self.buffer.break_undo_group();
        self.rebase_highlights(&span, text.len());
        self.completions = None;
        self.hover = None;
        self.marked_range = None;
        self.goal_column = None;
        // Where the cursor was inside replaced text, the arithmetic above can
        // land in the middle of a character.
        let position = self.buffer.offset_to_position(new_cursor.min(self.buffer.len()));
        let line = self.buffer.line(position.line);
        let mut column = position.column.min(line.len());
        while !line.is_char_boundary(column) {
            column -= 1;
        }
        let new_cursor = self.buffer.line_start(position.line) + column;
        self.selected_range = new_cursor..new_cursor;
        self.selection_reversed = false;
        cx.notify();
    }

    /// Where a suggestion for the rest of the line could go: the cursor, if
    /// it stands alone at the end of a line of a file.
    pub fn suggestion_point(&self) -> Option<usize> {
        let cursor = self.cursor();
        let position = self.buffer.offset_to_position(cursor);
        let at_line_end = self.buffer.line(position.line)[position.column..].trim().is_empty();
        let free = self.selected_range.is_empty() && self.completions.is_none() && self.marked_range.is_none();
        (self.mode == Mode::Code && at_line_end && free).then_some(cursor)
    }

    /// Offers `text` as the rest of the line at `offset`, in dim letters
    /// that Tab makes real. Dropped if the cursor is no longer there.
    pub fn show_suggestion(&mut self, offset: usize, text: &str, cx: &mut Context<Self>) {
        if self.suggestion_point() == Some(offset) && !text.is_empty() {
            self.suggestion = Some((offset, text.replace('\t', "    ").into()));
            cx.notify();
        }
    }

    #[cfg(test)]
    pub fn suggestion_text(&self) -> Option<String> {
        self.suggestion.as_ref().map(|(_, text)| text.to_string())
    }

    /// Tab on a suggestion: puts it into the file. Returns `false` if there
    /// is none to take.
    pub(super) fn accept_suggestion(&mut self, cx: &mut Context<Self>) -> bool {
        let Some((offset, text)) = self.suggestion.take() else {
            return false;
        };
        if offset != self.cursor() {
            return false;
        }
        self.buffer.break_undo_group();
        self.edit(offset..offset, &text, cx);
        self.buffer.break_undo_group();
        true
    }

    pub(super) fn close_suggestion(&mut self, cx: &mut Context<Self>) -> bool {
        let was_shown = self.suggestion.take().is_some();
        if was_shown {
            cx.notify();
        }
        was_shown
    }

    /// The pointer moved over the editor with no button down: whatever
    /// documentation is showing goes away, and if the pointer now rests on a
    /// name, documentation for that is asked for.
    pub(super) fn pointer_moved(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        if self.mode != Mode::Code || self.buffer.language_name().is_none() {
            return;
        }
        if self.hover.take().is_some() {
            cx.notify();
        }
        self.hover_timer = None;
        let inside = self
            .layout
            .as_ref()
            .is_some_and(|layout| layout.bounds.contains(&position));
        if !inside {
            return;
        }
        self.hover_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(HOVER_DELAY).await;
            this.update(cx, |this, cx| {
                this.hover_timer = None;
                let offset = this.offset_for_point(position);
                let on_name = this
                    .buffer
                    .slice(offset..this.buffer.next_boundary(offset))
                    .chars()
                    .next()
                    .is_some_and(is_identifier_char);
                if on_name {
                    cx.emit(EditorEvent::HoverRequested(offset));
                }
            })
            .ok();
        }));
    }

    /// Shows documentation for the name at `offset`.
    pub fn show_hover(&mut self, offset: usize, text: &str, cx: &mut Context<Self>) {
        let mut lines: Vec<&str> = text.trim().lines().take(MAX_HOVER_LINES + 1).collect();
        if lines.is_empty() {
            return;
        }
        if lines.len() > MAX_HOVER_LINES {
            lines[MAX_HOVER_LINES] = "…";
        }
        // Tabs have no width of their own in the pop-up's text.
        let text = lines.join("\n").replace('\t', "    ");
        self.hover = Some((offset.min(self.buffer.len()), text.into()));
        cx.notify();
    }

    pub(super) fn close_hover(&mut self, cx: &mut Context<Self>) -> bool {
        self.hover_timer = None;
        let was_open = self.hover.take().is_some();
        if was_open {
            cx.notify();
        }
        was_open
    }

    /// The documentation pop-up: its text, and the window position just
    /// under the name it is about.
    pub fn hover_view(&self) -> Option<(Point<Pixels>, SharedString)> {
        let (offset, text) = self.hover.as_ref()?;
        Some((self.point_below(*offset)?, text.clone()))
    }

    /// The window position just under the character at `offset`, by where
    /// the last frame drew the text. `None` if that line is not on screen.
    fn point_below(&self, offset: usize) -> Option<Point<Pixels>> {
        let layout = self.layout.as_ref()?;
        let position = self.row_position(offset);
        let shaped = layout.lines.get(position.line.checked_sub(layout.first_line)?)?;
        let row = self.buffer.slice(self.rows().range(&self.buffer, position.line));
        let column = display::to_display_column(&row, position.column);
        Some(point(
            layout.text_origin.x + shaped.x_for_index(column),
            layout.text_origin.y + layout.line_height * (position.line + 1) as f32,
        ))
    }

    /// Keeps the menu in step with a character that was just typed, or asks
    /// for completions if there is no menu yet.
    pub(super) fn completions_after_typing(&mut self, typed: &str, menu: Option<CompletionMenu>, cx: &mut Context<Self>) {
        if self.mode != Mode::Code || self.buffer.language_name().is_none() {
            return;
        }
        let in_word = !typed.is_empty() && typed.chars().all(is_identifier_char);
        // A member access, as in `value.` or `module::`, is worth asking about
        // before any letter of the member is typed.
        let cursor = self.cursor();
        let before = self.buffer.slice(cursor.saturating_sub(2).min(cursor)..cursor);
        let after_access = typed == "." || (typed == ":" && before.ends_with("::"));
        if in_word && menu.is_some() {
            self.completions = menu;
            self.refit_completions();
            // What the server sent may not cover the longer word.
            if self.completions.is_none() {
                cx.emit(EditorEvent::CompletionRequested);
            }
        } else if in_word || after_access {
            cx.emit(EditorEvent::CompletionRequested);
        }
    }

    #[cfg(test)]
    pub fn has_completion_menu(&self) -> bool {
        self.completions.is_some()
    }

    #[cfg(test)]
    pub fn has_hover(&self) -> bool {
        self.hover.is_some()
    }

    /// The labels on offer, best first.
    #[cfg(test)]
    pub fn completion_labels(&self) -> Vec<String> {
        let Some(menu) = &self.completions else {
            return Vec::new();
        };
        menu.fitting.iter().map(|index| menu.items[*index].label.clone()).collect()
    }

    #[cfg(test)]
    pub fn accept_completion_for_test(&mut self, cx: &mut Context<Self>) {
        self.accept_completion(cx);
    }

    /// The completion menu, placed by where the last frame drew the text.
    pub fn completion_view(&self) -> Option<CompletionView> {
        let menu = self.completions.as_ref()?;
        let origin = self.point_below(menu.anchor)?;
        // The rows on show slide so that the selected one is among them.
        let first = (menu.selected + 1).saturating_sub(MENU_ROWS);
        let rows = menu.fitting[first..]
            .iter()
            .take(MENU_ROWS)
            .map(|index| {
                let item = &menu.items[*index];
                (item.label.clone().into(), item.detail.clone().into())
            })
            .collect();
        Some(CompletionView {
            origin,
            rows,
            selected: menu.selected - first,
        })
    }
}

#[cfg(test)]
mod tests {
    use gpui::{TestAppContext, VisualTestContext};

    use super::*;

    fn completion(label: &str, sort_text: &str) -> Completion {
        Completion {
            label: label.to_string(),
            detail: String::new(),
            insert_text: label.to_string(),
            filter_text: label.to_lowercase(),
            sort_text: sort_text.to_string(),
            source: serde_json::Value::Null,
        }
    }

    fn labels(editor: &Editor) -> Vec<String> {
        let Some(menu) = &editor.completions else {
            return Vec::new();
        };
        menu.fitting.iter().map(|index| menu.items[*index].label.clone()).collect()
    }

    #[gpui::test]
    fn the_menu_narrows_as_the_word_is_typed_and_tab_accepts(cx: &mut TestAppContext) {
        cx.update(bind_keys);
        let mut buffer = Buffer::new_file(Path::new("a.rs"));
        buffer.replace(0..0, "let v = value.p");
        let window = cx.add_window(|window, cx| {
            let mut editor = Editor::new(buffer, cx);
            editor.selected_range = 15..15;
            window.focus(&editor.focus_handle);
            editor
        });
        let editor = window.root(cx).unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let type_text = |text: &str, cx: &mut VisualTestContext| {
            for ch in text.chars() {
                window
                    .update(cx, |editor, window, cx| {
                        editor.replace_text_in_range(None, &ch.to_string(), window, cx)
                    })
                    .unwrap();
            }
        };

        editor.update(&mut cx, |editor, cx| {
            assert_eq!(editor.completion_anchor(), 14);
            let items = vec![completion("push", "b"), completion("pop", "a"), completion("len", "c"), completion("extend_part", "d")];
            editor.show_completions(14, items, cx);
            // Those that start with what is typed come first, in the server's order.
            assert_eq!(labels(editor), ["pop", "push", "extend_part"]);
        });
        cx.run_until_parked();
        let view = editor.read_with(&cx, |editor, _| editor.completion_view().map(|view| (view.rows.len(), view.selected)));
        assert_eq!(view, Some((3, 0)));

        type_text("u", &mut cx);
        editor.read_with(&cx, |editor, _| assert_eq!(labels(editor), ["push"]));
        // Deleting a letter widens the choice again; the arrows move through it.
        cx.simulate_keystrokes("backspace down");
        editor.read_with(&cx, |editor, _| {
            assert_eq!(labels(editor), ["pop", "push", "extend_part"]);
            assert_eq!(editor.completions.as_ref().unwrap().selected, 1);
        });
        cx.simulate_keystrokes("tab");
        editor.read_with(&cx, |editor, _| {
            assert_eq!(editor.text(), "let v = value.push");
            assert!(editor.completions.is_none());
        });
        // Accepting is one step to undo.
        cx.simulate_keystrokes("cmd-z");
        editor.read_with(&cx, |editor, _| assert_eq!(editor.text(), "let v = value.p"));

        // Escape closes the menu and nothing else; moving away closes it too.
        editor.update(&mut cx, |editor, cx| editor.show_completions(14, vec![completion("pop", "a")], cx));
        cx.simulate_keystrokes("escape");
        editor.update(&mut cx, |editor, cx| {
            assert!(editor.completions.is_none());
            editor.show_completions(14, vec![completion("pop", "a")], cx);
        });
        cx.simulate_keystrokes("left");
        editor.read_with(&cx, |editor, _| assert!(editor.completions.is_none()));
        // An offer for a word the cursor has left is not shown at all.
        editor.update(&mut cx, |editor, cx| {
            editor.show_completions(8, vec![completion("value", "a")], cx);
            assert!(editor.completions.is_none());
        });
    }

    #[gpui::test]
    fn several_edits_land_as_one_step_and_the_cursor_keeps_its_place(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, cx| Editor::new(Buffer::from_text("fn  main( ) {\n  let x=1;\n}\n"), cx));
        let editor = window.root(cx).unwrap();
        editor.update(cx, |editor, cx| {
            // The cursor is on the "x" of the second line.
            editor.go_to(2, 7, cx);
            editor.apply_edits(
                vec![
                    (21..22, " = ".to_string()),
                    (2..3, String::new()),
                    (9..10, String::new()),
                    (14..16, "    ".to_string()),
                    // An edit that changes nothing is no edit.
                    (0..2, "fn".to_string()),
                ],
                cx,
            );
            assert_eq!(editor.text(), "fn main() {\n    let x = 1;\n}\n");
            assert_eq!(editor.cursor_line_and_column(), (2, 9));
            assert_eq!(&editor.text()[editor.cursor()..editor.cursor() + 1], "x");
            // One undo takes all of it back.
            editor.undo(cx);
            assert_eq!(editor.text(), "fn  main( ) {\n  let x=1;\n}\n");
            editor.apply_edits(Vec::new(), cx);
            assert_eq!(editor.text(), "fn  main( ) {\n  let x=1;\n}\n");
        });
    }

    #[gpui::test]
    fn documentation_shows_under_the_name_and_goes_when_the_cursor_moves(cx: &mut TestAppContext) {
        cx.update(bind_keys);
        let mut buffer = Buffer::new_file(Path::new("a.rs"));
        buffer.replace(0..0, "fn main() {\n    helper();\n}\n");
        let window = cx.add_window(|window, cx| {
            let editor = Editor::new(buffer, cx);
            window.focus(&editor.focus_handle);
            editor
        });
        let editor = window.root(cx).unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        editor.update(&mut cx, |editor, cx| {
            assert!(editor.hover_view().is_none());
            editor.show_hover(16, "fn helper()\n\tDoes the work.\n", cx);
            let (_, text) = editor.hover_view().unwrap();
            assert_eq!(text, "fn helper()\n    Does the work.");
            // Nothing to show is not shown.
            editor.show_hover(16, "  \n", cx);
            assert!(editor.hover_view().is_some());
        });
        cx.simulate_keystrokes("right");
        editor.read_with(&cx, |editor, _| assert!(editor.hover_view().is_none()));

        // A long text is cut off.
        editor.update(&mut cx, |editor, cx| {
            editor.show_hover(16, &"line\n".repeat(100), cx);
            let (_, text) = editor.hover_view().unwrap();
            assert_eq!(text.lines().count(), MAX_HOVER_LINES + 1);
            assert!(text.ends_with("…"));
        });
        // Escape closes it without doing anything else.
        cx.simulate_keystrokes("escape");
        editor.read_with(&cx, |editor, _| assert!(editor.hover_view().is_none()));

        // The pointer resting on a name asks for its documentation.
        let asked = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        cx.update(|_, cx| {
            let asked = asked.clone();
            cx.subscribe(&editor, move |_, event, _| {
                if let EditorEvent::HoverRequested(offset) = event {
                    asked.borrow_mut().push(*offset);
                }
            })
            .detach();
        });
        let over_helper = editor.read_with(&cx, |editor, _| {
            let below = editor.point_below(18).unwrap();
            point(below.x, below.y - px(5.))
        });
        cx.simulate_mouse_move(over_helper, None, gpui::Modifiers::default());
        cx.executor().advance_clock(HOVER_DELAY * 2);
        cx.run_until_parked();
        assert_eq!(asked.borrow().len(), 1);
        assert!((16..22).contains(&asked.borrow()[0]), "{:?}", asked.borrow());
    }

    #[gpui::test]
    fn problems_are_kept_in_place_and_can_be_stepped_through(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, cx| Editor::new(Buffer::from_text("let a = b;\nlet c = d;\n"), cx));
        let editor = window.root(cx).unwrap();
        editor.update(cx, |editor, cx| {
            let problem = |range: Range<usize>, severity, message: &str| Diagnostic {
                range,
                severity,
                message: message.to_string(),
            };
            editor.set_diagnostics(
                vec![
                    problem(19..20, Severity::Warning, "unused"),
                    problem(8..9, Severity::Error, "unknown name"),
                    problem(8..8, Severity::Info, "hint"),
                ],
                cx,
            );
            assert_eq!(editor.problem_counts(), (1, 1));
            // The most serious problem under the cursor is the one reported.
            editor.go_to_problem(true, cx);
            assert_eq!(editor.cursor(), 8);
            assert_eq!(editor.diagnostic_at_cursor().unwrap().message, "unknown name");
            editor.go_to_problem(true, cx);
            assert_eq!(editor.diagnostic_at_cursor().unwrap().message, "unused");
            editor.go_to_problem(true, cx);
            assert_eq!(editor.cursor(), 8);
            editor.go_to_problem(false, cx);
            assert_eq!(editor.cursor(), 19);

            // Text typed above moves the problems along with their code.
            editor.replace(0..0, "// note\n", cx);
            let ranges: Vec<Range<usize>> = editor.diagnostics.iter().map(|d| d.range.clone()).collect();
            assert_eq!(ranges, [16..17, 16..17, 27..28]);
        });
        // The underlines are drawn without trouble.
        cx.run_until_parked();
    }
}
