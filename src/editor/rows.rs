//! How the text is laid out in rows on screen: one row per line in a file,
//! and in a message box long lines wrapped to the width of the box.

use std::ops::Range;

use crate::buffer::Buffer;
use crate::display::TAB_SIZE;

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) enum Rows {
    /// Every line is one row, however long. Nothing is stored: the buffer
    /// answers for its lines.
    #[default]
    Lines,
    /// The text of each row as a range of the buffer, without line breaks.
    Wrapped(Vec<Range<usize>>),
}

impl Rows {
    /// Rows for `buffer` in which no row is wider than `max_cells` cells.
    /// Lines break after a blank where there is one to break at.
    pub fn wrapped(buffer: &Buffer, max_cells: usize) -> Self {
        let mut rows = Vec::new();
        for line in 0..buffer.line_count() {
            let start = buffer.line_start(line);
            for row in wrap(&buffer.line(line), max_cells.max(1)) {
                rows.push(start + row.start..start + row.end);
            }
        }
        Rows::Wrapped(rows)
    }

    pub fn count(&self, buffer: &Buffer) -> usize {
        match self {
            Rows::Lines => buffer.line_count(),
            Rows::Wrapped(rows) => rows.len(),
        }
    }

    /// The part of the buffer shown in a row.
    pub fn range(&self, buffer: &Buffer, row: usize) -> Range<usize> {
        match self {
            Rows::Lines => buffer.line_start(row)..buffer.line_end(row),
            Rows::Wrapped(rows) => rows[row].clone(),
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
    /// belongs to the row that starts there.
    pub fn row_of(&self, buffer: &Buffer, offset: usize) -> usize {
        match self {
            Rows::Lines => buffer.offset_to_position(offset).line,
            Rows::Wrapped(rows) => rows
                .partition_point(|row| row.start <= offset)
                .saturating_sub(1),
        }
    }

    /// Whether a row is the last of its line, with the line break after it.
    pub fn ends_line(&self, row: usize) -> bool {
        match self {
            Rows::Lines => true,
            Rows::Wrapped(rows) => rows.get(row + 1).is_none_or(|next| next.start != rows[row].end),
        }
    }
}

/// Splits a line into rows of at most `max_cells` cells, as byte ranges of
/// the line.
fn wrap(line: &str, max_cells: usize) -> Vec<Range<usize>> {
    let cells_of = |ch: char| if ch == '\t' { TAB_SIZE } else { 1 };
    let mut rows = Vec::new();
    let mut row_start = 0;
    let mut cells = 0;
    // The place after the last blank of the row, where it could break.
    let mut break_at = None;
    for (index, ch) in line.char_indices() {
        if cells + cells_of(ch) > max_cells && index > row_start {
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
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrapped(line: &str, max_cells: usize) -> Vec<&str> {
        wrap(line, max_cells).into_iter().map(|row| &line[row]).collect()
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
    fn rows_map_offsets_both_ways() {
        let buffer = Buffer::from_text("one two three\n\nlast");
        let rows = Rows::wrapped(&buffer, 8);
        let Rows::Wrapped(ranges) = &rows else {
            panic!("not wrapped");
        };
        assert_eq!(ranges, &[0..8, 8..13, 14..14, 15..19]);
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

        // Unwrapped, the buffer's lines are the rows.
        let lines = Rows::Lines;
        assert_eq!(lines.count(&buffer), 3);
        assert_eq!(lines.range(&buffer, 0), 0..13);
        assert_eq!(lines.row_of(&buffer, 16), 2);
        assert!(lines.ends_line(0));
    }
}
