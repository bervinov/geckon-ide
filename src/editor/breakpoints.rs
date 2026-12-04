//! Breakpoints: the lines of a file a program being debugged is to stop
//! at, and the line it has stopped at.
//!
//! Each is kept as a place in the text, so that it stays with its line
//! while the file is edited above it. The editor only keeps and shows them;
//! the debugger reads them from here and tells the program.

use super::*;

/// What must hold for a breakpoint to stop the program. With neither, it
/// stops it every time.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Terms {
    /// An expression that must be true where the program stands.
    pub condition: Option<String>,
    /// How many times the line must have been reached, as the debugger in
    /// use reads it: a number, or with some a comparison such as `>= 5`.
    pub hits: Option<String>,
}

impl Terms {
    pub fn is_empty(&self) -> bool {
        self.condition.is_none() && self.hits.is_none()
    }

    /// The terms in a few words, to show beside the breakpoint.
    pub fn describe(&self) -> String {
        let condition = self.condition.as_ref().map(|condition| format!("when {condition}"));
        let hits = self.hits.as_ref().map(|hits| format!("hit {hits}"));
        condition.into_iter().chain(hits).collect::<Vec<_>>().join(", ")
    }

    /// The terms without what is blank in them.
    fn tidied(mut self) -> Self {
        let tidy = |said: Option<String>| said.map(|said| said.trim().to_string()).filter(|said| !said.is_empty());
        self.condition = tidy(self.condition);
        self.hits = tidy(self.hits);
        self
    }
}

impl Editor {
    /// The lines with a breakpoint, counted from nought, in order.
    pub fn breakpoint_lines(&self) -> Vec<usize> {
        let mut lines: Vec<usize> = self
            .breakpoints
            .iter()
            .map(|offset| self.buffer.offset_to_position((*offset).min(self.buffer.len())).line)
            .collect();
        lines.dedup();
        lines
    }

    /// Puts breakpoints on these lines and no others. Those that stay keep
    /// their terms.
    pub fn set_breakpoint_lines(&mut self, lines: &[usize], cx: &mut Context<Self>) {
        let count = self.buffer.line_count();
        let mut offsets: Vec<usize> = lines.iter().filter(|line| **line < count).map(|line| self.buffer.line_start(*line)).collect();
        offsets.sort_unstable();
        offsets.dedup();
        if offsets != self.breakpoints {
            self.breakpoint_terms.retain(|offset, _| offsets.binary_search(offset).is_ok());
            self.breakpoints = offsets;
            cx.notify();
        }
    }

    /// The breakpoints that do not stop the program every time: the line of
    /// each, counted from nought, and its terms, in order.
    pub fn breakpoint_terms(&self) -> Vec<(usize, Terms)> {
        let mut terms: Vec<(usize, Terms)> = self
            .breakpoint_terms
            .iter()
            .map(|(offset, terms)| (self.buffer.offset_to_position((*offset).min(self.buffer.len())).line, terms.clone()))
            .collect();
        terms.sort_by_key(|(line, _)| *line);
        terms
    }

    /// The terms of the breakpoint on a line: none, if it has none or
    /// there is no breakpoint there.
    #[cfg(test)]
    pub fn terms_at(&self, line: usize) -> Terms {
        if line >= self.buffer.line_count() {
            return Terms::default();
        }
        self.breakpoint_terms.get(&self.buffer.line_start(line)).cloned().unwrap_or_default()
    }

    /// Gives the breakpoint on a line its terms, putting one there if
    /// there is none.
    pub fn set_terms_at(&mut self, line: usize, terms: Terms, cx: &mut Context<Self>) {
        if self.mode != Mode::Code || line >= self.buffer.line_count() {
            return;
        }
        let start = self.buffer.line_start(line);
        if let Err(index) = self.breakpoints.binary_search(&start) {
            self.breakpoints.insert(index, start);
        }
        let terms = terms.tidied();
        if terms.is_empty() {
            self.breakpoint_terms.remove(&start);
        } else {
            self.breakpoint_terms.insert(start, terms);
        }
        cx.notify();
    }

    /// Gives the breakpoints these terms and no others. Lines without a
    /// breakpoint are passed over.
    pub fn set_breakpoint_terms(&mut self, terms: &[(usize, Terms)], cx: &mut Context<Self>) {
        let count = self.buffer.line_count();
        let wanted: HashMap<usize, Terms> = terms
            .iter()
            .filter(|(line, terms)| *line < count && !terms.is_empty())
            .map(|(line, terms)| (self.buffer.line_start(*line), terms.clone()))
            .filter(|(offset, _)| self.breakpoints.binary_search(offset).is_ok())
            .collect();
        if wanted != self.breakpoint_terms {
            self.breakpoint_terms = wanted;
            cx.notify();
        }
    }

    /// Puts a breakpoint on a line, or takes away the one there.
    pub fn toggle_breakpoint(&mut self, line: usize, cx: &mut Context<Self>) {
        if self.mode != Mode::Code || line >= self.buffer.line_count() {
            return;
        }
        let start = self.buffer.line_start(line);
        match self.breakpoints.binary_search(&start) {
            Ok(index) => {
                self.breakpoints.remove(index);
                self.breakpoint_terms.remove(&start);
            }
            Err(index) => self.breakpoints.insert(index, start),
        }
        cx.notify();
    }

    /// F9: a breakpoint on the line of the cursor, or none any more.
    pub fn toggle_breakpoint_at_cursor(&mut self, cx: &mut Context<Self>) {
        self.toggle_breakpoint(self.buffer.offset_to_position(self.cursor()).line, cx);
    }

    /// The line the program being debugged has stopped at, if it is in
    /// this file.
    pub fn stopped_line(&self) -> Option<usize> {
        let offset = self.stopped?.min(self.buffer.len());
        Some(self.buffer.offset_to_position(offset).line)
    }

    /// Shows that the program has stopped at a line of this file, or that
    /// it no longer has.
    pub fn set_stopped_line(&mut self, line: Option<usize>, cx: &mut Context<Self>) {
        let stopped = line.filter(|line| *line < self.buffer.line_count()).map(|line| self.buffer.line_start(line));
        if stopped != self.stopped {
            self.stopped = stopped;
            cx.notify();
        }
    }

    /// Moves the breakpoints along with edits made one after another, the
    /// text being as the last of them left it.
    pub(super) fn rebase_breakpoints(&mut self, edits: &[(Range<usize>, usize)]) {
        if self.breakpoints.is_empty() && self.stopped.is_none() {
            return;
        }
        let buffer = &self.buffer;
        // A line break typed at the very start of a line pushes the line
        // down, and what marks the line goes with it. That can be told only
        // of a single edit, whose text is there to look at.
        let pushes_down = |edited: &Range<usize>, new_len: usize| {
            edits.len() == 1 && edited.is_empty() && new_len > 0 && buffer.byte(edited.start + new_len - 1) == b'\n'
        };
        let moved = |mut offset: usize| {
            for (edited, new_len) in edits {
                if offset >= edited.end && (offset > edited.start || pushes_down(edited, *new_len)) {
                    offset = offset - edited.len() + new_len;
                } else if offset > edited.start {
                    offset = edited.start;
                }
            }
            let line = buffer.offset_to_position(offset.min(buffer.len())).line;
            buffer.line_start(line)
        };
        let mut breakpoints: Vec<usize> = self.breakpoints.iter().map(|offset| moved(*offset)).collect();
        breakpoints.sort_unstable();
        breakpoints.dedup();
        let stopped = self.stopped.map(moved);
        // Of two breakpoints that came to be on one line, the terms of the
        // upper are kept.
        let mut carried: Vec<(usize, usize)> = self.breakpoint_terms.keys().map(|offset| (*offset, moved(*offset))).collect();
        carried.sort_unstable();
        let mut terms = HashMap::new();
        for (was, now) in carried {
            if let (false, Some(kept)) = (terms.contains_key(&now), self.breakpoint_terms.get(&was)) {
                terms.insert(now, kept.clone());
            }
        }
        self.breakpoints = breakpoints;
        self.breakpoint_terms = terms;
        self.stopped = stopped;
    }
}

#[cfg(test)]
mod tests {
    use gpui::{TestAppContext, VisualTestContext};

    use super::*;

    #[gpui::test]
    fn a_click_on_the_number_of_a_line_sets_a_breakpoint(cx: &mut TestAppContext) {
        let window = cx.add_window(|window, cx| {
            let editor = Editor::new(Buffer::from_text("one\ntwo\nthree\n"), cx);
            window.focus(&editor.focus_handle);
            editor
        });
        let editor = window.root(cx).unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.simulate_resize(size(px(600.), px(200.)));
        cx.run_until_parked();
        let on_second_number = editor.read_with(&cx, |editor, _| {
            let layout = editor.layout.as_ref().unwrap();
            point(layout.bounds.left() + layout.gutter_width * 0.5, layout.text_origin.y + layout.line_height * 1.5)
        });
        cx.simulate_click(on_second_number, gpui::Modifiers::default());
        editor.read_with(&cx, |editor, _| {
            assert_eq!(editor.breakpoint_lines(), [1]);
            // The cursor stays where it was: the click was not on the text.
            assert_eq!(editor.cursor(), 0);
        });
        // The line is drawn with it, and again without once it is clicked away.
        cx.run_until_parked();
        cx.simulate_click(on_second_number, gpui::Modifiers::default());
        editor.read_with(&cx, |editor, _| assert!(editor.breakpoint_lines().is_empty()));
        // F9 does it for the line of the cursor.
        editor.update(&mut cx, |editor, cx| {
            editor.go_to(3, 2, cx);
            editor.toggle_breakpoint_at_cursor(cx);
            assert_eq!(editor.breakpoint_lines(), [2]);
            editor.set_stopped_line(Some(2), cx);
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn breakpoints_stay_with_their_lines(cx: &mut TestAppContext) {
        let editor = cx.new(|cx| Editor::new(Buffer::from_text("one\ntwo\nthree\nfour\n"), cx));
        editor.update(cx, |editor, cx| {
            editor.toggle_breakpoint(1, cx);
            editor.toggle_breakpoint(3, cx);
            editor.toggle_breakpoint(99, cx);
            assert_eq!(editor.breakpoint_lines(), [1, 3]);
            editor.set_stopped_line(Some(3), cx);

            // Lines put in above push them down; typing in their own line does not.
            editor.select_range(0..0, cx);
            editor.insert("zero\nhalf\n", cx);
            assert_eq!(editor.breakpoint_lines(), [3, 5]);
            assert_eq!(editor.stopped_line(), Some(5));
            let two = editor.buffer.line_start(3);
            editor.select_range(two..two, cx);
            editor.insert("// ", cx);
            assert_eq!(editor.breakpoint_lines(), [3, 5]);
            // A line break at the start of the line takes it along.
            let two = editor.buffer.line_start(3);
            editor.select_range(two..two, cx);
            editor.insert("\n", cx);
            assert_eq!(editor.breakpoint_lines(), [4, 6]);
            assert_eq!(editor.buffer.line(4), "// two");

            // Undoing puts them back with the text.
            editor.undo(cx);
            assert_eq!(editor.breakpoint_lines(), [3, 5]);

            // Lines joined keep one breakpoint between them.
            let three = editor.buffer.line_start(4);
            let four = editor.buffer.line_start(5);
            editor.toggle_breakpoint(4, cx);
            assert_eq!(editor.breakpoint_lines(), [3, 4, 5]);
            editor.select_range(three..four, cx);
            editor.insert("", cx);
            assert_eq!(editor.breakpoint_lines(), [3, 4]);

            // Toggling again takes one away, and they can be set as a whole.
            editor.toggle_breakpoint(3, cx);
            assert_eq!(editor.breakpoint_lines(), [4]);
            editor.set_breakpoint_lines(&[2, 0, 2, 400], cx);
            assert_eq!(editor.breakpoint_lines(), [0, 2]);
            editor.set_stopped_line(None, cx);
            assert_eq!(editor.stopped_line(), None);
        });

        // A breakpoint can have terms, which stay with it as it moves and go
        // when it goes.
        editor.update(cx, |editor, cx| {
            let when = |condition: &str| Terms { condition: Some(condition.to_string()), hits: None };
            editor.set_terms_at(2, Terms { condition: Some("  count > 3 ".to_string()), hits: Some(" ".to_string()) }, cx);
            assert_eq!(editor.breakpoint_terms(), [(2, when("count > 3"))]);
            assert_eq!(editor.terms_at(2).describe(), "when count > 3");
            // Terms for a line without a breakpoint put one there.
            editor.set_terms_at(3, Terms { condition: None, hits: Some("5".to_string()) }, cx);
            assert_eq!(editor.breakpoint_lines(), [0, 2, 3]);
            assert_eq!(editor.terms_at(3).describe(), "hit 5");
            editor.select_range(0..0, cx);
            editor.insert("first\n", cx);
            assert_eq!(editor.breakpoint_terms().iter().map(|(line, _)| *line).collect::<Vec<_>>(), [3, 4]);
            editor.undo(cx);
            assert_eq!(editor.breakpoint_terms()[0], (2, when("count > 3")));
            // Blank terms are none; a breakpoint taken away takes its own along.
            editor.set_terms_at(3, Terms::default(), cx);
            assert_eq!(editor.breakpoint_terms().len(), 1);
            assert_eq!(editor.breakpoint_lines(), [0, 2, 3]);
            editor.toggle_breakpoint(2, cx);
            assert!(editor.breakpoint_terms().is_empty() && editor.terms_at(2).is_empty());
            // They can be set as a whole, for the breakpoints there are.
            editor.set_breakpoint_terms(&[(0, when("a")), (1, when("b")), (900, when("c"))], cx);
            assert_eq!(editor.breakpoint_terms(), [(0, when("a"))]);
            editor.set_breakpoint_lines(&[3], cx);
            assert!(editor.breakpoint_terms().is_empty());
        });

        // A message box has none.
        let prompt = cx.new(|cx| Editor::prompt("Say something", cx));
        prompt.update(cx, |prompt, cx| {
            prompt.toggle_breakpoint(0, cx);
            assert!(prompt.breakpoint_lines().is_empty());
        });
    }
}
