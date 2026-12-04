//! Folding: the lines under a line put out of sight, to be read past.
//!
//! What a line heads is told from indentation alone: the lines below it
//! that are indented further. That needs no knowledge of the language, and
//! in code with braces it leaves the closing one in view under the fold.
//!
//! A fold is kept as the stretch of text it hides, from the end of the line
//! that heads it to the end of the last line folded away, so that it stays
//! with its text while the file is edited elsewhere. An edit that reaches
//! into the hidden text opens the fold, and so does a cursor that gets
//! there: nothing is ever typed, selected or found out of sight.

use super::*;

/// How far the text of a line is indented, in cells. A blank line has no
/// indentation to speak of.
pub(super) fn indent(line: &str) -> Option<usize> {
    let mut cells = 0;
    for ch in line.chars() {
        match ch {
            ' ' => cells += 1,
            '\t' => cells += display::TAB_SIZE - cells % display::TAB_SIZE,
            _ => return Some(cells),
        }
    }
    None
}

/// The lines folding `line` hides: those below it that are indented
/// further, up to the last of them with anything on it.
pub(super) fn region(buffer: &Buffer, line: usize) -> Option<Range<usize>> {
    let own = indent(&buffer.line(line))?;
    let mut last = None;
    for below in line + 1..buffer.line_count() {
        match indent(&buffer.line(below)) {
            Some(cells) if cells > own => last = Some(below),
            Some(_) => break,
            None => {}
        }
    }
    last.map(|last| line + 1..last + 1)
}

/// Whether `line` heads anything, which is cheaper to tell than what.
pub(super) fn heads_lines(buffer: &Buffer, line: usize) -> bool {
    let Some(own) = indent(&buffer.line(line)) else {
        return false;
    };
    let mut below = (line + 1..buffer.line_count()).filter_map(|below| indent(&buffer.line(below)));
    below.next().is_some_and(|cells| cells > own)
}

/// Every line of the file that heads others, with the lines it heads, in
/// order. One pass over the file, however deep it nests.
pub(super) fn regions(buffer: &Buffer) -> Vec<(usize, Range<usize>)> {
    let mut found = Vec::new();
    // The lines that may still head the one being looked at.
    let mut open: Vec<(usize, usize)> = Vec::new();
    let mut last_code = 0;
    let mut close = |header: usize, last_code: usize| {
        if last_code > header {
            found.push((header, header + 1..last_code + 1));
        }
    };
    for line in 0..buffer.line_count() {
        let Some(cells) = indent(&buffer.line(line)) else {
            continue;
        };
        while let Some((header, _)) = open.pop_if(|(_, own)| *own >= cells) {
            close(header, last_code);
        }
        open.push((line, cells));
        last_code = line;
    }
    for (header, _) in open {
        close(header, last_code);
    }
    found.sort_by_key(|(header, _)| *header);
    found
}

impl Editor {
    /// The text a fold of `lines` hides.
    fn fold_of(&self, lines: &Range<usize>) -> Range<usize> {
        self.buffer.line_end(lines.start - 1)..self.buffer.line_end(lines.end - 1)
    }

    /// The fold headed by `line`, if it is folded.
    fn fold_headed_by(&self, line: usize) -> Option<usize> {
        let end = self.buffer.line_end(line);
        self.folds.iter().position(|fold| fold.start == end)
    }

    /// Brings the rows in line with the folds, after either has changed.
    /// A fold that no longer hides whole lines under a line of text is let go.
    fn folds_changed(&mut self) {
        let buffer = &self.buffer;
        self.folds.retain(|fold| {
            fold.start < fold.end
                && fold.end <= buffer.len()
                && buffer.byte(fold.start) == b'\n'
                && (fold.end == buffer.len() || buffer.byte(fold.end) == b'\n')
                && indent(&buffer.line(buffer.offset_to_position(fold.start).line)).is_some()
        });
        self.folds.sort_by_key(|fold| (fold.start, std::cmp::Reverse(fold.end)));
        self.folds.dedup();
        let mut hidden: Vec<Range<usize>> = Vec::new();
        for fold in &self.folds {
            let first = buffer.offset_to_position(fold.start).line + 1;
            let end = buffer.offset_to_position(fold.end).line + 1;
            match hidden.last_mut() {
                // A fold inside another adds nothing to what is hidden.
                Some(outer) if first <= outer.end => outer.end = outer.end.max(end),
                _ => hidden.push(first..end),
            }
        }
        self.lay_rows(hidden);
    }

    /// Lays the file out in rows anew, without the lines in `hidden`.
    fn lay_rows(&mut self, hidden: Vec<Range<usize>>) {
        self.rows_version = self.buffer.version();
        self.fold_rows = match self.wrap_cells {
            Some(cells) => Rows::wrapped(&self.buffer, cells, hidden),
            None if hidden.is_empty() => Rows::Lines,
            None => Rows::Folded(hidden),
        };
    }

    /// Wraps the lines of the file to `cells` cells, or not at all. Called
    /// before a frame is laid out, when the width of the view is known. The
    /// line at the top of the view stays there.
    pub(super) fn wrap_to(&mut self, cells: Option<usize>) {
        let wrapped = matches!(self.fold_rows, Rows::Wrapped(_));
        if self.wrap_cells == cells && !(wrapped && self.rows_version != self.buffer.version()) {
            return;
        }
        let top = self.layout.as_ref().filter(|_| self.wrap_cells != cells).map(|layout| {
            let rows = self.rows();
            let row = (self.scroll.y / layout.line_height).floor() as usize;
            (layout.line_height, rows.line(row.min(rows.count(&self.buffer) - 1)))
        });
        self.wrap_cells = cells;
        self.widest_line = px(0.);
        self.folds_changed();
        if let Some((line_height, line)) = top
            && let Some(rows) = self.fold_rows.rows_of_line(line)
        {
            self.scroll.y = line_height * rows.start as f32;
        }
    }

    /// Moves the folds along with an edit; one the edit reached into opens.
    pub(super) fn rebase_folds(&mut self, edited: &Range<usize>, new_len: usize) {
        self.rebase_folds_through(&[(edited.clone(), new_len)]);
    }

    /// Moves the folds along with edits made one after another, as undoing
    /// a step makes them.
    pub(super) fn rebase_folds_through(&mut self, edits: &[(Range<usize>, usize)]) {
        if self.folds.is_empty() {
            // With nothing folded, only rows of wrapped lines depend on the
            // text. After one edit just the lines it touched are wrapped
            // anew, which is what keeps typing in a long file quick.
            let version = self.buffer.version();
            match (&mut self.fold_rows, edits) {
                (Rows::Wrapped(_), _) if self.rows_version == version => {}
                (Rows::Wrapped(wrapped), [(edited, new_len)]) if self.rows_version + 1 == version => {
                    std::rc::Rc::make_mut(wrapped).edited(&self.buffer, edited, *new_len);
                    self.rows_version = version;
                    #[cfg(debug_assertions)]
                    if let Some(cells) = self.wrap_cells {
                        debug_assert_eq!(self.fold_rows, Rows::wrapped(&self.buffer, cells, Vec::new()));
                    }
                }
                (Rows::Wrapped(_), _) => self.lay_rows(Vec::new()),
                _ => {}
            }
            return;
        }
        for (edited, new_len) in edits {
            self.folds.retain_mut(|fold| {
                if edited.start < fold.end && edited.end > fold.start {
                    return false;
                }
                *fold = rebase(fold, edited, *new_len);
                true
            });
        }
        self.folds_changed();
    }

    /// After the text changed without saying where, as when the file is
    /// read again from disk: only the folds that still hide exactly what
    /// their line heads are kept.
    pub(super) fn recheck_folds(&mut self) {
        if self.folds.is_empty() {
            self.lay_rows(Vec::new());
            return;
        }
        let regions = regions(&self.buffer);
        let still: Vec<Range<usize>> = regions.iter().map(|(_, lines)| self.fold_of(lines)).collect();
        self.folds.retain(|fold| still.binary_search_by_key(&fold.start, |region| region.start).is_ok_and(|at| still[at] == *fold));
        self.folds_changed();
    }

    pub(super) fn clear_folds(&mut self) {
        self.folds.clear();
        self.lay_rows(Vec::new());
    }

    /// Opens every fold that hides a cursor, an end of a selection, or the
    /// place about to be scrolled to. Called before a frame is laid out.
    pub(super) fn unfold_what_is_looked_at(&mut self) {
        if self.folds.is_empty() {
            return;
        }
        let mut places = vec![self.selected_range.start, self.selected_range.end];
        places.extend(self.extra.iter().flat_map(|other| [other.range.start, other.range.end]));
        places.extend(self.reveal);
        let folded = self.folds.len();
        self.folds.retain(|fold| !places.iter().any(|place| *place > fold.start && *place <= fold.end));
        if self.folds.len() != folded {
            self.folds_changed();
        }
    }

    /// Folds `lines`. A cursor among them is taken to the end of the line
    /// that heads them; left where it was, it would open the fold again.
    fn fold_lines(&mut self, lines: &[Range<usize>], cx: &mut Context<Self>) {
        let folds: Vec<Range<usize>> = lines.iter().map(|lines| self.fold_of(lines)).collect();
        self.folds.extend(folds);
        self.folds_changed();
        let hides = |fold: &&Range<usize>, place: usize| place > fold.start && place <= fold.end;
        let (selections, _) = self.selections();
        let mut hidden = selections.iter().flat_map(|selection| [selection.range.start, selection.range.end]);
        if hidden.any(|place| self.folds.iter().any(|fold| hides(&fold, place))) {
            // The outermost fold over the cursor is the first, as they are sorted.
            let cursor = self.cursor();
            let over = self.folds.iter().find(|fold| hides(fold, cursor));
            let target = over.map_or(cursor, |fold| fold.start);
            self.move_to(target, cx);
        }
        self.completions = None;
        self.suggestion = None;
        self.autoscroll = true;
        cx.notify();
    }

    /// Folds what the line of the cursor heads; or, if that is nothing or
    /// folded already, what the nearest line above heads that has the
    /// cursor's line under it.
    pub(super) fn fold(&mut self, cx: &mut Context<Self>) {
        let line = self.buffer.offset_to_position(self.cursor()).line;
        let mut header = line;
        loop {
            if self.fold_headed_by(header).is_none() {
                if let Some(lines) = region(&self.buffer, header).filter(|lines| header == line || lines.contains(&line)) {
                    return self.fold_lines(&[lines], cx);
                }
            }
            if header == 0 {
                return;
            }
            header -= 1;
        }
    }

    /// Opens the fold under the line of the cursor.
    pub(super) fn unfold(&mut self, cx: &mut Context<Self>) {
        let line = self.buffer.offset_to_position(self.cursor()).line;
        if let Some(fold) = self.fold_headed_by(line) {
            self.folds.remove(fold);
            self.folds_changed();
            cx.notify();
        }
    }

    /// Folds everything that can be, at every depth.
    pub(super) fn fold_all(&mut self, cx: &mut Context<Self>) {
        let lines: Vec<Range<usize>> = regions(&self.buffer).into_iter().map(|(_, lines)| lines).collect();
        self.folds.clear();
        self.fold_lines(&lines, cx);
    }

    pub(super) fn unfold_all(&mut self, cx: &mut Context<Self>) {
        self.clear_folds();
        self.autoscroll = true;
        cx.notify();
    }

    /// Folds what `line` heads, or opens it if it is folded. Says whether
    /// there was anything to do.
    pub(super) fn toggle_fold(&mut self, line: usize, cx: &mut Context<Self>) -> bool {
        if let Some(fold) = self.fold_headed_by(line) {
            self.folds.remove(fold);
            self.folds_changed();
            cx.notify();
            return true;
        }
        match region(&self.buffer, line) {
            Some(lines) => {
                self.fold_lines(&[lines], cx);
                true
            }
            None => false,
        }
    }

    /// The lines of the file the rows on screen show, for tests.
    #[cfg(test)]
    pub(super) fn shown_lines(&self) -> Vec<usize> {
        let rows = self.rows();
        (0..rows.count(&self.buffer)).map(|row| rows.line(row)).collect()
    }
}

#[cfg(test)]
mod tests {
    use gpui::{TestAppContext, VisualTestContext, WindowHandle};

    use super::*;

    const CODE: &str = "\
fn a() {
    if x {
        y();

        z();
    }
}

struct S {
\tf: u8,
}
";

    struct Fixture<'a> {
        window: WindowHandle<Editor>,
        cx: VisualTestContext,
        _app: std::marker::PhantomData<&'a ()>,
    }

    impl Fixture<'_> {
        /// An editor on [`CODE`] with the cursor at the start of `line`.
        fn new(line: usize, cx: &mut TestAppContext) -> Self {
            cx.update(bind_keys);
            let mut buffer = Buffer::new_file(Path::new("a.rs"));
            buffer.replace(0..0, CODE);
            let window = cx.add_window(|window, cx| {
                let mut editor = Editor::new(buffer, cx);
                let start = editor.buffer.line_start(line);
                editor.select_ranges(vec![start..start]);
                window.focus(&editor.focus_handle);
                editor
            });
            let cx = VisualTestContext::from_window(window.into(), cx);
            cx.run_until_parked();
            Self {
                window,
                cx,
                _app: std::marker::PhantomData,
            }
        }

        fn keys(&mut self, keystrokes: &str) {
            self.cx.simulate_keystrokes(keystrokes);
            self.cx.run_until_parked();
        }

        fn update<T>(&mut self, act: impl FnOnce(&mut Editor, &mut Context<Editor>) -> T) -> T {
            let result = self.window.update(&mut self.cx, |editor, _, cx| act(editor, cx)).unwrap();
            self.cx.run_until_parked();
            result
        }

        /// The lines on show, and the line and column of the cursor.
        fn state(&mut self) -> (Vec<usize>, (usize, usize)) {
            self.update(|editor, _| {
                let cursor = editor.buffer.offset_to_position(editor.cursor());
                (editor.shown_lines(), (cursor.line, cursor.column))
            })
        }

        fn shown(&mut self) -> Vec<usize> {
            self.state().0
        }
    }

    const ALL: [usize; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];

    #[test]
    fn what_a_line_heads_is_told_from_the_indentation() {
        let buffer = Buffer::from_text(CODE);
        // The blank line inside is folded with the rest; the closing brace
        // and the blank line after it stay.
        assert_eq!(region(&buffer, 0), Some(1..6));
        assert_eq!(region(&buffer, 1), Some(2..5));
        assert_eq!(region(&buffer, 2), None);
        assert_eq!(region(&buffer, 3), None);
        assert_eq!(region(&buffer, 6), None);
        // A tab indents as well as spaces do.
        assert_eq!(region(&buffer, 8), Some(9..10));
        assert_eq!(regions(&buffer), [(0, 1..6), (1, 2..5), (8, 9..10)]);
        let heads: Vec<usize> = (0..buffer.line_count()).filter(|line| heads_lines(&buffer, *line)).collect();
        assert_eq!(heads, [0, 1, 8]);

        // Indented text that runs to the end of the file is all folded.
        let python = Buffer::from_text("def a():\n    if b:\n        c()\n\n    d()");
        assert_eq!(regions(&python), [(0, 1..5), (1, 2..3)]);
        assert_eq!(regions(&Buffer::from_text("")), []);
        assert_eq!(regions(&Buffer::from_text("a\nb\n")), []);
    }

    #[gpui::test]
    fn the_key_folds_what_is_around_the_cursor_and_then_what_is_around_that(cx: &mut TestAppContext) {
        let mut editor = Fixture::new(4, cx);
        assert_eq!(editor.shown(), ALL);
        // From inside: the nearest line that heads the cursor's line folds,
        // and the cursor goes to the end of it.
        editor.keys("cmd-alt-[");
        assert_eq!(editor.state(), (vec![0, 1, 5, 6, 7, 8, 9, 10, 11], (1, 10)));
        // Again, and the line above that folds over it.
        editor.keys("cmd-alt-[");
        assert_eq!(editor.state(), (vec![0, 6, 7, 8, 9, 10, 11], (0, 8)));
        editor.keys("cmd-alt-[");
        assert_eq!(editor.shown(), [0, 6, 7, 8, 9, 10, 11]);
        // Opening the outer fold leaves the inner one as it was.
        editor.keys("cmd-alt-]");
        assert_eq!(editor.shown(), [0, 1, 5, 6, 7, 8, 9, 10, 11]);
        editor.keys("cmd-alt-]");
        assert_eq!(editor.shown(), [0, 1, 5, 6, 7, 8, 9, 10, 11]);
        editor.keys("down cmd-alt-]");
        assert_eq!(editor.shown(), ALL);

        // Everything at once, at every depth; a cursor that would be folded
        // away is left on the line over it.
        let inside = editor.update(|editor, cx| {
            let inside = editor.buffer.line_start(2) + 8;
            editor.move_to(inside, cx);
            editor.fold_all(cx);
            inside
        });
        assert_eq!(editor.state(), (vec![0, 6, 7, 8, 10, 11], (0, 8)));
        assert_eq!(editor.update(|editor, _| editor.folds.len()), 3);
        editor.update(|editor, cx| editor.unfold_all(cx));
        assert_eq!(editor.shown(), ALL);
        assert!(inside > 0);
    }

    #[gpui::test]
    fn the_cursor_steps_over_a_fold_and_opens_it_by_going_in(cx: &mut TestAppContext) {
        let mut editor = Fixture::new(1, cx);
        editor.keys("cmd-alt-[");
        let folded = vec![0, 1, 5, 6, 7, 8, 9, 10, 11];
        assert_eq!(editor.state(), (folded.clone(), (1, 0)));
        // Up and down go by the rows on show.
        editor.keys("down");
        assert_eq!(editor.state(), (folded.clone(), (5, 0)));
        editor.keys("up up down");
        assert_eq!(editor.state(), (folded.clone(), (1, 0)));
        // A selection may run over the fold.
        editor.keys("shift-down shift-down");
        assert_eq!(editor.state(), (folded.clone(), (6, 0)));
        // Only the rows on show are drawn.
        let drawn = editor.update(|editor, _| editor.layout.as_ref().unwrap().lines.len());
        assert_eq!(drawn, folded.len());
        // Going into the fold opens it: the cursor is never out of sight.
        editor.keys("cmd-up down cmd-right right");
        assert_eq!(editor.state(), (ALL.to_vec(), (2, 0)));

        // So does anything that takes the cursor there, such as going to a line.
        editor.keys("up up cmd-alt-[");
        assert_eq!(editor.shown(), [0, 6, 7, 8, 9, 10, 11]);
        editor.update(|editor, cx| editor.go_to(5, 1, cx));
        assert_eq!(editor.state(), (ALL.to_vec(), (4, 0)));
    }

    #[gpui::test]
    fn a_fold_stays_with_its_text_and_opens_when_the_text_under_it_changes(cx: &mut TestAppContext) {
        let mut editor = Fixture::new(1, cx);
        editor.keys("cmd-alt-[");
        // Typing above moves the fold down with its lines.
        editor.keys("cmd-up enter");
        assert_eq!(editor.shown(), [0, 1, 2, 6, 7, 8, 9, 10, 11, 12]);
        // Typing at the end of the line that heads it leaves it folded.
        editor.keys("down cmd-right");
        editor.update(|editor, cx| editor.type_text(" // x", cx));
        assert_eq!(editor.state(), (vec![0, 1, 2, 6, 7, 8, 9, 10, 11, 12], (2, 15)));
        // Taking a step back does too: the fold is still what the line heads.
        editor.keys("cmd-z");
        assert_eq!(editor.shown(), [0, 1, 2, 6, 7, 8, 9, 10, 11, 12]);
        // An edit that reaches under the fold, here one of the assistant's, opens it.
        editor.update(|editor, cx| {
            let z = editor.buffer.text().find("z()").unwrap();
            editor.apply_edit(z..z + 1, "w", cx);
        });
        assert_eq!(editor.shown(), [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);

        // Joining the closing line to the fold from below opens it as well.
        editor.keys("cmd-alt-[");
        assert_eq!(editor.shown(), [0, 1, 2, 6, 7, 8, 9, 10, 11, 12]);
        editor.update(|editor, cx| {
            let closing = editor.buffer.line_start(6);
            editor.move_to(closing, cx);
        });
        editor.keys("backspace");
        assert_eq!(editor.shown().len(), 12);
    }

    #[gpui::test]
    fn the_arrow_beside_a_line_number_folds_and_opens(cx: &mut TestAppContext) {
        let mut editor = Fixture::new(0, cx);
        let arrow_of_row = |editor: &mut Fixture, row: usize| {
            editor.update(|editor, _| {
                let layout = editor.layout.as_ref().unwrap();
                let x = layout.bounds.left() + layout.gutter_width - layout.cell_width * 0.5;
                point(x, layout.text_origin.y + layout.line_height * (row as f32 + 0.5))
            })
        };
        let at = arrow_of_row(&mut editor, 8);
        editor.cx.simulate_click(at, gpui::Modifiers::default());
        editor.cx.run_until_parked();
        assert_eq!(editor.shown(), [0, 1, 2, 3, 4, 5, 6, 7, 8, 10, 11]);
        // Rows, not lines, are what the pointer is on: the first fold has
        // moved the struct up.
        let at = arrow_of_row(&mut editor, 0);
        editor.cx.simulate_click(at, gpui::Modifiers::default());
        editor.cx.run_until_parked();
        assert_eq!(editor.shown(), [0, 6, 7, 8, 10, 11]);
        let at = arrow_of_row(&mut editor, 3);
        editor.cx.simulate_click(at, gpui::Modifiers::default());
        editor.cx.run_until_parked();
        assert_eq!(editor.shown(), [0, 6, 7, 8, 9, 10, 11]);
        // Beside a line that heads nothing, a click is a click on the line.
        let at = arrow_of_row(&mut editor, 1);
        editor.cx.simulate_click(at, gpui::Modifiers::default());
        editor.cx.run_until_parked();
        assert_eq!(editor.state(), (vec![0, 6, 7, 8, 9, 10, 11], (6, 0)));
    }

    /// How long folding takes in a large file. Run with
    /// `cargo test --release many_folds -- --ignored --nocapture`.
    #[gpui::test]
    #[ignore]
    fn many_folds(cx: &mut TestAppContext) {
        use std::time::Instant;
        let function = "fn work() {\n    if ready {\n        go();\n        stop();\n    }\n}\n\n";
        let text = function.repeat(5000);
        let mut buffer = Buffer::new_file(Path::new("big.rs"));
        buffer.replace(0..0, &text);
        let window = cx.add_window(|window, cx| {
            let editor = Editor::new(buffer, cx);
            window.focus(&editor.focus_handle);
            editor
        });
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        let mut timed = |what: &str, act: &mut dyn FnMut(&mut Editor, &mut Context<Editor>)| {
            let start = Instant::now();
            window.update(&mut cx, |editor, _, cx| act(editor, cx)).unwrap();
            let acted = start.elapsed();
            cx.run_until_parked();
            println!("{what}: {acted:?}, with the frame {:?}", start.elapsed());
        };
        timed("fold all", &mut |editor, cx| editor.fold_all(cx));
        timed("type a letter at the top", &mut |editor, cx| editor.type_text("x", cx));
        timed("move down", &mut |editor, cx| editor.vertical(true, false, cx));
        timed("to the end", &mut |editor, cx| {
            let end = editor.buffer.len();
            editor.move_to(end, cx);
        });
        timed("undo", &mut |editor, cx| editor.undo(cx));
        timed("unfold all", &mut |editor, cx| editor.unfold_all(cx));
        let (folds, lines) = window.update(&mut cx, |editor, _, _| (editor.folds.len(), editor.buffer.line_count())).unwrap();
        println!("{lines} lines, {folds} folds left");
    }
}
