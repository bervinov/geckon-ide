//! Text buffer: a rope with byte-offset addressing, file I/O and undo history.
//!
//! Every public offset is a UTF-8 byte offset into the whole text and always
//! sits on a char boundary. The view layer works in bytes too, because GPUI's
//! shaped lines index glyphs by byte.

use std::fs;
use std::io::{self, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};

use ropey::Rope;
use unicode_segmentation::UnicodeSegmentation;

use crate::syntax::{Language, Syntax, Token};

/// A position as a zero-based line and a byte column inside that line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position {
    pub line: usize,
    pub column: usize,
}

/// One reversible edit: `removed` was replaced by `inserted` at `start`.
#[derive(Clone, Debug)]
struct Edit {
    start: usize,
    removed: String,
    inserted: String,
}

pub struct Buffer {
    rope: Rope,
    path: Option<PathBuf>,
    undo_stack: Vec<Edit>,
    redo_stack: Vec<Edit>,
    /// Length of the undo stack at the last save; `None` once that state is unreachable.
    saved_at: Option<usize>,
    /// Blocks merging the next edit into the previous undo entry.
    coalesce_barrier: bool,
    /// The syntax tree, for a file in a language geckon can highlight.
    syntax: Option<Syntax>,
    /// Counts the changes to the text, so that work derived from it, such as
    /// search results, can tell when it is out of date.
    version: u64,
}

impl Buffer {
    pub fn new() -> Self {
        Self::from_text("")
    }

    pub fn from_text(text: &str) -> Self {
        Self {
            rope: Rope::from_str(text),
            path: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            saved_at: Some(0),
            coalesce_barrier: false,
            syntax: None,
            version: 0,
        }
    }

    /// An empty buffer for a file that does not exist yet; the first save creates it.
    pub fn new_file(path: &Path) -> Self {
        let mut buffer = Self::new();
        buffer.set_path(path);
        buffer
    }

    pub fn open(path: &Path) -> io::Result<Self> {
        let text = fs::read_to_string(path)?;
        let mut buffer = Self::from_text(&text);
        buffer.set_path(path);
        Ok(buffer)
    }

    /// Follows the file to a new name on disk. The text and whether it has
    /// unsaved changes stay as they are.
    pub fn moved_to(&mut self, path: &Path) {
        self.set_path(path);
    }

    /// Names the file, and picks the language its name stands for.
    fn set_path(&mut self, path: &Path) {
        let language = Language::for_path(path).map(|language| language.name);
        if language != self.language_name() {
            self.syntax = Syntax::for_path(path, &self.rope);
        }
        self.path = Some(path.to_path_buf());
    }

    /// Writes the text to the buffer's path. Fails if the buffer has no path yet.
    pub fn save(&mut self) -> io::Result<()> {
        let path = self
            .path
            .clone()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "buffer has no file path"))?;
        self.save_as(&path)
    }

    pub fn save_as(&mut self, path: &Path) -> io::Result<()> {
        let mut writer = io::BufWriter::new(fs::File::create(path)?);
        self.rope.write_to(&mut writer)?;
        writer.flush()?;
        self.set_path(path);
        self.saved_at = Some(self.undo_stack.len());
        self.coalesce_barrier = true;
        Ok(())
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn is_dirty(&self) -> bool {
        self.saved_at != Some(self.undo_stack.len())
    }

    /// What starts a line comment in the file's language, if it has them.
    pub fn line_comment(&self) -> Option<&'static str> {
        self.syntax.as_ref()?.language().line_comment()
    }

    /// The word around `offset`: a run of word characters or of blanks, or a
    /// single punctuation mark. Empty on an empty line.
    pub fn word_range(&self, offset: usize) -> Range<usize> {
        let position = self.offset_to_position(offset);
        let line = self.line(position.line);
        let chars: Vec<(usize, char)> = line.char_indices().collect();
        // The char at the offset, or the last one when the offset is the line end.
        let at = chars
            .iter()
            .position(|(index, _)| *index >= position.column)
            .or(chars.len().checked_sub(1));
        let Some(at) = at else {
            return offset..offset;
        };
        let kind = |ch: char| match ch {
            ch if is_word_char(ch) => 0,
            ch if ch.is_whitespace() => 1,
            _ => 2,
        };
        let wanted = kind(chars[at].1);
        let (mut first, mut last) = (at, at);
        if wanted != 2 {
            while first > 0 && kind(chars[first - 1].1) == wanted {
                first -= 1;
            }
            while last + 1 < chars.len() && kind(chars[last + 1].1) == wanted {
                last += 1;
            }
        }
        let start = self.line_start(position.line);
        start + chars[first].0..start + chars[last].0 + chars[last].1.len_utf8()
    }

    /// A number that changes whenever the text does.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// The name of the language the text is highlighted as, if any.
    pub fn language_name(&self) -> Option<&'static str> {
        self.syntax.as_ref().map(|syntax| syntax.language().name)
    }

    /// The token of every byte in `range`, or `None` for text that is not
    /// highlighted.
    pub fn tokens(&self, range: Range<usize>) -> Option<Vec<Token>> {
        self.syntax
            .as_ref()
            .map(|syntax| syntax.tokens(&self.rope, range))
    }

    pub fn len(&self) -> usize {
        self.rope.len_bytes()
    }

    /// Number of lines; a trailing newline yields a final empty line.
    pub fn line_count(&self) -> usize {
        self.rope.len_lines()
    }

    /// Text of a line without its line ending.
    pub fn line(&self, line: usize) -> String {
        let mut text = String::from(self.rope.line(line));
        let trimmed = text.trim_end_matches(['\n', '\r']).len();
        text.truncate(trimmed);
        text
    }

    pub fn line_start(&self, line: usize) -> usize {
        self.rope.line_to_byte(line)
    }

    /// Byte length of a line without its line ending.
    pub fn line_len(&self, line: usize) -> usize {
        self.line(line).len()
    }

    pub fn line_end(&self, line: usize) -> usize {
        self.line_start(line) + self.line_len(line)
    }

    pub fn text(&self) -> String {
        String::from(&self.rope)
    }

    pub fn slice(&self, range: Range<usize>) -> String {
        String::from(self.rope.byte_slice(range))
    }

    pub fn offset_to_position(&self, offset: usize) -> Position {
        let offset = offset.min(self.len());
        let line = self.rope.byte_to_line(offset);
        Position {
            line,
            column: offset - self.line_start(line),
        }
    }

    /// Offset of the grapheme boundary before `offset`, crossing line endings.
    pub fn previous_boundary(&self, offset: usize) -> usize {
        let position = self.offset_to_position(offset);
        if position.column == 0 {
            return match position.line {
                0 => 0,
                line => self.line_end(line - 1),
            };
        }
        let text = self.line(position.line);
        let column = text
            .grapheme_indices(true)
            .rev()
            .find_map(|(index, _)| (index < position.column).then_some(index))
            .unwrap_or(0);
        self.line_start(position.line) + column
    }

    /// Offset of the grapheme boundary after `offset`, crossing line endings.
    pub fn next_boundary(&self, offset: usize) -> usize {
        let position = self.offset_to_position(offset);
        let text = self.line(position.line);
        if position.column >= text.len() {
            return if position.line + 1 < self.line_count() {
                self.line_start(position.line + 1)
            } else {
                self.len()
            };
        }
        let column = text
            .grapheme_indices(true)
            .find_map(|(index, _)| (index > position.column).then_some(index))
            .unwrap_or(text.len());
        self.line_start(position.line) + column
    }

    /// Start of the word before `offset`: skips separators, then word characters.
    pub fn previous_word_start(&self, offset: usize) -> usize {
        let mut chars = self.rope.chars_at(self.rope.byte_to_char(offset));
        let mut result = offset;
        let mut in_word = false;
        while let Some(ch) = chars.prev() {
            if is_word_char(ch) {
                in_word = true;
            } else if in_word {
                break;
            }
            result -= ch.len_utf8();
        }
        result
    }

    /// End of the word after `offset`: skips separators, then word characters.
    pub fn next_word_end(&self, offset: usize) -> usize {
        let mut result = offset;
        let mut in_word = false;
        for ch in self.rope.byte_slice(offset..).chars() {
            if is_word_char(ch) {
                in_word = true;
            } else if in_word {
                break;
            }
            result += ch.len_utf8();
        }
        result
    }

    pub fn offset_to_utf16(&self, offset: usize) -> usize {
        let char_index = self.rope.byte_to_char(offset.min(self.len()));
        self.rope.char_to_utf16_cu(char_index)
    }

    pub fn offset_from_utf16(&self, offset_utf16: usize) -> usize {
        let offset_utf16 = offset_utf16.min(self.rope.len_utf16_cu());
        let char_index = self.rope.utf16_cu_to_char(offset_utf16);
        self.rope.char_to_byte(char_index)
    }

    /// Replaces `range` with `text` and records the edit for undo.
    pub fn replace(&mut self, range: Range<usize>, text: &str) {
        if range.is_empty() && text.is_empty() {
            return;
        }
        let removed = self.slice(range.clone());
        self.apply(range.clone(), text);
        self.redo_stack.clear();
        // A discarded redo branch may have held the saved state.
        if self.saved_at.is_some_and(|saved| saved > self.undo_stack.len()) {
            self.saved_at = None;
        }

        let coalesced = !self.coalesce_barrier
            && removed.is_empty()
            && !text.contains('\n')
            && self.saved_at != Some(self.undo_stack.len())
            && self.undo_stack.last_mut().is_some_and(|last| {
                let adjacent = last.removed.is_empty()
                    && !last.inserted.contains('\n')
                    && last.start + last.inserted.len() == range.start;
                if adjacent {
                    last.inserted.push_str(text);
                }
                adjacent
            });
        if !coalesced {
            self.undo_stack.push(Edit {
                start: range.start,
                removed,
                inserted: text.to_string(),
            });
        }
        self.coalesce_barrier = false;
    }

    /// Stops the next edit from merging into the previous undo entry,
    /// e.g. after the cursor moved.
    pub fn break_undo_group(&mut self) {
        self.coalesce_barrier = true;
    }

    /// Reverts the last edit and returns the cursor offset to restore.
    pub fn undo(&mut self) -> Option<usize> {
        let edit = self.undo_stack.pop()?;
        self.apply(edit.start..edit.start + edit.inserted.len(), &edit.removed);
        let cursor = edit.start + edit.removed.len();
        self.redo_stack.push(edit);
        self.coalesce_barrier = true;
        Some(cursor)
    }

    /// Reapplies the last undone edit and returns the cursor offset to restore.
    pub fn redo(&mut self) -> Option<usize> {
        let edit = self.redo_stack.pop()?;
        self.apply(edit.start..edit.start + edit.removed.len(), &edit.inserted);
        let cursor = edit.start + edit.inserted.len();
        self.undo_stack.push(edit);
        self.coalesce_barrier = true;
        Some(cursor)
    }

    fn apply(&mut self, range: Range<usize>, text: &str) {
        self.version += 1;
        // Cloning a rope shares its storage, so keeping the old text is cheap.
        let before = self.syntax.is_some().then(|| self.rope.clone());
        let start = self.rope.byte_to_char(range.start);
        let end = self.rope.byte_to_char(range.end);
        self.rope.remove(start..end);
        self.rope.insert(start, text);
        if let (Some(syntax), Some(before)) = (&mut self.syntax, before) {
            syntax.edit(&before, &self.rope, range, text.len());
        }
    }
}

impl Default for Buffer {
    fn default() -> Self {
        Self::new()
    }
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_exclude_line_endings() {
        let buffer = Buffer::from_text("one\r\ntwo\n");
        assert_eq!(buffer.line_count(), 3);
        assert_eq!(buffer.line(0), "one");
        assert_eq!(buffer.line(1), "two");
        assert_eq!(buffer.line(2), "");
        assert_eq!(buffer.line_end(0), 3);
        assert_eq!(buffer.line_start(1), 5);
    }

    #[test]
    fn offsets_convert_to_positions() {
        let buffer = Buffer::from_text("héllo\nworld");
        assert_eq!(buffer.offset_to_position(0), Position { line: 0, column: 0 });
        // "é" is two bytes, so the first line ends at byte 6.
        assert_eq!(buffer.offset_to_position(6), Position { line: 0, column: 6 });
        assert_eq!(buffer.offset_to_position(8), Position { line: 1, column: 1 });
        // An offset past the end clamps to the end of the text.
        assert_eq!(buffer.offset_to_position(99), Position { line: 1, column: 5 });
    }

    #[test]
    fn boundaries_cross_lines_and_respect_graphemes() {
        let buffer = Buffer::from_text("ab\r\ne\u{301}f");
        assert_eq!(buffer.next_boundary(2), 4);
        assert_eq!(buffer.previous_boundary(4), 2);
        // "e" + combining acute accent is one grapheme of three bytes.
        assert_eq!(buffer.next_boundary(4), 7);
        assert_eq!(buffer.previous_boundary(7), 4);
        assert_eq!(buffer.previous_boundary(0), 0);
        assert_eq!(buffer.next_boundary(buffer.len()), buffer.len());
    }

    #[test]
    fn word_motion_skips_separators() {
        let buffer = Buffer::from_text("let foo_bar = баз;");
        assert_eq!(buffer.next_word_end(0), 3);
        assert_eq!(buffer.next_word_end(3), 11);
        assert_eq!(buffer.previous_word_start(11), 4);
        assert_eq!(buffer.previous_word_start(buffer.len()), 14);
    }

    #[test]
    fn utf16_offsets_convert_both_ways() {
        let buffer = Buffer::from_text("a😀b");
        assert_eq!(buffer.offset_to_utf16(5), 3);
        assert_eq!(buffer.offset_from_utf16(3), 5);
        assert_eq!(buffer.offset_from_utf16(99), buffer.len());
    }

    #[test]
    fn undo_and_redo_restore_text_and_cursor() {
        let mut buffer = Buffer::from_text("hello world");
        buffer.replace(0..5, "goodbye");
        assert_eq!(buffer.slice(0..buffer.len()), "goodbye world");
        assert_eq!(buffer.undo(), Some(5));
        assert_eq!(buffer.slice(0..buffer.len()), "hello world");
        assert_eq!(buffer.redo(), Some(7));
        assert_eq!(buffer.slice(0..buffer.len()), "goodbye world");
        assert_eq!(buffer.redo(), None);
    }

    #[test]
    fn typing_coalesces_into_one_undo_step() {
        let mut buffer = Buffer::new();
        for (index, ch) in ["a", "b", "c"].into_iter().enumerate() {
            buffer.replace(index..index, ch);
        }
        buffer.break_undo_group();
        buffer.replace(3..3, "d");
        assert_eq!(buffer.undo(), Some(3));
        assert_eq!(buffer.slice(0..buffer.len()), "abc");
        assert_eq!(buffer.undo(), Some(0));
        assert_eq!(buffer.len(), 0);
    }

    #[test]
    fn dirty_flag_follows_the_saved_state() {
        let path = std::env::temp_dir().join(format!("geckon-test-{}.txt", std::process::id()));
        let mut buffer = Buffer::new();
        assert!(!buffer.is_dirty());
        buffer.replace(0..0, "x");
        assert!(buffer.is_dirty());
        buffer.save_as(&path).unwrap();
        assert!(!buffer.is_dirty());
        buffer.replace(1..1, "y");
        assert!(buffer.is_dirty());
        buffer.undo();
        assert!(!buffer.is_dirty());
        assert_eq!(fs::read_to_string(&path).unwrap(), "x");
        assert_eq!(Buffer::open(&path).unwrap().line(0), "x");
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn only_a_line_feed_ends_a_line() {
        // Other break characters stay inside the line, as tree-sitter counts rows.
        let buffer = Buffer::from_text("a\rb\u{2028}c\nd");
        assert_eq!(buffer.line_count(), 2);
        assert_eq!(buffer.line(1), "d");
    }

    /// The tokens a fresh parse of the buffer's text gives.
    fn fresh_tokens(buffer: &Buffer) -> Vec<Token> {
        let rope = Rope::from_str(&buffer.text());
        let language = Language::for_path(buffer.path().unwrap()).unwrap();
        let syntax = Syntax::new(language, &rope).unwrap();
        syntax.tokens(&rope, 0..buffer.len())
    }

    #[test]
    fn an_edited_buffer_is_highlighted_like_a_fresh_one() {
        let mut buffer = Buffer::new_file(Path::new("main.rs"));
        assert_eq!(buffer.language_name(), Some("Rust"));
        let check = |buffer: &Buffer| {
            assert_eq!(buffer.tokens(0..buffer.len()).unwrap(), fresh_tokens(buffer));
        };

        buffer.replace(0..0, "fn main() {\n    let x = 1;\n}\n\nfn other() {}\n");
        check(&buffer);
        let keyword = buffer.tokens(0..2).unwrap();
        assert_eq!(keyword, [Token::Keyword, Token::Keyword]);

        // Commenting a line out recolours it, and so does bringing it back.
        buffer.replace(12..12, "// ");
        check(&buffer);
        assert_eq!(buffer.tokens(19..22).unwrap(), [Token::Comment; 3]);
        buffer.replace(12..15, "");
        check(&buffer);
        assert_eq!(buffer.tokens(16..19).unwrap(), [Token::Keyword; 3]);
        // An unfinished string or comment must not break anything either.
        buffer.replace(12..12, "/* \"");
        check(&buffer);

        // Multi-byte text, a deletion across lines, then the history.
        buffer.replace(0..0, "// привет\n");
        check(&buffer);
        let end = buffer.len();
        buffer.replace(end - 15..end, "");
        check(&buffer);
        while buffer.undo().is_some() {
            check(&buffer);
        }
        assert_eq!(buffer.len(), 0);
        while buffer.redo().is_some() {
            check(&buffer);
        }
    }

    #[test]
    fn saving_under_another_name_changes_the_language() {
        let directory = std::env::temp_dir();
        let stem = format!("geckon-language-test-{}", std::process::id());
        let (text_path, python_path) = (
            directory.join(format!("{stem}.txt")),
            directory.join(format!("{stem}.py")),
        );
        let mut buffer = Buffer::from_text("x = 1  # one\n");
        assert!(buffer.tokens(0..buffer.len()).is_none());
        buffer.save_as(&text_path).unwrap();
        assert_eq!(buffer.language_name(), None);
        buffer.save_as(&python_path).unwrap();
        assert_eq!(buffer.language_name(), Some("Python"));
        assert_eq!(buffer.tokens(7..8).unwrap(), [Token::Comment]);
        fs::remove_file(&text_path).unwrap();
        fs::remove_file(&python_path).unwrap();
    }
}
