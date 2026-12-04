//! How the text is laid out in rows on screen: one row per line in a file,
//! less the lines that are folded away; or, in a message box and in a file
//! that wraps its lines, as many rows to a line as its length takes.

use std::ops::Range;
use std::rc::Rc;

use crate::buffer::Buffer;
use crate::display::{self, TAB_SIZE};

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) enum Rows {
    /// Every line is one row, however long. Nothing is stored: the buffer
    /// answers for its lines.
    #[default]
    Lines,
    /// Lines longer than the view is wide take several rows. Shared with
    /// the frame being drawn, which costs nothing to hand over.
    Wrapped(Rc<Wrapped>),
    /// Every line is one row, but for the lines folded away: the ranges of
    /// lines not shown, in order and apart, none of them from the first line.
    Folded(Vec<Range<usize>>),
}

/// The rows of a text whose long lines are wrapped.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Wrapped {
    /// The text of each row as a range of the buffer, without line breaks.
    pub rows: Vec<Range<usize>>,
    /// The line each row is part of.
    lines: Vec<usize>,
    /// How many cells in from the left edge each row starts: none for the
    /// first row of a line, and for the rest as far as the line is indented.
    indents: Vec<u32>,
    /// The lines folded away, which have no rows: ranges of lines in order
    /// and apart, none of them from the first line.
    hidden: Vec<Range<usize>>,
    /// No row is wider than this many cells.
    max_cells: usize,
}

impl Wrapped {
    /// Adds the rows of `lines`, of which `first_start` is where the first
    /// starts. Lines break after a blank where there is one to break at.
    fn lay(&mut self, buffer: &Buffer, lines: Range<usize>, first_start: usize) {
        let mut start = first_start;
        let mut hidden = self.hidden.iter().skip_while(|hidden| hidden.end <= lines.start).peekable();
        for (line, with_ending) in (lines.start..lines.end).zip(buffer.lines_from(lines.start)) {
            let text = with_ending.trim_end_matches(['\n', '\r']);
            while hidden.next_if(|hidden| hidden.end <= line).is_some() {}
            if hidden.peek().is_none_or(|hidden| hidden.start > line) {
                // Most lines are short, and are told so without a look at
                // what is in them.
                if text.len() <= self.max_cells && !text.contains('\t') {
                    self.rows.push(start..start + text.len());
                    self.lines.push(line);
                    self.indents.push(0);
                } else {
                    let (rows, indent) = wrap(text, self.max_cells);
                    for (index, row) in rows.into_iter().enumerate() {
                        self.rows.push(start + row.start..start + row.end);
                        self.lines.push(line);
                        self.indents.push(if index == 0 { 0 } else { indent as u32 });
                    }
                }
            }
            start += with_ending.len();
        }
    }

    /// Brings the rows in line with a text in which `edited` was replaced
    /// by `new_len` bytes, `buffer` being the text after that. Only the
    /// lines the edit touched are wrapped anew; the rows under them move
    /// along. For a text with nothing folded away.
    pub fn edited(&mut self, buffer: &Buffer, edited: &Range<usize>, new_len: usize) {
        debug_assert!(self.hidden.is_empty());
        let row_at = |offset: usize| self.rows.partition_point(|row| row.start <= offset).saturating_sub(1);
        let first_line = self.lines[row_at(edited.start)];
        let last_line = self.lines[row_at(edited.end)];
        let from = self.lines.partition_point(|line| *line < first_line);
        let to = self.lines.partition_point(|line| *line <= last_line);
        let first_start = buffer.line_start(first_line);
        let new_last_line = buffer.offset_to_position(edited.start + new_len).line;

        let moved = new_len as isize - edited.len() as isize;
        let lines_added = new_last_line as isize - last_line as isize;
        let mut below = Wrapped {
            rows: self.rows.split_off(to),
            lines: self.lines.split_off(to),
            indents: self.indents.split_off(to),
            ..Wrapped::default()
        };
        if moved != 0 {
            for row in &mut below.rows {
                *row = (row.start as isize + moved) as usize..(row.end as isize + moved) as usize;
            }
        }
        if lines_added != 0 {
            for line in &mut below.lines {
                *line = (*line as isize + lines_added) as usize;
            }
        }
        self.rows.truncate(from);
        self.lines.truncate(from);
        self.indents.truncate(from);
        self.lay(buffer, first_line..new_last_line + 1, first_start);
        self.rows.append(&mut below.rows);
        self.lines.append(&mut below.lines);
        self.indents.append(&mut below.indents);
    }

    /// Whether `line` is folded away.
    fn hides(&self, line: usize) -> bool {
        let at = self.hidden.partition_point(|hidden| hidden.end <= line);
        self.hidden.get(at).is_some_and(|hidden| hidden.start <= line)
    }
}

impl Rows {
    /// Rows for `buffer` in which no row is wider than `max_cells` cells,
    /// and the lines in `hidden` have none.
    pub fn wrapped(buffer: &Buffer, max_cells: usize, hidden: Vec<Range<usize>>) -> Self {
        let mut wrapped = Wrapped {
            hidden,
            max_cells: max_cells.max(1),
            ..Wrapped::default()
        };
        wrapped.lay(buffer, 0..buffer.line_count(), 0);
        Rows::Wrapped(Rc::new(wrapped))
    }

    pub fn count(&self, buffer: &Buffer) -> usize {
        match self {
            Rows::Lines => buffer.line_count(),
            Rows::Wrapped(wrapped) => wrapped.rows.len(),
            Rows::Folded(hidden) => buffer.line_count() - hidden.iter().map(Range::len).sum::<usize>(),
        }
    }

    /// The line of the file a row shows, for the number beside it.
    pub fn line(&self, row: usize) -> usize {
        let hidden = match self {
            Rows::Lines => return row,
            Rows::Wrapped(wrapped) => return wrapped.lines[row],
            Rows::Folded(hidden) => hidden,
        };
        let mut line = row;
        for hidden in hidden {
            if hidden.start > line {
                break;
            }
            line += hidden.len();
        }
        line
    }

    /// The rows a line of the file is shown in, unless it is folded away.
    pub fn rows_of_line(&self, line: usize) -> Option<Range<usize>> {
        let hidden = match self {
            Rows::Lines => return Some(line..line + 1),
            Rows::Wrapped(wrapped) => {
                let first = wrapped.lines.partition_point(|shown| *shown < line);
                let end = wrapped.lines.partition_point(|shown| *shown <= line);
                return (first < end).then_some(first..end);
            }
            Rows::Folded(hidden) => hidden,
        };
        let mut above = 0;
        for hidden in hidden {
            if hidden.end <= line {
                above += hidden.len();
            } else if hidden.start <= line {
                return None;
            } else {
                break;
            }
        }
        Some(line - above..line - above + 1)
    }

    /// Whether a row is the first of its line, with the number beside it.
    pub fn starts_line(&self, row: usize) -> bool {
        match self {
            Rows::Lines | Rows::Folded(_) => true,
            Rows::Wrapped(wrapped) => row == 0 || wrapped.lines[row - 1] != wrapped.lines[row],
        }
    }

    /// How many cells in from the left edge of the text a row starts: the
    /// rest of a wrapped line is set in as far as the line is indented.
    pub fn indent(&self, row: usize) -> usize {
        match self {
            Rows::Lines | Rows::Folded(_) => 0,
            Rows::Wrapped(wrapped) => wrapped.indents.get(row).map_or(0, |indent| *indent as usize),
        }
    }

    /// Whether lines are folded away under `line`.
    pub fn line_heads_fold(&self, line: usize) -> bool {
        match self {
            Rows::Lines => false,
            Rows::Wrapped(wrapped) => wrapped.hides(line + 1) && !wrapped.hides(line),
            Rows::Folded(hidden) => hidden.binary_search_by_key(&(line + 1), |hidden| hidden.start).is_ok(),
        }
    }

    /// Whether lines are folded away under a row: under the line it shows,
    /// if it is the last row of that line.
    pub fn heads_fold(&self, row: usize) -> bool {
        match self {
            Rows::Lines => false,
            _ => self.ends_line(row) && self.line_heads_fold(self.line(row)),
        }
    }

    /// The part of the buffer shown in a row.
    pub fn range(&self, buffer: &Buffer, row: usize) -> Range<usize> {
        match self {
            Rows::Lines => buffer.line_start(row)..buffer.line_end(row),
            Rows::Wrapped(wrapped) => wrapped.rows[row].clone(),
            Rows::Folded(_) => {
                let line = self.line(row);
                buffer.line_start(line)..buffer.line_end(line)
            }
        }
    }

    /// Where a row starts in the buffer; the end of the text for the row
    /// after the last.
    pub fn start(&self, buffer: &Buffer, row: usize) -> usize {
        if row < self.count(buffer) {
            self.range(buffer, row).start
        } else {
            buffer.len()
        }
    }

    /// The row an offset is shown in. An offset where a line was wrapped
    /// belongs to the row that starts there, and one in what is folded away
    /// to the last row of the line that heads it.
    pub fn row_of(&self, buffer: &Buffer, offset: usize) -> usize {
        match self {
            Rows::Lines => buffer.offset_to_position(offset).line,
            Rows::Wrapped(wrapped) => wrapped
                .rows
                .partition_point(|row| row.start <= offset)
                .saturating_sub(1),
            // What is folded away is found on the line that heads it.
            Rows::Folded(hidden) => {
                let line = buffer.offset_to_position(offset).line;
                let mut above = 0;
                for hidden in hidden {
                    if hidden.end <= line {
                        above += hidden.len();
                    } else if hidden.start <= line {
                        return hidden.start - 1 - above;
                    } else {
                        break;
                    }
                }
                line - above
            }
        }
    }

    /// Whether a row is the last of its line, with the line break after it.
    pub fn ends_line(&self, row: usize) -> bool {
        match self {
            Rows::Lines | Rows::Folded(_) => true,
            Rows::Wrapped(wrapped) => {
                let rows = &wrapped.rows;
                rows.get(row + 1).is_none_or(|next| next.start != rows[row].end)
            }
        }
    }
}

/// Splits a line into rows of at most `max_cells` cells, as byte ranges of
/// the line, and tells how many cells in the rows after the first are set:
/// as far as the line is indented, so that what is carried over stays under
/// its own code, but never more than half the width.
fn wrap(line: &str, max_cells: usize) -> (Vec<Range<usize>>, usize) {
    let cells_of = |ch: char| if ch == '\t' { TAB_SIZE } else { 1 };
    let indented = line.len() - line.trim_start_matches([' ', '\t']).len();
    let indent = display::to_visual_column(line, indented).min(max_cells / 2);
    let mut rows = Vec::new();
    let mut row_start = 0;
    let mut cells = 0;
    // The place after the last blank of the row, where it could break.
    let mut break_at = None;
    for (index, ch) in line.char_indices() {
        let room = if rows.is_empty() { max_cells } else { max_cells - indent };
        if cells + cells_of(ch) > room && index > row_start {
            // Without a blank the row breaks wherever it runs out.
            let end = break_at.unwrap_or(index);
            rows.push(row_start..end);
            cells = line[end..index].chars().map(cells_of).sum();
            row_start = end;
            break_at = None;
        }
        cells += cells_of(ch);
        if ch.is_whitespace() {
            break_at = Some(index + ch.len_utf8());
        }
    }
    rows.push(row_start..line.len());
    (rows, indent)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrapped(line: &str, max_cells: usize) -> Vec<&str> {
        wrap(line, max_cells).0.into_iter().map(|row| &line[row]).collect()
    }

    #[test]
    fn long_lines_break_after_blanks() {
        assert_eq!(wrapped("the quick brown fox", 10), ["the quick ", "brown fox"]);
        assert_eq!(wrapped("short", 10), ["short"]);
        assert_eq!(wrapped("", 10), [""]);
        // A word longer than the row is cut where the row ends.
        assert_eq!(wrapped("abcdefghijklmno", 6), ["abcdef", "ghijkl", "mno"]);
        assert_eq!(wrapped("ab cdefghijkl", 6), ["ab ", "cdefgh", "ijkl"]);
        // Cells are counted in characters, not bytes.
        assert_eq!(wrapped("привет мир как дела", 11), ["привет мир ", "как дела"]);
    }

    #[test]
    fn what_is_carried_over_keeps_the_indent_of_its_line() {
        // The rows after the first are narrower by the indent they are set in by.
        let line = "    call(first, second, third)";
        assert_eq!(wrap(line, 16), (vec![0..16, 16..24, 24..30], 4));
        assert_eq!(wrapped(line, 16), ["    call(first, ", "second, ", "third)"]);
        // Unindented, the two last would have shared a row.
        assert_eq!(wrapped(line.trim_start(), 16), ["call(first, ", "second, third)"]);
        // A tab counts for the cells it takes.
        assert_eq!(wrap("\tone two three four", 12).1, 4);
        // A line indented deeper than half the width is set in by half.
        assert_eq!(wrap("            deep in the code", 16).1, 8);
        assert_eq!(wrap("no indent to keep here", 10).1, 0);

        let buffer = Buffer::from_text("top\n    call(first, second, third)\nend");
        let rows = Rows::wrapped(&buffer, 16, Vec::new());
        let indents: Vec<usize> = (0..rows.count(&buffer)).map(|row| rows.indent(row)).collect();
        assert_eq!(indents, [0, 0, 4, 4, 0]);
        assert_eq!(Rows::Lines.indent(1), 0);
    }

    #[test]
    fn rows_map_offsets_both_ways() {
        let buffer = Buffer::from_text("one two three\n\nlast");
        let rows = Rows::wrapped(&buffer, 8, Vec::new());
        let Rows::Wrapped(wrapped) = &rows else {
            panic!("not wrapped");
        };
        assert_eq!(wrapped.rows, [0..8, 8..13, 14..14, 15..19]);
        assert_eq!(rows.count(&buffer), 4);
        // An offset at the wrap belongs to the row that starts there; one at
        // the end of a line stays on that line.
        assert_eq!(rows.row_of(&buffer, 7), 0);
        assert_eq!(rows.row_of(&buffer, 8), 1);
        assert_eq!(rows.row_of(&buffer, 13), 1);
        assert_eq!(rows.row_of(&buffer, 14), 2);
        assert_eq!(rows.row_of(&buffer, 19), 3);
        assert_eq!((rows.ends_line(0), rows.ends_line(1), rows.ends_line(3)), (false, true, true));
        assert_eq!(rows.start(&buffer, 4), buffer.len());

        // The rows know their lines, and the lines their rows.
        let lines: Vec<usize> = (0..4).map(|row| rows.line(row)).collect();
        assert_eq!(lines, [0, 0, 1, 2]);
        assert_eq!((rows.rows_of_line(0), rows.rows_of_line(2), rows.rows_of_line(3)), (Some(0..2), Some(3..4), None));
        let starts: Vec<bool> = (0..4).map(|row| rows.starts_line(row)).collect();
        assert_eq!(starts, [true, false, true, true]);
        assert!(!rows.heads_fold(1));

        // Unwrapped, the buffer's lines are the rows.
        let lines = Rows::Lines;
        assert_eq!(lines.count(&buffer), 3);
        assert_eq!(lines.range(&buffer, 0), 0..13);
        assert_eq!(lines.row_of(&buffer, 16), 2);
        assert!(lines.ends_line(0) && lines.starts_line(1));
        assert_eq!(lines.rows_of_line(1), Some(1..2));
    }

    #[test]
    fn folded_lines_take_no_rows() {
        let buffer = Buffer::from_text("zero\none\ntwo\nthree\nfour\nfive\nsix");
        // Lines 1 and 2 are folded under line 0, and line 5 under line 4.
        let rows = Rows::Folded(vec![1..3, 5..6]);
        assert_eq!(rows.count(&buffer), 4);
        let shown: Vec<usize> = (0..4).map(|row| rows.line(row)).collect();
        assert_eq!(shown, [0, 3, 4, 6]);
        let texts: Vec<String> = (0..4).map(|row| buffer.slice(rows.range(&buffer, row))).collect();
        assert_eq!(texts, ["zero", "three", "four", "six"]);
        let rows_of: Vec<Option<usize>> = (0..7).map(|line| Some(rows.rows_of_line(line)?.start)).collect();
        assert_eq!(rows_of, [Some(0), None, None, Some(1), Some(2), None, Some(3)]);
        // A place in a folded line is on the row of the line that heads it.
        assert_eq!(rows.row_of(&buffer, buffer.line_start(2) + 1), 0);
        assert_eq!(rows.row_of(&buffer, buffer.line_start(3)), 1);
        assert_eq!(rows.row_of(&buffer, buffer.line_start(5)), 2);
        assert_eq!(rows.row_of(&buffer, buffer.len()), 3);
        let heads: Vec<bool> = (0..4).map(|row| rows.heads_fold(row)).collect();
        assert_eq!(heads, [true, false, true, false]);
        assert_eq!(rows.start(&buffer, 4), buffer.len());
        assert!(rows.ends_line(0));
    }

    #[test]
    fn wrapped_rows_leave_out_what_is_folded_away() {
        let buffer = Buffer::from_text("zero is long\n  one\n  two is long\nthree\nfour is long");
        // Lines 1 and 2 are folded under line 0.
        let rows = Rows::wrapped(&buffer, 8, vec![1..3]);
        let texts: Vec<String> = (0..rows.count(&buffer)).map(|row| buffer.slice(rows.range(&buffer, row))).collect();
        assert_eq!(texts, ["zero is ", "long", "three", "four is ", "long"]);
        let lines: Vec<usize> = (0..5).map(|row| rows.line(row)).collect();
        assert_eq!(lines, [0, 0, 3, 4, 4]);
        // The fold is under the last row of the line that heads it, and a
        // place in it is found there.
        let heads: Vec<bool> = (0..5).map(|row| rows.heads_fold(row)).collect();
        assert_eq!(heads, [false, true, false, false, false]);
        assert!(rows.line_heads_fold(0) && !rows.line_heads_fold(1) && !rows.line_heads_fold(3));
        assert_eq!(rows.row_of(&buffer, buffer.line_start(2) + 3), 1);
        assert_eq!(rows.row_of(&buffer, buffer.line_start(3)), 2);
        assert_eq!((rows.rows_of_line(0), rows.rows_of_line(1), rows.rows_of_line(4)), (Some(0..2), None, Some(3..5)));
        assert!(rows.ends_line(1) && !rows.ends_line(3));
    }

    /// A small generator of numbers that look random and are the same on
    /// every run.
    fn sequence(mut seed: u64) -> impl FnMut(usize) -> usize {
        move |below| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % below
        }
    }

    #[test]
    fn rows_brought_up_to_date_after_an_edit_are_those_laid_anew() {
        let mut next = sequence(7);
        let pieces = ["word ", "longerword ", "\n", "\n\n", "\t", "x", "привет ", "  ", "a_very_long_name_without_blanks"];
        let mut buffer = Buffer::from_text("fn main() {\n    let value = compute(first, second);\n}\n");
        let Rows::Wrapped(mut kept) = Rows::wrapped(&buffer, 12, Vec::new()) else {
            panic!("not wrapped");
        };
        for step in 0..600 {
            // A stretch between two character boundaries is replaced.
            let text = buffer.text();
            let boundaries: Vec<usize> = text.char_indices().map(|(index, _)| index).chain([text.len()]).collect();
            let start = boundaries[next(boundaries.len())];
            let reach = boundaries.iter().filter(|at| **at >= start && **at <= start + 12).count();
            let end = boundaries[boundaries.iter().position(|at| *at == start).unwrap() + next(reach)];
            let new: String = (0..next(4)).map(|_| pieces[next(pieces.len())]).collect();
            buffer.replace(start..end, &new);
            Rc::make_mut(&mut kept).edited(&buffer, &(start..end), new.len());
            let anew = Rows::wrapped(&buffer, 12, Vec::new());
            assert_eq!(Rows::Wrapped(kept.clone()), anew, "step {step}: {start}..{end} became {new:?}");
        }
    }

    /// What wrapping costs in a long file: laying every row anew, and
    /// bringing the rows up to date after one edit.
    /// `cargo test --release wrapping_a_long_file -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn wrapping_a_long_file() {
        let line = "    let value = compute(first_argument, second_argument) + another_call(third, fourth); // and a note\n";
        let mut buffer = Buffer::from_text(&format!("fn short() {{}}\n{line}").repeat(17_500));
        let started = std::time::Instant::now();
        let Rows::Wrapped(mut rows) = Rows::wrapped(&buffer, 80, Vec::new()) else {
            panic!("not wrapped");
        };
        println!("{} lines laid in {} rows anew: {:?}", buffer.line_count(), rows.rows.len(), started.elapsed());
        let at = buffer.line_start(17_000) + 20;
        let mut spent = std::time::Duration::ZERO;
        for step in 0..200 {
            buffer.replace(at + step..at + step, "x");
            let started = std::time::Instant::now();
            Rc::make_mut(&mut rows).edited(&buffer, &(at + step..at + step), 1);
            spent += started.elapsed();
        }
        println!("after one edit: {:?}", spent / 200);
        assert_eq!(Rows::Wrapped(rows), Rows::wrapped(&buffer, 80, Vec::new()));
    }
}
