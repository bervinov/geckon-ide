//! Editing commands beyond typing and moving: bracket pairs, smart line
//! breaks, comments, and whole-line operations.

use super::*;

/// Brackets that are closed as soon as they are opened.
const PAIRS: [(char, char); 3] = [('(', ')'), ('[', ']'), ('{', '}')];
const QUOTES: [char; 3] = ['"', '\'', '`'];
/// Characters before which an opening bracket or quote gets its partner. In
/// front of anything else the user is most likely wrapping existing text.
const BEFORE_WHICH_TO_CLOSE: &str = ")]}>,;:";

impl Editor {
    /// The first and last line the selection touches. A selection that ends
    /// at the very start of a line does not take that line in.
    fn selected_lines(&self) -> (usize, usize) {
        let first = self.buffer.offset_to_position(self.selected_range.start).line;
        let end = self.buffer.offset_to_position(self.selected_range.end);
        let last = if end.column == 0 && end.line > first { end.line - 1 } else { end.line };
        (first, last)
    }

    /// Replaces `range` with `text` as one undo step, leaving the selection
    /// for the caller to place.
    fn replace_span(&mut self, range: Range<usize>, text: &str, cx: &mut Context<Self>) {
        self.buffer.break_undo_group();
        self.buffer.replace(range.clone(), text);
        self.buffer.break_undo_group();
        self.rebase_highlights(&range, text.len());
        self.auto_closers.clear();
        self.marked_range = None;
        self.goal_column = None;
        self.autoscroll = true;
        cx.notify();
    }

    /// Rewrites the selected lines as one undo step. A selection stays over
    /// the same lines; a lone cursor stays on the text it was on.
    fn rewrite_lines(&mut self, cx: &mut Context<Self>, rewrite: impl FnOnce(&mut Vec<String>)) {
        let (first, last) = self.selected_lines();
        let old: Vec<String> = (first..=last).map(|line| self.buffer.line(line)).collect();
        let mut lines = old.clone();
        rewrite(&mut lines);
        if lines == old {
            return;
        }
        let span = self.buffer.line_start(first)..self.buffer.line_end(last);
        let cursor = self.buffer.offset_to_position(self.cursor());
        let was_cursor = self.selected_range.is_empty();
        let text = lines.join("\n");
        self.replace_span(span.clone(), &text, cx);
        if was_cursor {
            // What was added or removed sits before the cursor, in the indentation.
            let grown = lines[0].len() as isize - old[0].len() as isize;
            let mut column = (cursor.column as isize + grown).clamp(0, lines[0].len() as isize) as usize;
            while !lines[0].is_char_boundary(column) {
                column -= 1;
            }
            self.selected_range = span.start + column..span.start + column;
        } else {
            self.selected_range = span.start..span.start + text.len();
            self.selection_reversed = false;
        }
    }

    /// Cmd-/: comments the selected lines out, or back in if they all are.
    pub(super) fn toggle_comment(&mut self, cx: &mut Context<Self>) {
        let Some(prefix) = self.buffer.line_comment() else {
            return;
        };
        fn indent_of(line: &str) -> usize {
            line.len() - line.trim_start().len()
        }
        self.rewrite_lines(cx, |lines| {
            // Blank lines are left alone and do not decide anything.
            let mut code: Vec<&mut String> =
                lines.iter_mut().filter(|line| !line.trim().is_empty()).collect();
            if code.iter().all(|line| line.trim_start().starts_with(prefix)) {
                for line in code {
                    let start = indent_of(line);
                    let mut end = start + prefix.len();
                    if line[end..].starts_with(' ') {
                        end += 1;
                    }
                    line.replace_range(start..end, "");
                }
            } else {
                // The markers line up at the shallowest indentation.
                let column = code.iter().map(|line| indent_of(line)).min().unwrap_or(0);
                for line in &mut code {
                    line.insert_str(column, &format!("{prefix} "));
                }
            }
        });
    }

    /// Tab with several lines selected: moves them all one level in.
    pub(super) fn indent_lines(&mut self, cx: &mut Context<Self>) {
        self.rewrite_lines(cx, |lines| {
            for line in lines.iter_mut().filter(|line| !line.trim().is_empty()) {
                line.insert_str(0, &" ".repeat(display::TAB_SIZE));
            }
        });
    }

    /// Shift-Tab: moves the selected lines one level out.
    pub(super) fn outdent(&mut self, cx: &mut Context<Self>) {
        if self.mode != Mode::Code {
            return;
        }
        self.rewrite_lines(cx, |lines| {
            for line in lines {
                let remove = if line.starts_with('\t') {
                    1
                } else {
                    let spaces = line.len() - line.trim_start_matches(' ').len();
                    spaces.min(display::TAB_SIZE)
                };
                line.replace_range(..remove, "");
            }
        });
    }

    /// Whether Tab should indent lines instead of inserting spaces.
    pub(super) fn selection_spans_lines(&self) -> bool {
        let (first, last) = self.selected_lines();
        first != last
    }

    /// Alt-Up and Alt-Down: swaps the selected lines with the line next to them.
    pub(super) fn move_lines(&mut self, down: bool, cx: &mut Context<Self>) {
        let (first, last) = self.selected_lines();
        if (!down && first == 0) || (down && last + 1 >= self.buffer.line_count()) {
            return;
        }
        let buffer = &self.buffer;
        let block = buffer.slice(buffer.line_start(first)..buffer.line_end(last));
        // The neighbour, and the line break between it and the block.
        let other = if down { last + 1 } else { first - 1 };
        let neighbour = buffer.slice(buffer.line_start(other)..buffer.line_end(other));
        let upper = if down { last } else { other };
        let line_break = buffer.slice(buffer.line_end(upper)..buffer.line_start(upper + 1));
        let (span, text) = if down {
            let span = buffer.line_start(first)..buffer.line_end(other);
            (span, format!("{neighbour}{line_break}{block}"))
        } else {
            let span = buffer.line_start(other)..buffer.line_end(last);
            (span, format!("{block}{line_break}{neighbour}"))
        };
        let moved = neighbour.len() + line_break.len();
        let selection = self.selected_range.clone();
        self.replace_span(span, &text, cx);
        self.selected_range = if down {
            selection.start + moved..selection.end + moved
        } else {
            selection.start - moved..selection.end - moved
        };
    }

    /// Cmd-Shift-D: repeats the selected lines below themselves.
    pub(super) fn duplicate_lines(&mut self, cx: &mut Context<Self>) {
        let (first, last) = self.selected_lines();
        let end = self.buffer.line_end(last);
        let block = self.buffer.slice(self.buffer.line_start(first)..end);
        let selection = self.selected_range.clone();
        self.replace_span(end..end, &format!("\n{block}"), cx);
        // The cursor follows into the copy, ready for the next change.
        let moved = block.len() + 1;
        self.selected_range = selection.start + moved..selection.end + moved;
    }

    /// Cmd-Shift-K: removes the selected lines.
    pub(super) fn delete_lines(&mut self, cx: &mut Context<Self>) {
        let (first, last) = self.selected_lines();
        let buffer = &self.buffer;
        let range = if last + 1 < buffer.line_count() {
            buffer.line_start(first)..buffer.line_start(last + 1)
        } else if first > 0 {
            // The last lines go together with the line break before them.
            buffer.line_end(first - 1)..buffer.line_end(last)
        } else {
            0..buffer.len()
        };
        self.replace_span(range.clone(), "", cx);
        // The cursor lands at the start of the line now in their place.
        let line = self.buffer.offset_to_position(range.start).line;
        let start = self.buffer.line_start(line);
        self.selected_range = start..start;
    }

    /// Page Up and Page Down: moves the cursor by a screenful.
    pub(super) fn page(&mut self, down: bool, select: bool, cx: &mut Context<Self>) {
        let rows = self
            .layout
            .as_ref()
            .map_or(20, |layout| layout.lines.len().saturating_sub(2))
            .max(1);
        let position = self.buffer.offset_to_position(self.cursor());
        let goal = self.goal_column.unwrap_or_else(|| {
            display::to_visual_column(&self.buffer.line(position.line), position.column)
        });
        let line = if down {
            (position.line + rows).min(self.buffer.line_count() - 1)
        } else {
            position.line.saturating_sub(rows)
        };
        let column = display::from_visual_column(&self.buffer.line(line), goal);
        let target = self.buffer.line_start(line) + column;
        if select {
            self.select_to(target, cx);
        } else {
            self.move_to(target, cx);
        }
        self.goal_column = Some(goal);
    }

    /// Cmd-Backspace: deletes from the cursor back to the start of the line.
    pub(super) fn delete_to_line_start(&mut self, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            return self.backspace(cx);
        }
        let cursor = self.cursor();
        let line = self.buffer.offset_to_position(cursor).line;
        let start = self.buffer.line_start(line);
        if start == cursor {
            return self.backspace(cx);
        }
        self.edit(start..cursor, "", cx);
    }

    /// Alt-Delete: deletes to the end of the word after the cursor.
    pub(super) fn delete_word_right(&mut self, cx: &mut Context<Self>) {
        let range = if self.selected_range.is_empty() {
            self.cursor()..self.buffer.next_word_end(self.cursor())
        } else {
            self.selected_range.clone()
        };
        self.edit(range, "", cx);
    }

    fn char_after(&self, offset: usize) -> Option<char> {
        let end = self.buffer.next_boundary(offset);
        self.buffer.slice(offset..end).chars().next()
    }

    fn char_before(&self, offset: usize) -> Option<char> {
        let start = self.buffer.previous_boundary(offset);
        self.buffer.slice(start..offset).chars().last()
    }

    /// Whether quotes are paired here: only in code, and not the apostrophe
    /// in Rust, where it mostly starts a lifetime.
    fn pairs_quote(&self, quote: char) -> bool {
        match self.buffer.language_name() {
            None => false,
            Some("Rust") => quote != '\'',
            Some(_) => true,
        }
    }

    /// Handles a typed bracket or quote. Returns `false` if the character
    /// should simply be inserted.
    pub(super) fn type_paired(&mut self, typed: char, cx: &mut Context<Self>) -> bool {
        if self.mode != Mode::Code {
            return false;
        }
        let selection = self.selected_range.clone();
        let next = self.char_after(selection.end);
        let is_quote = QUOTES.contains(&typed) && self.pairs_quote(typed);
        let closer = PAIRS
            .iter()
            .find(|(open, _)| *open == typed)
            .map(|(_, close)| *close)
            .or(is_quote.then_some(typed));

        // Typing the closer the editor already put there just steps over it.
        let stands_ready = self
            .auto_closers
            .iter()
            .position(|closer| closer.start == selection.end);
        if let (true, Some(index), true) = (selection.is_empty(), stands_ready, next == Some(typed)) {
            self.auto_closers.remove(index);
            let after = selection.end + typed.len_utf8();
            self.selected_range = after..after;
            self.autoscroll = true;
            cx.notify();
            return true;
        }
        let Some(closer) = closer else {
            return false;
        };
        if !selection.is_empty() {
            // Wrap the selection and keep it selected inside the pair.
            let inner = self.buffer.slice(selection.clone());
            self.replace_span(selection.clone(), &format!("{typed}{inner}{closer}"), cx);
            let start = selection.start + typed.len_utf8();
            self.selected_range = start..start + inner.len();
            return true;
        }
        let has_room = next.is_none_or(|next| next.is_whitespace() || BEFORE_WHICH_TO_CLOSE.contains(next));
        // A quote right after a word or another quote is closing something,
        // or is an apostrophe.
        let opens = !is_quote
            || !self
                .char_before(selection.start)
                .is_some_and(|before| before.is_alphanumeric() || before == '_' || QUOTES.contains(&before));
        if !has_room || !opens {
            return false;
        }
        self.edit(selection.clone(), &format!("{typed}{closer}"), cx);
        let between = selection.start + typed.len_utf8();
        self.selected_range = between..between;
        self.auto_closers.push(between..between + closer.len_utf8());
        true
    }

    /// Backspace between a bracket and the closer the editor added for it
    /// removes both. Returns `false` if there is no such pair at the cursor.
    pub(super) fn backspace_pair(&mut self, cx: &mut Context<Self>) -> bool {
        let cursor = self.cursor();
        let Some(index) = self
            .auto_closers
            .iter()
            .position(|closer| closer.start == cursor)
        else {
            return false;
        };
        if !self.selected_range.is_empty() {
            return false;
        }
        let closer = self.auto_closers.remove(index);
        let opener = self.buffer.previous_boundary(cursor);
        self.edit(opener..closer.end, "", cx);
        true
    }

    /// A line break in code: keeps the indentation, adds a level after an
    /// opening bracket, and puts a closing bracket on a line of its own.
    pub(super) fn newline_in_code(&mut self, cx: &mut Context<Self>) {
        let cursor = self.selected_range.start;
        let position = self.buffer.offset_to_position(cursor);
        let line = self.buffer.line(position.line);
        let before = &line[..position.column];
        let indent: String = before
            .chars()
            .take_while(|ch| *ch == ' ' || *ch == '\t')
            .collect();
        let opener = before.trim_end().chars().last();
        let opens_block = self.selected_range.is_empty()
            && (PAIRS.iter().any(|(open, _)| Some(*open) == opener)
                || (opener == Some(':') && self.buffer.language_name() == Some("Python")));
        if !opens_block {
            self.insert(&format!("\n{indent}"), cx);
            return;
        }
        let level = if indent.contains('\t') { "\t".to_string() } else { " ".repeat(display::TAB_SIZE) };
        let after = line[position.column..].trim_start().chars().next();
        let closes_here = PAIRS
            .iter()
            .any(|(open, close)| Some(*open) == opener && Some(*close) == after);
        if closes_here {
            self.insert(&format!("\n{indent}{level}\n{indent}"), cx);
            let inside = cursor + 1 + indent.len() + level.len();
            self.selected_range = inside..inside;
        } else {
            self.insert(&format!("\n{indent}{level}"), cx);
        }
    }

    /// A double click selects the word under it, a triple click the line.
    pub(super) fn select_by_click(&mut self, offset: usize, clicks: usize, cx: &mut Context<Self>) {
        let range = if clicks == 2 {
            self.buffer.word_range(offset)
        } else {
            let line = self.buffer.offset_to_position(offset).line;
            let end = if line + 1 < self.buffer.line_count() {
                self.buffer.line_start(line + 1)
            } else {
                self.buffer.len()
            };
            self.buffer.line_start(line)..end
        };
        self.selected_range = range;
        self.selection_reversed = false;
        self.goal_column = None;
        self.buffer.break_undo_group();
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use gpui::{TestAppContext, VisualTestContext, WindowHandle};

    use super::*;

    struct Fixture<'a> {
        window: WindowHandle<Editor>,
        cx: VisualTestContext,
        _app: std::marker::PhantomData<&'a ()>,
    }

    impl Fixture<'_> {
        /// An editor on `text` in a file named `name`, with the cursor where
        /// `text` has a `|`.
        fn new(name: &str, text: &str, cx: &mut TestAppContext) -> Self {
            cx.update(bind_keys);
            let cursor = text.find('|').expect("mark the cursor with |");
            let mut buffer = Buffer::new_file(Path::new(name));
            buffer.replace(0..0, &text.replace('|', ""));
            let window = cx.add_window(|window, cx| {
                let mut editor = Editor::new(buffer, cx);
                editor.selected_range = cursor..cursor;
                window.focus(&editor.focus_handle);
                editor
            });
            let cx = VisualTestContext::from_window(window.into(), cx);
            Self {
                window,
                cx,
                _app: std::marker::PhantomData,
            }
        }

        /// Types `text` one character at a time, as the keyboard would.
        fn type_text(&mut self, text: &str) {
            for ch in text.chars() {
                self.window
                    .update(&mut self.cx, |editor, window, cx| {
                        editor.replace_text_in_range(None, &ch.to_string(), window, cx);
                    })
                    .unwrap();
            }
        }

        fn keys(&mut self, keystrokes: &str) {
            self.cx.simulate_keystrokes(keystrokes);
        }

        fn select(&mut self, range: Range<usize>) {
            self.window
                .update(&mut self.cx, |editor, _, _| editor.selected_range = range)
                .unwrap();
        }

        /// The text, with `|` at the cursor or `[` and `]` around the selection.
        fn text(&mut self) -> String {
            self.window
                .update(&mut self.cx, |editor, _, _| {
                    let mut text = editor.buffer.text();
                    let range = editor.selected_range.clone();
                    if range.is_empty() {
                        text.insert(range.start, '|');
                    } else {
                        text.insert(range.end, ']');
                        text.insert(range.start, '[');
                    }
                    text
                })
                .unwrap()
        }
    }

    #[gpui::test]
    fn brackets_and_quotes_come_in_pairs(cx: &mut TestAppContext) {
        let mut editor = Fixture::new("a.py", "x = |", cx);
        editor.type_text("f(");
        assert_eq!(editor.text(), "x = f(|)");
        // Typing the closer steps over the one that is there.
        editor.type_text("a)");
        assert_eq!(editor.text(), "x = f(a)|");
        editor.type_text(" + [");
        assert_eq!(editor.text(), "x = f(a) + [|]");
        // Backspace takes an untouched pair away whole.
        editor.keys("backspace");
        assert_eq!(editor.text(), "x = f(a) + |");
        editor.type_text("\"hi");
        assert_eq!(editor.text(), "x = f(a) + \"hi|\"");
        editor.type_text("\"");
        assert_eq!(editor.text(), "x = f(a) + \"hi\"|");

        // In front of text a bracket stands alone, and an apostrophe after a
        // letter is just an apostrophe.
        let mut editor = Fixture::new("a.py", "|name", cx);
        editor.type_text("(");
        assert_eq!(editor.text(), "(|name");
        let mut editor = Fixture::new("a.py", "# don|", cx);
        editor.type_text("'t");
        assert_eq!(editor.text(), "# don't|");
        // A closer that was typed by hand is not skipped.
        let mut editor = Fixture::new("a.py", "f(g(x|)", cx);
        editor.type_text(")");
        assert_eq!(editor.text(), "f(g(x)|)");

        // A selection is wrapped rather than replaced.
        let mut editor = Fixture::new("a.py", "|value", cx);
        editor.select(0..5);
        editor.type_text("(");
        assert_eq!(editor.text(), "([value])");

        // Plain text gets no quote pairs, and Rust no apostrophe pairs.
        let mut editor = Fixture::new("notes.txt", "say |", cx);
        editor.type_text("\"");
        assert_eq!(editor.text(), "say \"|");
        let mut editor = Fixture::new("a.rs", "fn f<|", cx);
        editor.type_text("'");
        assert_eq!(editor.text(), "fn f<'|");
    }

    #[gpui::test]
    fn a_line_break_after_a_bracket_indents(cx: &mut TestAppContext) {
        let mut editor = Fixture::new("a.rs", "fn main() {|}", cx);
        editor.keys("enter");
        assert_eq!(editor.text(), "fn main() {\n    |\n}");
        editor.type_text("let v = vec![");
        editor.keys("enter");
        assert_eq!(editor.text(), "fn main() {\n    let v = vec![\n        |\n    ]\n}");

        let mut editor = Fixture::new("a.py", "def f():|", cx);
        editor.keys("enter");
        assert_eq!(editor.text(), "def f():\n    |");
        editor.type_text("x");
        editor.keys("enter");
        assert_eq!(editor.text(), "def f():\n    x\n    |");
        // In a language without blocks after a colon, nothing is added.
        let mut editor = Fixture::new("a.rs", "let x:|", cx);
        editor.keys("enter");
        assert_eq!(editor.text(), "let x:\n|");
    }

    #[gpui::test]
    fn lines_are_commented_out_and_back_in(cx: &mut TestAppContext) {
        let mut editor = Fixture::new("a.rs", "fn f() {\n    let a = 1;|\n\n        let b = 2;\n}", cx);
        editor.keys("cmd-/");
        assert_eq!(editor.text(), "fn f() {\n    // let a = 1;|\n\n        let b = 2;\n}");
        editor.keys("cmd-/");
        assert_eq!(editor.text(), "fn f() {\n    let a = 1;|\n\n        let b = 2;\n}");

        // Several lines: the markers line up, and blank lines stay blank.
        editor.select(9..43);
        editor.keys("cmd-/");
        assert_eq!(
            editor.text(),
            "fn f() {\n[    // let a = 1;\n\n    //     let b = 2;]\n}"
        );
        editor.keys("cmd-/");
        assert_eq!(editor.text(), "fn f() {\n[    let a = 1;\n\n        let b = 2;]\n}");

        let mut editor = Fixture::new("a.py", "x = 1|", cx);
        editor.keys("cmd-/");
        assert_eq!(editor.text(), "# x = 1|");
        // A language with no line comments is left alone.
        let mut editor = Fixture::new("a.html", "<p>|</p>", cx);
        editor.keys("cmd-/");
        assert_eq!(editor.text(), "<p>|</p>");
    }

    #[gpui::test]
    fn whole_lines_are_indented_moved_copied_and_deleted(cx: &mut TestAppContext) {
        let mut editor = Fixture::new("a.txt", "|one\ntwo\nthree", cx);
        editor.select(1..6);
        editor.keys("tab");
        assert_eq!(editor.text(), "[    one\n    two]\nthree");
        editor.keys("shift-tab");
        assert_eq!(editor.text(), "[one\ntwo]\nthree");

        editor.select(1..1);
        editor.keys("alt-down");
        assert_eq!(editor.text(), "two\no|ne\nthree");
        editor.keys("alt-down alt-down");
        assert_eq!(editor.text(), "two\nthree\no|ne");
        editor.keys("alt-up alt-up alt-up");
        assert_eq!(editor.text(), "o|ne\ntwo\nthree");

        editor.keys("cmd-shift-d");
        assert_eq!(editor.text(), "one\no|ne\ntwo\nthree");
        editor.keys("cmd-shift-k");
        assert_eq!(editor.text(), "one\n|two\nthree");
        editor.keys("cmd-down cmd-shift-k");
        assert_eq!(editor.text(), "one\n|two");
        // Each of these is one step to undo.
        editor.keys("cmd-z cmd-z");
        assert_eq!(editor.text(), "one\none\n|two\nthree");
    }

    #[gpui::test]
    fn a_double_click_takes_a_word_and_a_triple_click_a_line(cx: &mut TestAppContext) {
        let mut editor = Fixture::new("a.rs", "|let total_sum = a+b;\nnext", cx);
        let mut click = |offset: usize, clicks: usize| {
            editor
                .window
                .update(&mut editor.cx, |editor, _, cx| editor.select_by_click(offset, clicks, cx))
                .unwrap();
            editor.text()
        };
        assert_eq!(click(6, 2), "let [total_sum] = a+b;\nnext");
        assert_eq!(click(17, 2), "let total_sum = a[+]b;\nnext");
        assert_eq!(click(3, 2), "let[ ]total_sum = a+b;\nnext");
        assert_eq!(click(6, 3), "[let total_sum = a+b;\n]next");
        assert_eq!(click(23, 3), "let total_sum = a+b;\n[next]");
    }

    #[gpui::test]
    fn deleting_reaches_back_to_the_line_start_or_on_to_the_word_end(cx: &mut TestAppContext) {
        let mut editor = Fixture::new("a.txt", "one\n  two thr|ee four", cx);
        editor.keys("alt-delete");
        assert_eq!(editor.text(), "one\n  two thr| four");
        editor.keys("cmd-backspace");
        assert_eq!(editor.text(), "one\n| four");
        // At the start of a line it joins the line above, as Backspace does.
        editor.keys("cmd-backspace");
        assert_eq!(editor.text(), "one| four");
    }
}
