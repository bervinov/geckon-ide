//! Mapping between buffer columns and what is drawn on screen.
//!
//! A tab is drawn as spaces up to the next tab stop, so a line's displayed
//! text can be longer than its buffer text. Three column kinds are in play:
//! - buffer column: byte offset in the line's buffer text;
//! - display column: byte offset in the tab-expanded text given to the shaper;
//! - visual column: cell count from the line start, used for vertical motion.

use std::borrow::Cow;

pub const TAB_SIZE: usize = 4;

/// How many indent guides each of `lines` gets: one for every step of
/// [`TAB_SIZE`] cells its text is indented by, so that code indented once
/// has one, at the left edge. A blank line carries on the guides that the
/// code above and below it share, and so does not break them.
pub fn indent_guides<T: AsRef<str>>(lines: &[T]) -> Vec<usize> {
    // The indent of each line in cells, or nothing for a blank line.
    let indents: Vec<Option<usize>> = lines
        .iter()
        .map(|line| {
            let mut cells = 0;
            for ch in line.as_ref().chars() {
                match ch {
                    ' ' => cells += 1,
                    '\t' => cells += TAB_SIZE - cells % TAB_SIZE,
                    '\n' | '\r' => break,
                    _ => return Some(cells),
                }
            }
            None
        })
        .collect();
    // For blank lines: the indent of the nearest code below.
    let mut below = vec![None; indents.len()];
    let mut next = None;
    for (index, indent) in indents.iter().enumerate().rev() {
        next = indent.or(next);
        below[index] = next;
    }
    let mut above = None;
    let mut guides = Vec::with_capacity(indents.len());
    for (index, indent) in indents.iter().enumerate() {
        let cells = match indent {
            Some(cells) => {
                above = Some(*cells);
                *cells
            }
            None => match (above, below[index]) {
                (Some(above), Some(below)) => above.min(below),
                (one, other) => one.or(other).unwrap_or(0),
            },
        };
        guides.push(cells.div_ceil(TAB_SIZE));
    }
    guides
}

struct Segment {
    /// Byte offset of the char in the buffer text.
    column: usize,
    /// Byte offset of the char in the expanded text.
    display: usize,
    /// Cell offset of the char from the line start.
    visual: usize,
    /// Bytes the char takes in the expanded text.
    display_len: usize,
    /// Cells the char takes on screen.
    cells: usize,
    is_tab: bool,
}

fn segments(line: &str) -> impl Iterator<Item = Segment> + '_ {
    let mut display = 0;
    let mut visual = 0;
    line.char_indices().map(move |(column, ch)| {
        let is_tab = ch == '\t';
        let cells = if is_tab { TAB_SIZE - visual % TAB_SIZE } else { 1 };
        let display_len = if is_tab { cells } else { ch.len_utf8() };
        let segment = Segment {
            column,
            display,
            visual,
            display_len,
            cells,
            is_tab,
        };
        display += display_len;
        visual += cells;
        segment
    })
}

/// The line as it is drawn: every tab replaced by spaces up to the next tab stop.
pub fn expand_tabs(line: &str) -> Cow<'_, str> {
    if !line.contains('\t') {
        return Cow::Borrowed(line);
    }
    let mut expanded = String::with_capacity(line.len() + TAB_SIZE);
    for (segment, ch) in segments(line).zip(line.chars()) {
        if segment.is_tab {
            expanded.extend(std::iter::repeat_n(' ', segment.cells));
        } else {
            expanded.push(ch);
        }
    }
    Cow::Owned(expanded)
}

/// Splits the drawn line into runs of chars that share a style, where
/// `style` gives the style of the char at a buffer column. Each run is the
/// number of bytes it takes in the tab-expanded text, and its style.
pub fn runs<S: PartialEq>(line: &str, mut style: impl FnMut(usize) -> S) -> Vec<(usize, S)> {
    let mut runs: Vec<(usize, S)> = Vec::new();
    for segment in segments(line) {
        let style = style(segment.column);
        match runs.last_mut() {
            Some((len, last)) if *last == style => *len += segment.display_len,
            _ => runs.push((segment.display_len, style)),
        }
    }
    runs
}

pub fn to_display_column(line: &str, column: usize) -> usize {
    let mut end = 0;
    for segment in segments(line) {
        if segment.column >= column {
            return segment.display;
        }
        end = segment.display + segment.display_len;
    }
    end
}

/// Buffer column for a display column; a hit inside a tab snaps to its nearer edge.
pub fn from_display_column(line: &str, display_column: usize) -> usize {
    for segment in segments(line) {
        if display_column < segment.display + segment.display_len {
            let past_middle = (display_column - segment.display) * 2 >= segment.display_len;
            return if segment.is_tab && past_middle {
                segment.column + 1
            } else {
                segment.column
            };
        }
    }
    line.len()
}

pub fn to_visual_column(line: &str, column: usize) -> usize {
    let mut end = 0;
    for segment in segments(line) {
        if segment.column >= column {
            return segment.visual;
        }
        end = segment.visual + segment.cells;
    }
    end
}

/// Buffer column at a visual column, clamped to the line end.
pub fn from_visual_column(line: &str, visual_column: usize) -> usize {
    for segment in segments(line) {
        if visual_column < segment.visual + segment.cells {
            return segment.column;
        }
    }
    line.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indent_guides_follow_the_code_and_run_through_blank_lines() {
        let code = [
            "fn main() {",
            "    if on {",
            "        go();",
            "",
            "        stop();",
            "    }",
            "   ",
            "\twith_a_tab();",
            "  \t  odd();",
            "}",
            "",
        ];
        // One guide for each step of four cells the text goes past; the
        // blank lines take what the code around them has in common.
        assert_eq!(indent_guides(&code), [0, 1, 2, 2, 2, 1, 1, 1, 2, 0, 0]);
        assert_eq!(indent_guides(&["", "    a", ""]), [1, 1, 1]);
        assert_eq!(indent_guides(&["", "  "]), [0, 0]);
        assert_eq!(indent_guides::<&str>(&[]), Vec::<usize>::new());
    }

    #[test]
    fn tabs_expand_to_the_next_stop() {
        assert_eq!(expand_tabs("ab"), "ab");
        assert_eq!(expand_tabs("\tx"), "    x");
        assert_eq!(expand_tabs("ab\tx"), "ab  x");
        assert_eq!(expand_tabs("abcd\tx"), "abcd    x");
    }

    #[test]
    fn display_columns_account_for_tabs_and_wide_bytes() {
        let line = "я\tb";
        // "я" is two bytes and one cell, so the tab fills three cells.
        assert_eq!(expand_tabs(line), "я   b");
        assert_eq!(to_display_column(line, 0), 0);
        assert_eq!(to_display_column(line, 2), 2);
        assert_eq!(to_display_column(line, 3), 5);
        assert_eq!(to_display_column(line, 4), 6);
        assert_eq!(from_display_column(line, 5), 3);
        assert_eq!(from_display_column(line, 99), line.len());
    }

    #[test]
    fn runs_are_measured_in_the_expanded_text() {
        // "я" is two bytes; the tab after "яb" fills two cells.
        let line = "яb\tcd";
        let is_tail = |column: usize| column >= 4;
        assert_eq!(runs(line, is_tail), [(5, false), (2, true)]);
        assert_eq!(runs(line, |_| ()), [(expand_tabs(line).len(), ())]);
        assert_eq!(runs("", |_| ()), []);
    }

    #[test]
    fn a_hit_inside_a_tab_snaps_to_the_nearer_edge() {
        let line = "\tx";
        assert_eq!(from_display_column(line, 0), 0);
        assert_eq!(from_display_column(line, 1), 0);
        assert_eq!(from_display_column(line, 2), 1);
        assert_eq!(from_display_column(line, 3), 1);
        assert_eq!(from_display_column(line, 4), 1);
    }

    #[test]
    fn visual_columns_round_trip() {
        let line = "я\tb";
        assert_eq!(to_visual_column(line, 3), 4);
        assert_eq!(from_visual_column(line, 4), 3);
        // A visual column inside the tab resolves to the tab itself.
        assert_eq!(from_visual_column(line, 2), 2);
        assert_eq!(from_visual_column(line, 99), line.len());
        assert_eq!(to_visual_column(line, line.len()), 5);
    }
}
