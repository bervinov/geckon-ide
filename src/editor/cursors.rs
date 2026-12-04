//! Several cursors: a main one, which the rest of the editor knows as the
//! selection, and others beside it. A key pressed with several cursors is
//! that key pressed at each of them in turn, and one step to undo.

use super::*;

/// A cursor with what it has selected.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Selection {
    pub range: Range<usize>,
    /// The cursor is at the start of the range.
    pub reversed: bool,
    /// The visual column the cursor keeps while it moves up and down.
    pub goal_column: Option<usize>,
}

impl Selection {
    pub fn at(range: Range<usize>) -> Self {
        Self {
            range,
            reversed: false,
            goal_column: None,
        }
    }

    pub fn cursor(&self) -> usize {
        if self.reversed { self.range.start } else { self.range.end }
    }
}

/// How a command goes about several cursors.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Each {
    /// The cursors move, or the text changes at each of them.
    Cursor,
    /// Text is typed at each: with the typing before it, one step to undo.
    Typing,
    /// Whole lines change: cursors that share lines count once.
    Line,
    /// Whole lines change together with the line below them, so the last
    /// cursor goes first.
    LineFromBelow,
}

/// Whether two selections, the first starting no later than the second, run
/// into one another. Selections that only touch stay apart; a bare cursor at
/// the edge of a selection is part of it.
fn meet(first: &Range<usize>, second: &Range<usize>) -> bool {
    second.start < first.end || (second.start == first.end && (first.is_empty() || second.is_empty()))
}

/// Puts selections in text order and joins those that run into one another.
/// Returns them with the place of the main one, which was at `main`.
pub(super) fn in_order(selections: Vec<Selection>, main: usize) -> (Vec<Selection>, usize) {
    let mut tagged: Vec<(Selection, bool)> = selections
        .into_iter()
        .enumerate()
        .map(|(index, selection)| (selection, index == main))
        .collect();
    tagged.sort_by_key(|(selection, _)| (selection.range.start, selection.range.end));
    let mut ordered: Vec<(Selection, bool)> = Vec::with_capacity(tagged.len());
    for (selection, is_main) in tagged {
        match ordered.last_mut() {
            Some((last, last_is_main)) if meet(&last.range, &selection.range) => {
                // The main one decides which way the joined selection faces.
                if is_main {
                    last.reversed = selection.reversed;
                    last.goal_column = selection.goal_column;
                }
                last.range.end = last.range.end.max(selection.range.end);
                *last_is_main |= is_main;
            }
            _ => ordered.push((selection, is_main)),
        }
    }
    let main = ordered.iter().position(|(_, is_main)| *is_main).unwrap_or(0);
    (ordered.into_iter().map(|(selection, _)| selection).collect(), main)
}

/// The ranges of `selections`, the main one first, as the undo history
/// keeps them.
fn ranges(selections: &[Selection], main: usize) -> Vec<Range<usize>> {
    let others = selections.iter().enumerate().filter(|(index, _)| *index != main);
    let main = selections.get(main).map(|selection| selection.range.clone());
    main.into_iter().chain(others.map(|(_, selection)| selection.range.clone())).collect()
}

impl Editor {
    /// How many cursors there are; one, unless more were added.
    pub fn cursor_count(&self) -> usize {
        1 + self.extra.len()
    }

    pub(super) fn main_selection(&self) -> Selection {
        Selection {
            range: self.selected_range.clone(),
            reversed: self.selection_reversed,
            goal_column: self.goal_column,
        }
    }

    fn set_main(&mut self, selection: Selection) {
        self.selected_range = selection.range;
        self.selection_reversed = selection.reversed;
        self.goal_column = selection.goal_column;
    }

    /// Every selection in text order, and which of them is the main one.
    pub(super) fn selections(&self) -> (Vec<Selection>, usize) {
        let mut all = self.extra.clone();
        all.push(self.main_selection());
        let main = all.len() - 1;
        in_order(all, main)
    }

    /// Puts `selections` in force, of which the one at `main` is the main.
    pub(super) fn set_selections(&mut self, mut selections: Vec<Selection>, main: usize) {
        let len = self.buffer.len();
        for selection in &mut selections {
            selection.range = selection.range.start.min(len)..selection.range.end.min(len);
        }
        let (mut selections, main) = in_order(selections, main);
        if selections.is_empty() {
            return;
        }
        let main = selections.remove(main);
        self.set_main(main);
        self.extra = selections;
    }

    /// Puts ranges of the text in force as the selections, the first of them
    /// the main one.
    pub(super) fn select_ranges(&mut self, ranges: Vec<Range<usize>>) {
        self.set_selections(ranges.into_iter().map(Selection::at).collect(), 0);
    }

    /// The first and last line a stretch of text touches. One that ends at
    /// the very start of a line does not take that line in.
    pub(super) fn lines_of(&self, range: &Range<usize>) -> (usize, usize) {
        let first = self.buffer.offset_to_position(range.start).line;
        let end = self.buffer.offset_to_position(range.end);
        let last = if end.column == 0 && end.line > first { end.line - 1 } else { end.line };
        (first, last)
    }

    /// Does `act` at every cursor in turn, as one step to undo. `act` sees
    /// an editor with one selection, the one it is to work at, and is told
    /// which that is, counting from the top of the text.
    pub(super) fn each_cursor(
        &mut self,
        each: Each,
        cx: &mut Context<Self>,
        mut act: impl FnMut(&mut Self, usize, &mut Context<Self>),
    ) {
        if self.extra.is_empty() {
            return act(self, 0, cx);
        }
        let (mut all, mut main) = self.selections();
        self.extra.clear();
        if matches!(each, Each::Line | Each::LineFromBelow) {
            // One cursor stands for each stretch of lines.
            let mut kept: Vec<Selection> = Vec::with_capacity(all.len());
            let mut taken = None;
            let was_main = main;
            for (index, selection) in all.into_iter().enumerate() {
                let (first, last) = self.lines_of(&selection.range);
                if taken.is_some_and(|taken| first <= taken) {
                    taken = taken.max(Some(last));
                } else {
                    kept.push(selection);
                    taken = Some(last);
                }
                if index == was_main {
                    main = kept.len() - 1;
                }
            }
            all = kept;
        }
        self.buffer.begin_group(ranges(&all, main), each == Each::Typing);
        self.acting_at_many = true;
        let from_below = each == Each::LineFromBelow;
        // How far the text after the last change has moved, and where that
        // change ended: no later cursor may be left standing before it.
        let mut shift = 0isize;
        let mut floor = 0;
        for step in 0..all.len() {
            let index = if from_below { all.len() - 1 - step } else { step };
            if !from_below {
                let was = all[index].range.clone();
                let now = |offset: usize| ((offset as isize + shift).max(0) as usize).max(floor);
                all[index].range = now(was.start)..now(was.end);
                if (was.end as isize + shift) < floor as isize {
                    // It stood in text another cursor took away: it is
                    // where that one is now, with nothing left to act on.
                    continue;
                }
            }
            self.set_main(all[index].clone());
            let (version, len) = (self.buffer.version(), self.buffer.len());
            act(self, index, cx);
            all[index] = self.main_selection();
            self.extra.clear();
            if self.buffer.version() == version {
                continue;
            }
            let grown = self.buffer.len() as isize - len as isize;
            let done = all[index].range.clone();
            // Nothing before it is left standing in what went. They are in
            // order, so the first one clear of it ends the looking.
            for selection in all[..index].iter_mut().rev() {
                if selection.range.end <= done.start {
                    break;
                }
                let end = selection.range.end.min(done.start);
                selection.range = selection.range.start.min(end)..end;
            }
            if from_below {
                // The cursors below have had their turn; they move along now.
                for selection in &mut all[index + 1..] {
                    let moved = |offset: usize| ((offset as isize + grown).max(0) as usize).max(done.end);
                    selection.range = moved(selection.range.start)..moved(selection.range.end);
                }
            } else {
                shift += grown;
                floor = done.end;
            }
        }
        self.acting_at_many = false;
        self.buffer.end_group(ranges(&all, main));
        self.set_selections(all, main);
        // A menu or a suggestion belongs to one place in the text.
        self.completions = None;
        self.suggestion = None;
        cx.notify();
    }

    /// Does `act` at every cursor.
    pub(super) fn at_each(&mut self, cx: &mut Context<Self>, act: impl Fn(&mut Self, &mut Context<Self>)) {
        self.each_cursor(Each::Cursor, cx, |this, _, cx| act(this, cx));
    }

    /// Does `act`, which changes whole lines, once for the lines of every
    /// cursor.
    pub(super) fn on_each_line(&mut self, cx: &mut Context<Self>, act: impl Fn(&mut Self, &mut Context<Self>)) {
        self.each_cursor(Each::Line, cx, |this, _, cx| act(this, cx));
    }

    /// Leaves the main cursor alone again. Returns whether there were others.
    pub(super) fn drop_other_cursors(&mut self, cx: &mut Context<Self>) -> bool {
        let had_others = !self.extra.is_empty();
        if had_others {
            self.extra.clear();
            cx.notify();
        }
        had_others
    }

    /// What is common to every change of the cursors that is not a move of
    /// them all: nothing that hung on the old place stays up.
    fn cursors_changed(&mut self, cx: &mut Context<Self>) {
        self.auto_closers.clear();
        self.completions = None;
        self.hover = None;
        self.hover_value = None;
        self.suggestion = None;
        self.buffer.break_undo_group();
        cx.notify();
    }

    /// The word the main cursor is in, or stands right after.
    fn word_at_cursor(&self) -> Option<Range<usize>> {
        let cursor = self.cursor();
        [Some(cursor), cursor.checked_sub(1)].into_iter().flatten().find_map(|at| {
            let range = self.buffer.word_range(at);
            let is_word = self.buffer.slice(range.clone()).chars().all(|ch| ch.is_alphanumeric() || ch == '_');
            (!range.is_empty() && range.end >= cursor && is_word).then_some(range)
        })
    }

    /// Where the text of the main selection is in the file, itself included:
    /// as a word of its own if that is what is selected, anywhere otherwise.
    fn occurrences_of_selection(&self) -> Vec<Range<usize>> {
        let selection = self.selected_range.clone();
        let text = self.buffer.slice(selection.clone());
        let is_word_char = |ch: char| ch.is_alphanumeric() || ch == '_';
        let before = self.buffer.slice(self.buffer.previous_boundary(selection.start)..selection.start);
        let after = self.buffer.slice(selection.end..self.buffer.next_boundary(selection.end));
        let whole_words = text.chars().all(is_word_char)
            && !before.chars().any(is_word_char)
            && !after.chars().any(is_word_char);
        intel::occurrences(&self.buffer.text(), &intel::Needle { text, whole_words })
    }

    /// Cmd-D: selects the word at the cursor, and after that the next place
    /// where what is selected occurs, with a cursor of its own.
    pub(super) fn select_next_occurrence(&mut self, cx: &mut Context<Self>) {
        if self.mode != Mode::Code {
            return;
        }
        if self.selected_range.is_empty() {
            if let Some(word) = self.word_at_cursor() {
                self.selected_range = word;
                self.selection_reversed = false;
                self.goal_column = None;
                self.cursors_changed(cx);
            }
            return;
        }
        let (all, _) = self.selections();
        let is_taken = |range: &Range<usize>| {
            all.iter().any(|selection| selection.range.start < range.end && range.start < selection.range.end)
        };
        let found = self.occurrences_of_selection();
        // The next one after the selection made last, going round the end.
        let from = found.partition_point(|range| range.start < self.selected_range.end);
        let next = found[from..].iter().chain(&found[..from]).find(|range| !is_taken(range));
        if let Some(next) = next.cloned() {
            self.reveal = Some(next.start);
            self.autoscroll = true;
            let mut all = std::mem::take(&mut self.extra);
            all.push(self.main_selection());
            all.push(Selection::at(next));
            let main = all.len() - 1;
            self.set_selections(all, main);
            self.cursors_changed(cx);
        }
    }

    /// Cmd-Shift-L: a cursor at every place where what is selected, or the
    /// word at the cursor, occurs.
    pub(super) fn select_all_occurrences(&mut self, cx: &mut Context<Self>) {
        if self.mode != Mode::Code {
            return;
        }
        if self.selected_range.is_empty() {
            let Some(word) = self.word_at_cursor() else {
                return;
            };
            self.selected_range = word;
            self.selection_reversed = false;
        }
        let found = self.occurrences_of_selection();
        let main = found.iter().position(|range| *range == self.selected_range);
        if let Some(main) = main {
            self.set_selections(found.into_iter().map(Selection::at).collect(), main);
        }
        self.goal_column = None;
        self.cursors_changed(cx);
    }

    /// Cmd-Alt-Up and Cmd-Alt-Down: one more cursor, in the row above the
    /// topmost or below the lowest, at the column of that one.
    pub(super) fn add_cursor_beside(&mut self, down: bool, cx: &mut Context<Self>) {
        if self.mode != Mode::Code {
            return;
        }
        let (mut all, _) = self.selections();
        let edge = if down { all.len() - 1 } else { 0 };
        let from = all[edge].cursor();
        let row = self.row_position(from).line;
        if (down && row + 1 >= self.rows().count(&self.buffer)) || (!down && row == 0) {
            return;
        }
        // The row and the column are worked out as for a cursor moving there.
        let main = self.main_selection();
        self.set_main(Selection {
            range: from..from,
            reversed: false,
            goal_column: all[edge].goal_column,
        });
        let (target, goal) = self.vertical_target(down);
        self.set_main(main);
        all[edge].goal_column = Some(goal);
        all.push(Selection {
            range: target..target,
            reversed: false,
            goal_column: Some(goal),
        });
        let added = all.len() - 1;
        self.set_selections(all, added);
        self.autoscroll = true;
        self.cursors_changed(cx);
    }

    /// Alt-click: a cursor where there was none, or one fewer where there
    /// was one. Returns whether a cursor was put there.
    pub(super) fn toggle_cursor_at(&mut self, offset: usize, cx: &mut Context<Self>) -> bool {
        let holds = |selection: &Selection| selection.range.start <= offset && offset <= selection.range.end;
        if let Some(index) = self.extra.iter().position(holds) {
            self.extra.remove(index);
            self.cursors_changed(cx);
            return false;
        }
        if holds(&self.main_selection()) {
            // The main cursor goes, if another can take its place.
            if let Some(next) = self.extra.pop() {
                let mut all = std::mem::take(&mut self.extra);
                all.push(next);
                let main = all.len() - 1;
                self.set_selections(all, main);
                self.cursors_changed(cx);
            }
            return false;
        }
        let mut all = std::mem::take(&mut self.extra);
        all.push(self.main_selection());
        all.push(Selection::at(offset..offset));
        let main = all.len() - 1;
        self.set_selections(all, main);
        self.cursors_changed(cx);
        true
    }

    /// After a drag: selections the drag ran into are one with it.
    pub(super) fn join_selections(&mut self) {
        if !self.extra.is_empty() {
            let (all, main) = self.selections();
            self.set_selections(all, main);
        }
    }

    /// What every cursor has selected, top to bottom, a line for each.
    pub(super) fn selected_texts(&self) -> Vec<String> {
        let (all, _) = self.selections();
        let selected = all.iter().filter(|selection| !selection.range.is_empty());
        selected.map(|selection| self.buffer.slice(selection.range.clone())).collect()
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Modifiers, TestAppContext, VisualTestContext, WindowHandle};

    use super::*;

    struct Fixture<'a> {
        window: WindowHandle<Editor>,
        cx: VisualTestContext,
        _app: std::marker::PhantomData<&'a ()>,
    }

    /// Takes the marks out of `marked`: `|` is a cursor and `[`…`]` a
    /// selection. The first of them is the main one.
    fn unmarked(marked: &str) -> (String, Vec<Range<usize>>) {
        let mut text = String::new();
        let mut ranges = Vec::new();
        let mut open = None;
        for ch in marked.chars() {
            match ch {
                '|' => ranges.push(text.len()..text.len()),
                '[' => open = Some(text.len()),
                ']' => ranges.push(open.take().expect("] closes a [")..text.len()),
                _ => text.push(ch),
            }
        }
        (text, ranges)
    }

    impl Fixture<'_> {
        fn new(name: &str, marked: &str, cx: &mut TestAppContext) -> Self {
            cx.update(bind_keys);
            let (text, ranges) = unmarked(marked);
            let mut buffer = Buffer::new_file(Path::new(name));
            buffer.replace(0..0, &text);
            let window = cx.add_window(|window, cx| {
                let mut editor = Editor::new(buffer, cx);
                editor.select_ranges(ranges);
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

        /// The text with every cursor and selection marked in it.
        fn text(&mut self) -> String {
            self.window
                .update(&mut self.cx, |editor, _, _| {
                    let mut text = editor.buffer.text();
                    let (all, _) = editor.selections();
                    for selection in all.iter().rev() {
                        if selection.range.is_empty() {
                            text.insert(selection.range.start, '|');
                        } else {
                            text.insert(selection.range.end, ']');
                            text.insert(selection.range.start, '[');
                        }
                    }
                    text
                })
                .unwrap()
        }

        fn clipboard(&mut self) -> String {
            self.cx.read_from_clipboard().and_then(|item| item.text()).unwrap_or_default()
        }
    }

    #[test]
    fn selections_are_kept_in_order_and_joined_where_they_run_together() {
        let at = |range: Range<usize>| Selection::at(range);
        let (ordered, main) = in_order(vec![at(8..8), at(0..3), at(5..5)], 0);
        assert_eq!(ordered, [at(0..3), at(5..5), at(8..8)]);
        assert_eq!(main, 2);
        // Overlapping ones are one, and so is a cursor at the edge of a
        // selection; selections that only touch are still two.
        let (ordered, main) = in_order(vec![at(0..4), at(2..6), at(6..6), at(9..9), at(9..9)], 3);
        assert_eq!(ordered, [at(0..6), at(9..9)]);
        assert_eq!(main, 1);
        let (ordered, _) = in_order(vec![at(0..2), at(2..4)], 0);
        assert_eq!(ordered, [at(0..2), at(2..4)]);
        // The main one says which way the joined selection faces.
        let reversed = Selection { reversed: true, ..at(2..6) };
        let (ordered, main) = in_order(vec![at(0..4), reversed], 1);
        assert_eq!((ordered[0].range.clone(), ordered[0].reversed, main), (0..6, true, 0));
    }

    #[gpui::test]
    fn the_next_occurrence_gets_a_cursor_of_its_own(cx: &mut TestAppContext) {
        let mut editor = Fixture::new("a.rs", "let fo|o = foo + food;\nfoo();", cx);
        editor.keys("cmd-d");
        assert_eq!(editor.text(), "let [foo] = foo + food;\nfoo();");
        editor.keys("cmd-d");
        // A word that was taken whole is looked for as a whole word.
        assert_eq!(editor.text(), "let [foo] = [foo] + food;\nfoo();");
        editor.keys("cmd-d cmd-d cmd-d");
        assert_eq!(editor.text(), "let [foo] = [foo] + food;\n[foo]();");
        // Typing replaces every one of them. It is taken back as with one
        // cursor: what was typed on, then the letter that replaced the word.
        editor.type_text("bar");
        assert_eq!(editor.text(), "let bar| = bar| + food;\nbar|();");
        editor.keys("cmd-z");
        assert_eq!(editor.text(), "let b| = b| + food;\nb|();");
        editor.keys("cmd-z");
        assert_eq!(editor.text(), "let [foo] = [foo] + food;\n[foo]();");
        editor.keys("cmd-shift-z cmd-shift-z");
        assert_eq!(editor.text(), "let bar| = bar| + food;\nbar|();");
        // Escape leaves one cursor.
        editor.keys("escape");
        assert_eq!(editor.text().matches('|').count(), 1);

        // A selected part of a word is found inside words too, and the
        // search goes round the end of the text.
        let mut editor = Fixture::new("a.rs", "food foo [fo]x", cx);
        editor.keys("cmd-d");
        assert_eq!(editor.text(), "[fo]od foo [fo]x");
        editor.keys("cmd-d cmd-d");
        assert_eq!(editor.text(), "[fo]od [fo]o [fo]x");
    }

    #[gpui::test]
    fn every_occurrence_is_selected_at_once(cx: &mut TestAppContext) {
        let mut editor = Fixture::new("a.rs", "a = b;\nb| = a;\nab = b;", cx);
        editor.keys("cmd-shift-l");
        assert_eq!(editor.text(), "a = [b];\n[b] = a;\nab = [b];");
        editor.type_text("xy");
        assert_eq!(editor.text(), "a = xy|;\nxy| = a;\nab = xy|;");
    }

    #[gpui::test]
    fn cursors_are_added_above_and_below(cx: &mut TestAppContext) {
        let mut editor = Fixture::new("a.rs", "one two\nx\nthree four\nfive", cx);
        editor.window.update(&mut editor.cx, |editor, _, _| editor.select_ranges(vec![5..5])).unwrap();
        editor.keys("cmd-alt-down cmd-alt-down");
        // A short line holds the cursor at its end; the column is kept for
        // the line after it.
        assert_eq!(editor.text(), "one t|wo\nx|\nthree| four\nfive");
        editor.keys("cmd-alt-down cmd-alt-down");
        assert_eq!(editor.text(), "one t|wo\nx|\nthree| four\nfive|");
        editor.type_text("-");
        assert_eq!(editor.text(), "one t-|wo\nx-|\nthree-| four\nfive-|");
        editor.keys("backspace left");
        assert_eq!(editor.text(), "one |two\n|x\nthre|e four\nfiv|e");
        // Cursors that come to the same place are one.
        editor.keys("cmd-left");
        assert_eq!(editor.text(), "|one two\n|x\n|three four\n|five");
        editor.keys("cmd-up");
        assert_eq!(editor.text(), "|one two\nx\nthree four\nfive");
        editor.keys("down down cmd-alt-up");
        assert_eq!(editor.text(), "one two\n|x\n|three four\nfive");
    }

    #[gpui::test]
    fn keys_work_at_every_cursor(cx: &mut TestAppContext) {
        // Selecting, and deleting what was selected.
        let mut editor = Fixture::new("a.rs", "|one two\n|three four", cx);
        editor.keys("alt-shift-right");
        assert_eq!(editor.text(), "[one] two\n[three] four");
        editor.keys("backspace");
        assert_eq!(editor.text(), "| two\n| four");
        // A bracket is closed at each, and stepped over at each.
        editor.type_text("f(x)");
        assert_eq!(editor.text(), "f(x)| two\nf(x)| four");
        // A line break keeps the indentation of each line.
        let mut editor = Fixture::new("a.rs", "a {|}\n    b {|}", cx);
        editor.keys("enter");
        assert_eq!(editor.text(), "a {\n    |\n}\n    b {\n        |\n    }");
        // Deleting that runs over another cursor leaves one.
        let mut editor = Fixture::new("a.rs", "hel|lo| there|", cx);
        editor.keys("alt-backspace");
        assert_eq!(editor.text(), "| |");
        let mut editor = Fixture::new("a.rs", "|hel|lo there", cx);
        editor.keys("alt-delete");
        assert_eq!(editor.text(), "| there");
    }

    #[gpui::test]
    fn typing_at_several_cursors_is_undone_a_word_at_a_time(cx: &mut TestAppContext) {
        let mut editor = Fixture::new("a.txt", "|a\n|b", cx);
        editor.type_text("xy");
        assert_eq!(editor.text(), "xy|a\nxy|b");
        editor.keys("right");
        editor.type_text("z");
        assert_eq!(editor.text(), "xyaz|\nxybz|");
        editor.keys("cmd-z");
        assert_eq!(editor.text(), "xya|\nxyb|");
        editor.keys("cmd-z");
        assert_eq!(editor.text(), "|a\n|b");
        editor.keys("cmd-shift-z cmd-shift-z");
        assert_eq!(editor.text(), "xyaz|\nxybz|");
    }

    #[gpui::test]
    fn whole_lines_change_at_every_cursor(cx: &mut TestAppContext) {
        let mut editor = Fixture::new("a.rs", "a|\nb\nc|\nd", cx);
        editor.keys("cmd-/");
        assert_eq!(editor.text(), "// a|\nb\n// c|\nd");
        editor.keys("cmd-/");
        assert_eq!(editor.text(), "a|\nb\nc|\nd");
        editor.keys("alt-down");
        assert_eq!(editor.text(), "b\na|\nd\nc|");
        editor.keys("alt-up");
        assert_eq!(editor.text(), "a|\nb\nc|\nd");
        editor.keys("alt-shift-down");
        assert_eq!(editor.text(), "a\na|\nb\nc\nc|\nd");
        editor.keys("cmd-shift-k");
        assert_eq!(editor.text(), "a\n|b\nc\n|d");
        // Lines next to one another move as a block.
        let mut editor = Fixture::new("a.rs", "a\nb|\nc|\nd", cx);
        editor.keys("alt-down");
        assert_eq!(editor.text(), "a\nd\nb|\nc|");
        editor.keys("alt-up alt-up");
        assert_eq!(editor.text(), "b|\nc|\na\nd");
        // Two cursors on one line change it once.
        let mut editor = Fixture::new("a.rs", "a| b|\nc", cx);
        editor.keys("alt-shift-down");
        assert_eq!(editor.text().replace('|', ""), "a b\na b\nc");
    }

    #[gpui::test]
    fn copies_are_pasted_one_to_each_cursor(cx: &mut TestAppContext) {
        let mut editor = Fixture::new("a.txt", "[one] [two]\n|\n|", cx);
        editor.keys("cmd-c");
        assert_eq!(editor.clipboard(), "one\ntwo");
        // As many lines as cursors: a line goes to each.
        editor.window.update(&mut editor.cx, |editor, _, _| editor.select_ranges(vec![8..8, 9..9])).unwrap();
        editor.keys("cmd-v");
        assert_eq!(editor.text(), "one two\none|\ntwo|");
        // Otherwise all of it goes to each.
        editor.cx.write_to_clipboard(gpui::ClipboardItem::new_string("!".into()));
        editor.keys("cmd-v");
        assert_eq!(editor.text(), "one two\none!|\ntwo!|");
        // Cutting takes what each cursor has selected.
        editor.keys("shift-left shift-left cmd-x");
        assert_eq!(editor.text(), "one two\non|\ntw|");
        assert_eq!(editor.clipboard(), "e!\no!");
    }

    #[gpui::test]
    fn saving_tidies_the_text_under_every_cursor(cx: &mut TestAppContext) {
        let folder = crate::project::testing::TempProject::new(&[]);
        let mut editor = Fixture::new("a.rs", "one  |\ntwo  |\n[three]", cx);
        editor
            .window
            .update(&mut editor.cx, |editor, _, cx| editor.save_as(&folder.path("a.rs"), cx).unwrap())
            .unwrap();
        assert_eq!(editor.text(), "one|\ntwo|\n[three]\n");
    }

    /// How long a key takes at a great many cursors. Run with
    /// `cargo test --release many_cursors -- --ignored --nocapture`.
    #[gpui::test]
    #[ignore]
    fn many_cursors(cx: &mut TestAppContext) {
        let text = "    let value = value + other_value(value);\n".repeat(2500);
        let mut editor = Fixture::new("a.rs", &format!("let v|alue = 1;\n{text}"), cx);
        let timed = |what: &str, editor: &mut Fixture, act: &dyn Fn(&mut Fixture)| {
            let started = std::time::Instant::now();
            act(editor);
            println!("{what}: {:.1} ms", started.elapsed().as_secs_f64() * 1000.);
        };
        timed("select all occurrences", &mut editor, &|editor| editor.keys("cmd-shift-l"));
        let cursors = editor.window.update(&mut editor.cx, |editor, _, _| editor.cursor_count()).unwrap();
        println!("cursors: {cursors}");
        timed("type a letter", &mut editor, &|editor| editor.type_text("x"));
        timed("type another", &mut editor, &|editor| editor.type_text("y"));
        timed("move right", &mut editor, &|editor| editor.keys("right"));
        timed("backspace", &mut editor, &|editor| editor.keys("backspace"));
        timed("undo", &mut editor, &|editor| editor.keys("cmd-z"));
    }

    #[gpui::test]
    fn an_alt_click_puts_a_cursor_and_takes_it_away(cx: &mut TestAppContext) {
        let mut editor = Fixture::new("a.rs", "|one\ntwo\nthree", cx);
        editor.cx.run_until_parked();
        let at = |editor: &mut Fixture, offset: usize| {
            editor
                .window
                .update(&mut editor.cx, |editor, window, cx| {
                    let utf16 = editor.buffer.offset_to_utf16(offset);
                    let bounds = editor.bounds_for_range(utf16..utf16, Bounds::default(), window, cx).unwrap();
                    bounds.origin + point(px(1.), px(4.))
                })
                .unwrap()
        };
        let alt = Modifiers { alt: true, ..Modifiers::default() };
        let position = at(&mut editor, 5);
        editor.cx.simulate_click(position, alt);
        assert_eq!(editor.text(), "|one\nt|wo\nthree");
        let position = at(&mut editor, 10);
        editor.cx.simulate_click(position, alt);
        assert_eq!(editor.text(), "|one\nt|wo\nth|ree");
        // On a cursor that is there, it takes it away.
        let position = at(&mut editor, 5);
        editor.cx.simulate_click(position, alt);
        assert_eq!(editor.text(), "|one\ntwo\nth|ree");
        // A plain click leaves one.
        editor.cx.simulate_click(position, Modifiers::default());
        assert_eq!(editor.text(), "one\nt|wo\nthree");
    }
}
