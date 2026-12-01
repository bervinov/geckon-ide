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
        let text = menu.items[menu.fitting[menu.selected]].insert_text.clone();
        let cursor = self.cursor();
        self.buffer.break_undo_group();
        self.edit(menu.anchor..cursor, &text, cx);
        self.buffer.break_undo_group();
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
        let layout = self.layout.as_ref()?;
        let position = self.buffer.offset_to_position(menu.anchor);
        let shaped = layout.lines.get(position.line.checked_sub(layout.first_line)?)?;
        let column = display::to_display_column(&self.buffer.line(position.line), position.column);
        let origin = point(
            layout.text_origin.x + shaped.x_for_index(column),
            layout.text_origin.y + layout.line_height * (position.line + 1) as f32,
        );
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
