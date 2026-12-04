//! Edits the model asks for: where they apply, and how they are shown.

use std::ops::Range;

use serde_json::Value;

#[derive(Debug, PartialEq)]
pub struct EditRequest {
    pub old_text: String,
    pub new_text: String,
}

impl EditRequest {
    /// Reads the tool input. The error text is written for the model, which
    /// gets it back as the tool result and can correct the call.
    pub fn parse(input: &Value) -> Result<Self, String> {
        let (Some(old_text), Some(new_text)) =
            (input["old_text"].as_str(), input["new_text"].as_str())
        else {
            return Err("edit_file needs two string fields: old_text and new_text.".into());
        };
        if old_text == new_text {
            return Err("old_text and new_text are identical, so there is nothing to change.".into());
        }
        Ok(Self {
            old_text: old_text.to_string(),
            new_text: new_text.to_string(),
        })
    }
}

/// Finds the one place in `text` an edit replaces. The error text is written
/// for the model.
pub fn locate(text: &str, old_text: &str) -> Result<Range<usize>, String> {
    if old_text.is_empty() {
        return if text.is_empty() {
            Ok(0..0)
        } else {
            Err("old_text is empty but the file is not. Quote the text to replace.".into())
        };
    }
    let mut matches = text.match_indices(old_text);
    let Some((start, _)) = matches.next() else {
        return Err(
            "old_text was not found in the file. It must match the current file exactly, \
             including whitespace and indentation."
                .into(),
        );
    };
    if matches.next().is_some() {
        let count = text.matches(old_text).count();
        return Err(format!(
            "old_text matches {count} places in the file. Include more of the surrounding \
             lines so that it matches exactly one."
        ));
    }
    Ok(start..start + old_text.len())
}

/// Where `range` ends up after `edited` was replaced by text of `new_len`
/// bytes. Text inserted right at either edge of `range` stays outside it; a
/// range the edit swallowed collapses to empty.
pub fn rebase(range: &Range<usize>, edited: &Range<usize>, new_len: usize) -> Range<usize> {
    let shift = |offset: usize| offset - edited.len() + new_len;
    let start = if range.start >= edited.end {
        shift(range.start)
    } else if range.start <= edited.start {
        range.start
    } else {
        edited.start + new_len
    };
    let end = if range.end <= edited.start {
        range.end
    } else if range.end >= edited.end {
        shift(range.end)
    } else {
        edited.start
    };
    start..end.max(start)
}

/// The one stretch in which `old` and `new` differ: what to replace in `old`,
/// and the part of `new` to put there. `None` when the texts are the same.
/// Replacing just that leaves the rest of a file, and the cursor in it, alone.
pub fn difference(old: &str, new: &str) -> Option<(Range<usize>, Range<usize>)> {
    if old == new {
        return None;
    }
    let (old_bytes, new_bytes) = (old.as_bytes(), new.as_bytes());
    let mut prefix = old_bytes.iter().zip(new_bytes).take_while(|(a, b)| a == b).count();
    while !old.is_char_boundary(prefix) {
        prefix -= 1;
    }
    let most = old.len().min(new.len()) - prefix;
    let mut suffix = old_bytes
        .iter()
        .rev()
        .zip(new_bytes.iter().rev())
        .take(most)
        .take_while(|(a, b)| a == b)
        .count();
    while !old.is_char_boundary(old.len() - suffix) {
        suffix -= 1;
    }
    Some((prefix..old.len() - suffix, prefix..new.len() - suffix))
}

#[derive(Clone, Debug, PartialEq)]
pub enum DiffLine {
    Same(String),
    Removed(String),
    Added(String),
    /// This many unchanged lines are not shown.
    Skipped(usize),
}

/// Unchanged lines kept on each side of a change.
const CONTEXT: usize = 2;
/// Past this many line pairs the diff is not aligned, to keep it instant.
const MAX_COMPARISONS: usize = 4_000_000;

/// A line diff of `old` against `new`, with long unchanged runs collapsed.
pub fn diff_lines(old: &str, new: &str) -> Vec<DiffLine> {
    let old: Vec<&str> = old.lines().collect();
    let new: Vec<&str> = new.lines().collect();
    let prefix = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let old_middle = &old[prefix..old.len() - suffix];
    let new_middle = &new[prefix..new.len() - suffix];

    let same = |lines: &[&str]| -> Vec<DiffLine> {
        lines.iter().map(|line| DiffLine::Same(line.to_string())).collect()
    };
    let mut diff = same(&old[..prefix]);
    diff.extend(diff_middle(old_middle, new_middle));
    diff.extend(same(&old[old.len() - suffix..]));
    collapse(diff)
}

/// Aligns two line lists by their longest common subsequence.
fn diff_middle(old: &[&str], new: &[&str]) -> Vec<DiffLine> {
    fn removed(lines: &[&str]) -> Vec<DiffLine> {
        lines.iter().map(|line| DiffLine::Removed(line.to_string())).collect()
    }
    fn added(lines: &[&str]) -> Vec<DiffLine> {
        lines.iter().map(|line| DiffLine::Added(line.to_string())).collect()
    }
    if old.len() * new.len() > MAX_COMPARISONS {
        return [removed(old), added(new)].concat();
    }
    // common[i][j] is the length of the longest common subsequence of old[i..] and new[j..].
    let width = new.len() + 1;
    let mut common = vec![0u32; (old.len() + 1) * width];
    for i in (0..old.len()).rev() {
        for j in (0..new.len()).rev() {
            common[i * width + j] = if old[i] == new[j] {
                common[(i + 1) * width + j + 1] + 1
            } else {
                common[(i + 1) * width + j].max(common[i * width + j + 1])
            };
        }
    }
    let mut diff = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < old.len() && j < new.len() {
        if old[i] == new[j] {
            diff.push(DiffLine::Same(old[i].to_string()));
            i += 1;
            j += 1;
        } else if common[(i + 1) * width + j] >= common[i * width + j + 1] {
            diff.push(DiffLine::Removed(old[i].to_string()));
            i += 1;
        } else {
            diff.push(DiffLine::Added(new[j].to_string()));
            j += 1;
        }
    }
    diff.extend(removed(&old[i..]));
    diff.extend(added(&new[j..]));
    diff
}

/// Replaces unchanged runs with a `Skipped` marker, keeping `CONTEXT` lines
/// next to each change.
fn collapse(diff: Vec<DiffLine>) -> Vec<DiffLine> {
    let changed: Vec<usize> = diff
        .iter()
        .enumerate()
        .filter(|(_, line)| !matches!(line, DiffLine::Same(_)))
        .map(|(index, _)| index)
        .collect();
    let near_change = |index: usize| {
        changed
            .iter()
            .any(|change| index.abs_diff(*change) <= CONTEXT)
    };
    let mut collapsed = Vec::new();
    let mut skipped = 0;
    for (index, line) in diff.into_iter().enumerate() {
        if near_change(index) || !matches!(line, DiffLine::Same(_)) {
            if skipped > 0 {
                collapsed.push(DiffLine::Skipped(skipped));
                skipped = 0;
            }
            collapsed.push(line);
        } else {
            skipped += 1;
        }
    }
    if skipped > 0 {
        collapsed.push(DiffLine::Skipped(skipped));
    }
    collapsed
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_tool_input_must_hold_two_different_strings() {
        assert_eq!(
            EditRequest::parse(&json!({"old_text": "a", "new_text": "b"})),
            Ok(EditRequest {
                old_text: "a".into(),
                new_text: "b".into()
            })
        );
        assert!(EditRequest::parse(&json!({"old_text": "a"})).is_err());
        assert!(EditRequest::parse(&json!({"old_text": "a", "new_text": 1})).is_err());
        assert!(EditRequest::parse(&json!({"old_text": "a", "new_text": "a"})).is_err());
        assert!(EditRequest::parse(&json!({})).is_err());
    }

    #[test]
    fn an_edit_applies_to_exactly_one_place() {
        let text = "let a = 1;\nlet b = 1;\n";
        assert_eq!(locate(text, "let b"), Ok(11..16));
        assert!(locate(text, "let c").unwrap_err().contains("not found"));
        assert!(locate(text, "= 1;").unwrap_err().contains("matches 2 places"));
    }

    #[test]
    fn an_empty_old_text_only_fills_an_empty_file() {
        assert_eq!(locate("", ""), Ok(0..0));
        assert!(locate("x", "").is_err());
    }

    #[test]
    fn ranges_follow_edits_around_them() {
        // An edit before the range shifts it; one after leaves it alone.
        assert_eq!(rebase(&(10..20), &(0..4), 1), 7..17);
        assert_eq!(rebase(&(10..20), &(25..30), 0), 10..20);
        // An edit inside the range grows or shrinks it.
        assert_eq!(rebase(&(10..20), &(12..14), 5), 10..23);
        // Text typed right at either edge stays outside.
        assert_eq!(rebase(&(10..20), &(10..10), 3), 13..23);
        assert_eq!(rebase(&(10..20), &(20..20), 3), 10..20);
        // An edit over an edge cuts the range back to what survives.
        assert_eq!(rebase(&(10..20), &(5..15), 2), 7..12);
        assert_eq!(rebase(&(10..20), &(15..25), 2), 10..15);
        // An edit that swallows the range leaves it empty.
        assert!(rebase(&(10..20), &(5..25), 3).is_empty());
    }

    #[test]
    fn two_texts_differ_in_one_stretch() {
        let patched = |old: &str, new: &str| {
            let (range, with) = difference(old, new).expect("the texts differ");
            let mut text = old.to_string();
            text.replace_range(range.clone(), &new[with]);
            (text, range)
        };
        assert_eq!(difference("same", "same"), None);
        assert_eq!(patched("let a = 1;\nlet b = 2;\n", "let a = 5;\nlet b = 2;\n"), ("let a = 5;\nlet b = 2;\n".into(), 8..9));
        assert_eq!(patched("abc", "abcabc"), ("abcabc".into(), 3..3));
        assert_eq!(patched("abcabc", "abc"), ("abc".into(), 3..6));
        assert_eq!(patched("", "x"), ("x".into(), 0..0));
        assert_eq!(patched("x", ""), ("".into(), 0..1));
        // Letters of several bytes that share some of them are not cut in two.
        assert_eq!(patched("é", "è"), ("è".into(), 0..2));
        assert_eq!(patched("aéb", "aèb"), ("aèb".into(), 1..3));
    }

    #[test]
    fn a_diff_marks_changed_lines() {
        use DiffLine::*;
        assert_eq!(
            diff_lines("a\nb\nc", "a\nB\nc\nd"),
            [
                Same("a".into()),
                Removed("b".into()),
                Added("B".into()),
                Same("c".into()),
                Added("d".into()),
            ]
        );
    }

    #[test]
    fn a_diff_collapses_long_unchanged_runs() {
        use DiffLine::*;
        let old = "1\n2\n3\n4\n5\n6\n7\n8\n9";
        let new = "1\n2\n3\n4\n5\n6\n7\n8\nnine";
        assert_eq!(
            diff_lines(old, new),
            [
                Skipped(6),
                Same("7".into()),
                Same("8".into()),
                Removed("9".into()),
                Added("nine".into()),
            ]
        );
    }

    #[test]
    fn a_diff_of_pure_insertion_or_deletion_has_one_side() {
        use DiffLine::*;
        assert_eq!(diff_lines("", "x\ny"), [Added("x".into()), Added("y".into())]);
        assert_eq!(diff_lines("x", ""), [Removed("x".into())]);
    }
}
