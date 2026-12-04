//! What saving a file puts right in it: blanks left at the ends of lines, and
//! a last line that is not ended, or is followed by empty ones.

use std::ops::Range;
use std::path::Path;

/// Files in which a blank at the end of a line means something: two of them
/// break a line in Markdown, and one is an empty line of context in a patch.
const LINE_ENDS_KEPT_IN: [&str; 5] = ["md", "markdown", "mdx", "diff", "patch"];

/// Whether the ends of the lines of the file at `path` are left as they are.
pub fn keeps_line_ends(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| LINE_ENDS_KEPT_IN.iter().any(|kept| extension.eq_ignore_ascii_case(kept)))
}

/// The edits that tidy `text`, in order and apart from one another: spaces
/// and tabs at the ends of lines go, unless `keep_line_ends`, and the text
/// ends with one line break of the kind it uses. A text with nothing in it
/// but blanks is left alone.
pub fn edits(text: &str, keep_line_ends: bool) -> Vec<(Range<usize>, String)> {
    let is_break = |ch: char| ch == '\n' || ch == '\r';
    let is_blank = |ch: char| ch == ' ' || ch == '\t';
    let body = if keep_line_ends {
        text.trim_end_matches(is_break)
    } else {
        text.trim_end_matches(|ch| is_break(ch) || is_blank(ch))
    };
    if body.trim().is_empty() {
        return Vec::new();
    }
    let mut edits = Vec::new();
    if !keep_line_ends {
        let mut start = 0;
        for line in body.split('\n') {
            let line_end = start + line.len();
            let content = line.strip_suffix('\r').unwrap_or(line);
            let kept = content.trim_end_matches(is_blank).len();
            if kept < content.len() {
                edits.push((start + kept..start + content.len(), String::new()));
            }
            start = line_end + 1;
        }
    }
    let ending = if text.contains("\r\n") { "\r\n" } else { "\n" };
    if &text[body.len()..] != ending {
        edits.push((body.len()..text.len(), ending.to_string()));
    }
    edits
}

/// Where `offset` is once `edits`, given in order, have been made: it stays
/// on the text it was on, and one inside replaced text goes no further into
/// the replacement than it was into what was replaced.
pub fn carried(offset: usize, edits: &[(Range<usize>, String)]) -> usize {
    let mut removed = 0;
    let mut added = 0;
    for (range, text) in edits {
        if range.start >= offset {
            // What is put in right at the place goes after it: a cursor at
            // the end of the last line is not taken to a new one.
            break;
        } else if range.end <= offset {
            removed += range.len();
            added += text.len();
        } else {
            return range.start + added - removed + text.len().min(offset - range.start);
        }
    }
    offset + added - removed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tidied(text: &str, keep_line_ends: bool) -> String {
        let mut tidy = text.to_string();
        for (range, replacement) in edits(text, keep_line_ends).into_iter().rev() {
            tidy.replace_range(range, &replacement);
        }
        tidy
    }

    #[test]
    fn blanks_at_line_ends_go_and_the_text_ends_with_one_line_break() {
        assert_eq!(tidied("fn main() {  \n\tlet a = 1;\t\n    \n}", false), "fn main() {\n\tlet a = 1;\n\n}\n");
        assert_eq!(tidied("one\ntwo\n\n\n", false), "one\ntwo\n");
        assert_eq!(tidied("one\ntwo \n  \n\t\n", false), "one\ntwo\n");
        // What is tidy already is not touched.
        assert!(edits("one\n  two\n", false).is_empty());
        assert!(edits("", false).is_empty());
        // Nor is a text of nothing but blanks.
        assert!(edits("  \n\n", false).is_empty());
        // Blanks inside a line and at its start are the author's.
        assert_eq!(tidied("  a  b  \n", false), "  a  b\n");
        assert_eq!(tidied("привет \nмир", false), "привет\nмир\n");
    }

    #[test]
    fn the_line_breaks_stay_of_the_kind_the_text_uses() {
        assert_eq!(tidied("one \r\ntwo\t\r\n", false), "one\r\ntwo\r\n");
        assert_eq!(tidied("one\r\ntwo", false), "one\r\ntwo\r\n");
        assert_eq!(tidied("one\r\ntwo\r\n\r\n", false), "one\r\ntwo\r\n");
    }

    #[test]
    fn line_ends_are_kept_where_they_mean_something() {
        assert!(keeps_line_ends(Path::new("notes/README.md")));
        assert!(keeps_line_ends(Path::new("fix.PATCH")));
        assert!(!keeps_line_ends(Path::new("src/main.rs")));
        assert!(!keeps_line_ends(Path::new("Makefile")));
        // The last line is still ended, once.
        assert_eq!(tidied("a line  \nbroken", true), "a line  \nbroken\n");
        assert_eq!(tidied("a line  \n\n\n", true), "a line  \n");
        assert!(edits("a line  \n", true).is_empty());
    }

    #[test]
    fn a_place_in_the_text_is_carried_through_the_edits() {
        let text = "one  \ntwo  \n\n";
        let edits = edits(text, false);
        assert_eq!(tidied(text, false), "one\ntwo\n");
        // Before any edit, and on text between edits.
        assert_eq!(carried(2, &edits), 2);
        assert_eq!(carried(7, &edits), 5);
        // Inside blanks that went: back to where the line now ends.
        assert_eq!(carried(4, &edits), 3);
        assert_eq!(carried(5, &edits), 3);
        // At the very end: the end of the tidy text.
        assert_eq!(carried(text.len(), &edits), "one\ntwo\n".len());
        // The end of a last line stays the end of that line when a line
        // break is put after it.
        assert_eq!(carried(3, &super::edits("one", false)), 3);
    }
}
