//! Text buffer: a rope with byte-offset addressing, file I/O and undo history.
//!
//! Every public offset is a UTF-8 byte offset into the whole text and always
//! sits on a char boundary. The view layer works in bytes too, because GPUI's
//! shaped lines index glyphs by byte.

use std::borrow::Cow;
use std::cell::RefCell;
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
    /// Edits made together, as at several cursors, share a number and are
    /// undone together; an edit made alone has zero.
    group: u64,
    /// What was selected before the first edit of a group and after its
    /// last, to be put back when the group is undone or redone.
    before: Option<Vec<Range<usize>>>,
    after: Option<Vec<Range<usize>>>,
}

/// A group of edits that is being made.
struct OpenGroup {
    id: u64,
    /// The selections to keep with its first edit, until there is one.
    before: Option<Vec<Range<usize>>>,
    /// Whether every edit so far only put text in within a line, as typing
    /// does. More typing may then join the group.
    typed: bool,
}

/// What undoing or redoing a step asks of the view.
#[derive(Clone, Debug, PartialEq)]
pub struct Undone {
    /// Where the cursor goes.
    pub cursor: usize,
    /// What was selected at that point in the history, the main selection
    /// first, if the step was made at several cursors.
    pub selections: Option<Vec<Range<usize>>>,
    /// The replacements the step made, in the order it made them: what was
    /// replaced, and how long the text is that took its place.
    pub changes: Vec<(Range<usize>, usize)>,
}

/// What a file was on disk when its text was last read or written: enough
/// to tell later that something else has written to it since.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OnDisk {
    modified: std::time::SystemTime,
    len: u64,
}

impl OnDisk {
    pub fn of(path: &Path) -> Option<Self> {
        let file = fs::metadata(path).ok()?;
        Some(Self { modified: file.modified().ok()?, len: file.len() })
    }
}

pub struct Buffer {
    rope: Rope,
    path: Option<PathBuf>,
    /// The file as it was when the text was last in step with it.
    on_disk: Option<OnDisk>,
    undo_stack: Vec<Edit>,
    redo_stack: Vec<Edit>,
    /// Length of the undo stack at the last save; `None` once that state is unreachable.
    saved_at: Option<usize>,
    /// Blocks merging the next edit into the previous undo entry.
    coalesce_barrier: bool,
    /// The group of edits being made, if one is.
    group: Option<OpenGroup>,
    last_group: u64,
    /// The last group, if it was typing that more typing may join.
    typed_group: Option<u64>,
    /// Edits the syntax tree has been told of but not parsed for: a group
    /// is parsed once, when all of it is made.
    unparsed: bool,
    /// A group is being undone or redone, edit by edit.
    group_is_being_replayed: bool,
    /// The syntax tree, for a file in a language geckon can highlight.
    syntax: Option<Syntax>,
    /// Counts the changes to the text, so that work derived from it, such as
    /// search results, can tell when it is out of date.
    version: u64,
    /// The syntax colours last looked up, kept for the next frame.
    token_cache: RefCell<Option<TokenCache>>,
}

/// Syntax colours for a stretch of the text as it was at one version.
struct TokenCache {
    version: u64,
    range: Range<usize>,
    tokens: Vec<Token>,
}

/// A stretch shorter than this is looked up on its own and not kept: it is
/// a question about one place, not the text on screen.
const SHORTEST_KEPT_TOKENS: usize = 512;
/// How far past the stretch asked for the colours are looked up when the
/// same text is asked about in another place, which is what scrolling does.
const TOKEN_MARGIN: usize = 8 * 1024;

impl Buffer {
    pub fn new() -> Self {
        Self::from_text("")
    }

    pub fn from_text(text: &str) -> Self {
        Self {
            rope: Rope::from_str(text),
            path: None,
            on_disk: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            saved_at: Some(0),
            coalesce_barrier: false,
            group: None,
            last_group: 0,
            typed_group: None,
            unparsed: false,
            group_is_being_replayed: false,
            syntax: None,
            token_cache: RefCell::new(None),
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
        // Looked at before it is read: a write that falls between the two
        // is then taken for a change, which costs a second read and no text.
        let on_disk = OnDisk::of(path);
        let mut buffer = Self::from_text("");
        buffer.rope = read_rope(path)?;
        buffer.set_path(path);
        buffer.on_disk = on_disk;
        Ok(buffer)
    }

    /// Whether the file has been written to by something else since the
    /// text was read from it or saved to it. A file that is gone has not:
    /// saving just makes it again.
    pub fn changed_on_disk(&self) -> bool {
        let now = self.path.as_deref().and_then(OnDisk::of);
        now.is_some() && now != self.on_disk
    }

    /// Takes the file as it was `seen` for the one the text is in step
    /// with: it was read and found to say what the text says.
    pub fn seen_on_disk(&mut self, seen: Option<OnDisk>) {
        self.on_disk = seen;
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
            *self.token_cache.get_mut() = None;
        }
        self.path = Some(path.to_path_buf());
    }

    /// Writes the text to the buffer's path. Fails if the buffer has no path
    /// yet. A file made in the editor in a folder that is not there yet,
    /// such as one the assistant created, has the folder made for it.
    pub fn save(&mut self) -> io::Result<()> {
        let path = self
            .path
            .clone()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "buffer has no file path"))?;
        if let Some(folder) = path.parent().filter(|folder| !folder.as_os_str().is_empty() && !folder.exists()) {
            fs::create_dir_all(folder)?;
        }
        self.save_as(&path)
    }

    pub fn save_as(&mut self, path: &Path) -> io::Result<()> {
        let mut writer = io::BufWriter::new(fs::File::create(path)?);
        self.rope.write_to(&mut writer)?;
        writer.flush()?;
        drop(writer);
        // A search started at once must find the new text: what the search
        // keeps of the file goes now, not when the watcher gets to it.
        crate::search::text_cache().forget_written(&[path.to_path_buf()]);
        self.set_path(path);
        self.on_disk = OnDisk::of(path);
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

    /// Makes this text the next version after `before`, the text it takes
    /// the place of. A file read anew counts from nothing, as the one it
    /// replaces once did: without this the two can bear the same number,
    /// and whoever goes by the number (a language server's copy of the
    /// file) would take the new text for the old.
    pub fn follow(&mut self, before: &Buffer) {
        self.version = self.version.max(before.version) + 1;
    }

    /// The name of the language the text is highlighted as, if any.
    pub fn language_name(&self) -> Option<&'static str> {
        self.syntax.as_ref().map(|syntax| syntax.language().name)
    }

    /// The token of every byte in `range`, or `None` for text that is not
    /// highlighted.
    ///
    /// What was looked up is kept until the text changes. A frame that shows
    /// the same text as the last one looks nothing up; and once the same
    /// text is asked about in a second place, which means it is being
    /// scrolled, the colours are looked up for some way beyond what was
    /// asked, so that the frames that follow find theirs ready. Text that
    /// has just changed is looked up for the stretch asked and no further:
    /// a key pressed costs what it did.
    pub fn tokens(&self, range: Range<usize>) -> Option<Vec<Token>> {
        let syntax = self.syntax.as_ref()?;
        let mut cache = self.token_cache.borrow_mut();
        let known = cache.as_ref().filter(|known| known.version == self.version);
        if let Some(known) = known
            && known.range.start <= range.start
            && range.end <= known.range.end
        {
            let from = range.start - known.range.start;
            return Some(known.tokens[from..from + range.len()].to_vec());
        }
        if range.len() < SHORTEST_KEPT_TOKENS {
            return Some(syntax.tokens(&self.rope, range));
        }
        let wide = match known {
            Some(_) => {
                let end = (range.end + TOKEN_MARGIN).min(self.len()).max(range.end);
                range.start.saturating_sub(TOKEN_MARGIN)..end
            }
            None => range.clone(),
        };
        let tokens = syntax.tokens(&self.rope, wide.clone());
        let from = range.start - wide.start;
        let wanted = tokens[from..from + range.len()].to_vec();
        *cache = Some(TokenCache { version: self.version, range: wide, tokens });
        Some(wanted)
    }

    /// Where the bracket pairing with the one at `offset` is, when the
    /// syntax tree knows.
    pub fn bracket_partner(&self, offset: usize) -> Option<usize> {
        self.syntax.as_ref()?.bracket_partner(&self.rope, offset)
    }

    /// The functions, classes and modules around `offset`, the outermost
    /// first, when the syntax tree knows.
    pub fn scopes_at(&self, offset: usize) -> Vec<crate::syntax::Scope> {
        self.syntax.as_ref().map(|syntax| syntax.scopes_at(&self.rope, offset)).unwrap_or_default()
    }

    pub fn len(&self) -> usize {
        self.rope.len_bytes()
    }

    /// The byte at `offset`, which must be inside the text.
    pub fn byte(&self, offset: usize) -> u8 {
        self.rope.byte(offset)
    }

    /// The text as it is now, to be read on another thread. Costs nothing
    /// to take: the text is shared until one of the two changes.
    pub fn snapshot(&self) -> Rope {
        self.rope.clone()
    }

    /// The number of lines as `str::lines` counts them: a newline at the
    /// very end does not begin another line.
    pub fn text_line_count(&self) -> usize {
        let len = self.rope.len_bytes();
        let open_last_line = len > 0 && self.rope.byte(len - 1) != b'\n';
        self.rope.len_lines() - 1 + usize::from(open_last_line)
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

    /// The lines from `first` on, each with its line ending. A line is
    /// copied only where the text is kept in pieces across it.
    pub fn lines_from(&self, first: usize) -> impl Iterator<Item = Cow<'_, str>> {
        self.rope.lines_at(first.min(self.rope.len_lines())).map(Cow::from)
    }

    /// The lines above `line` that have text on them, nearest first: each
    /// with how far its text is indented, in cells, a tab reaching the next
    /// multiple of `tab`. Walks the text once, however far it is followed.
    pub fn indents_above(&self, line: usize, tab: usize) -> impl Iterator<Item = (usize, usize)> + '_ {
        let mut lines = self.rope.lines_at(line.min(self.rope.len_lines()));
        let mut at = line.min(self.rope.len_lines());
        std::iter::from_fn(move || {
            loop {
                let text = lines.prev()?;
                at -= 1;
                let mut cells = 0;
                for ch in text.chars() {
                    match ch {
                        ' ' => cells += 1,
                        '\t' => cells += tab - cells % tab,
                        '\n' | '\r' => break,
                        _ => return Some((at, cells)),
                    }
                }
            }
        })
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

        let coalesced = self.group.is_none()
            && !self.coalesce_barrier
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
            let (group, before) = match &mut self.group {
                Some(group) => {
                    group.typed &= removed.is_empty() && !text.contains('\n');
                    (group.id, group.before.take())
                }
                None => (0, None),
            };
            self.undo_stack.push(Edit {
                start: range.start,
                removed,
                inserted: text.to_string(),
                group,
                before,
                after: None,
            });
        }
        self.coalesce_barrier = false;
    }

    /// Starts a group of edits that are undone together, as the edits one
    /// key makes at several cursors. `selections` are what is selected now,
    /// the main selection first. A group of `typing` joins the typing right
    /// before it, so that a word typed at several cursors is one step.
    pub fn begin_group(&mut self, selections: Vec<Range<usize>>, typing: bool) {
        let joined = self.undo_stack.last().map(|last| last.group).filter(|last| {
            typing
                && !self.coalesce_barrier
                && *last != 0
                && self.typed_group == Some(*last)
                && self.saved_at != Some(self.undo_stack.len())
        });
        let id = joined.unwrap_or_else(|| {
            self.last_group += 1;
            self.last_group
        });
        self.group = Some(OpenGroup {
            id,
            before: joined.is_none().then_some(selections),
            typed: typing,
        });
    }

    /// Ends the group; `selections` are what is selected after it.
    pub fn end_group(&mut self, selections: Vec<Range<usize>>) {
        let Some(group) = self.group.take() else {
            return;
        };
        if let Some(last) = self.undo_stack.last_mut().filter(|last| last.group == group.id) {
            last.after = Some(selections);
            self.typed_group = group.typed.then_some(group.id);
        }
        self.parse_what_was_put_off();
    }

    fn parse_what_was_put_off(&mut self) {
        if std::mem::take(&mut self.unparsed) {
            if let Some(syntax) = &mut self.syntax {
                syntax.parse(&self.rope);
            }
        }
    }

    /// Stops the next edit from merging into the previous undo entry,
    /// e.g. after the cursor moved.
    pub fn break_undo_group(&mut self) {
        self.coalesce_barrier = true;
    }

    /// Takes back the last edit, or the last group of them.
    pub fn undo(&mut self) -> Option<Undone> {
        let group = self.undo_stack.last()?.group;
        let mut undone = Undone { cursor: 0, selections: None, changes: Vec::new() };
        // The tree is parsed once for the whole group.
        let alone = group == 0;
        self.group_is_being_replayed = !alone;
        while let Some(edit) = self.undo_stack.pop_if(|edit| edit.group == group) {
            let replaced = edit.start..edit.start + edit.inserted.len();
            undone.changes.push((replaced.clone(), edit.removed.len()));
            self.apply(replaced, &edit.removed);
            undone.cursor = edit.start + edit.removed.len();
            if edit.before.is_some() {
                undone.selections = edit.before.clone();
            }
            self.redo_stack.push(edit);
            if alone {
                break;
            }
        }
        self.group_is_being_replayed = false;
        self.parse_what_was_put_off();
        self.coalesce_barrier = true;
        Some(undone)
    }

    /// Makes the last undone edit again, or the last undone group of them.
    pub fn redo(&mut self) -> Option<Undone> {
        let group = self.redo_stack.last()?.group;
        let mut redone = Undone { cursor: 0, selections: None, changes: Vec::new() };
        let alone = group == 0;
        self.group_is_being_replayed = !alone;
        while let Some(edit) = self.redo_stack.pop_if(|edit| edit.group == group) {
            let replaced = edit.start..edit.start + edit.removed.len();
            redone.changes.push((replaced.clone(), edit.inserted.len()));
            self.apply(replaced, &edit.inserted);
            redone.cursor = edit.start + edit.inserted.len();
            if edit.after.is_some() {
                redone.selections = edit.after.clone();
            }
            self.undo_stack.push(edit);
            if alone {
                break;
            }
        }
        self.group_is_being_replayed = false;
        self.parse_what_was_put_off();
        self.coalesce_barrier = true;
        Some(redone)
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
            if self.group.is_some() || self.group_is_being_replayed {
                syntax.note_edit(&before, &self.rope, range, text.len());
                self.unparsed = true;
            } else {
                syntax.edit(&before, &self.rope, range, text.len());
            }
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

/// A file's text, read straight into a rope a piece at a time. Reading it
/// whole first held the text twice while the rope was built, and macOS
/// went on counting the copy against geckon long after it was freed: a
/// 100 MB file took 214 MB. A file that is not UTF-8 is refused as
/// `fs::read_to_string` refuses it.
fn read_rope(path: &Path) -> io::Result<Rope> {
    use std::io::Read;
    /// Large enough that reading costs few calls, small enough to stay in
    /// the processor's cache while it is checked and copied.
    const PIECE: usize = 1 << 20;
    let not_text = || io::Error::new(io::ErrorKind::InvalidData, "stream did not contain valid UTF-8");
    let mut file = fs::File::open(path)?;
    let mut builder = ropey::RopeBuilder::new();
    let mut piece = vec![0; PIECE];
    let mut filled = 0;
    loop {
        let read = match file.read(&mut piece[filled..]) {
            Ok(read) => read,
            Err(cause) if cause.kind() == io::ErrorKind::Interrupted => continue,
            Err(cause) => return Err(cause),
        };
        filled += read;
        let whole = match std::str::from_utf8(&piece[..filled]) {
            Ok(text) => {
                builder.append(text);
                filled
            }
            // A character cut in two by the end of the piece: the rest of
            // it comes with the next.
            Err(error) if error.error_len().is_none() && read > 0 => {
                let whole = error.valid_up_to();
                builder.append(std::str::from_utf8(&piece[..whole]).map_err(|_| not_text())?);
                whole
            }
            Err(_) => return Err(not_text()),
        };
        if read == 0 {
            return Ok(builder.finish());
        }
        piece.copy_within(whole..filled, 0);
        filled -= whole;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_made_together_are_undone_together() {
        let mut buffer = Buffer::from_text("a b");
        // One key at two cursors, twice: typing that is one step to undo.
        for (first, second) in [(0, 2), (1, 4)] {
            buffer.begin_group(vec![first..first, second..second], true);
            buffer.replace(first..first, "x");
            buffer.replace(second + 1..second + 1, "x");
            buffer.end_group(vec![first + 1..first + 1, second + 2..second + 2]);
        }
        assert_eq!(buffer.text(), "xxa xxb");
        // A group that is not typing stands alone.
        buffer.begin_group(vec![2..2, 6..6], false);
        buffer.replace(2..3, "");
        buffer.replace(5..6, "");
        buffer.end_group(vec![2..2, 5..5]);
        assert_eq!(buffer.text(), "xx xx");

        let undone = buffer.undo().unwrap();
        assert_eq!((buffer.text().as_str(), undone.selections), ("xxa xxb", Some(vec![2..2, 6..6])));
        let undone = buffer.undo().unwrap();
        assert_eq!((buffer.text().as_str(), undone.selections), ("a b", Some(vec![0..0, 2..2])));
        assert!(!buffer.is_dirty());
        let redone = buffer.redo().unwrap();
        assert_eq!((buffer.text().as_str(), redone.selections), ("xxa xxb", Some(vec![2..2, 6..6])));
        let redone = buffer.redo().unwrap();
        assert_eq!((buffer.text().as_str(), redone.selections), ("xx xx", Some(vec![2..2, 5..5])));
        assert!(buffer.redo().is_none());
        // An edit made alone is still taken back alone.
        buffer.replace(0..0, "y");
        assert_eq!(buffer.undo(), Some(Undone { cursor: 0, selections: None, changes: vec![(0..1, 0)] }));
        assert_eq!(buffer.text(), "xx xx");
    }

    #[test]
    fn a_highlighted_file_follows_edits_made_together() {
        let mut buffer = Buffer::new_file(Path::new("a.rs"));
        buffer.replace(0..0, "fn a() {}\nfn b() {}\n");
        buffer.begin_group(vec![3..3, 13..13], false);
        buffer.replace(3..4, "first");
        buffer.replace(17..18, "second");
        buffer.end_group(vec![8..8, 23..23]);
        assert_eq!(buffer.text(), "fn first() {}\nfn second() {}\n");
        // The tree was parsed once, after both: its colours are those of
        // the same text read fresh.
        let mut fresh = Buffer::new_file(Path::new("a.rs"));
        fresh.replace(0..0, &buffer.text());
        assert_eq!(buffer.tokens(0..buffer.len()), fresh.tokens(0..fresh.len()));
        buffer.undo();
        let mut fresh = Buffer::new_file(Path::new("a.rs"));
        fresh.replace(0..0, &buffer.text());
        assert_eq!(buffer.tokens(0..buffer.len()), fresh.tokens(0..fresh.len()));
    }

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
        assert_eq!(buffer.undo().map(|undone| undone.cursor), Some(5));
        assert_eq!(buffer.slice(0..buffer.len()), "hello world");
        assert_eq!(buffer.redo().map(|redone| redone.cursor), Some(7));
        assert_eq!(buffer.slice(0..buffer.len()), "goodbye world");
        assert!(buffer.redo().is_none());
    }

    #[test]
    fn typing_coalesces_into_one_undo_step() {
        let mut buffer = Buffer::new();
        for (index, ch) in ["a", "b", "c"].into_iter().enumerate() {
            buffer.replace(index..index, ch);
        }
        buffer.break_undo_group();
        buffer.replace(3..3, "d");
        assert_eq!(buffer.undo().map(|undone| undone.cursor), Some(3));
        assert_eq!(buffer.slice(0..buffer.len()), "abc");
        assert_eq!(buffer.undo().map(|undone| undone.cursor), Some(0));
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
    fn a_file_is_read_whole_and_only_if_it_is_text() {
        let path = std::env::temp_dir().join(format!("geckon-read-test-{}.txt", std::process::id()));
        // Characters of two, three and four bytes, so that the end of every
        // piece read falls inside one of them somewhere.
        let text = "ascii é € 😀\r\n".repeat(250_000);
        fs::write(&path, &text).unwrap();
        let buffer = Buffer::open(&path).unwrap();
        assert_eq!(buffer.text(), text);
        assert_eq!(buffer.line_count(), 250_001);
        for empty_or_not in ["", "x", "é"] {
            fs::write(&path, empty_or_not).unwrap();
            assert_eq!(Buffer::open(&path).unwrap().text(), empty_or_not);
        }
        // Bytes that are not UTF-8, in the middle or cut off at the end,
        // are refused as reading the file into a string refuses them.
        for bad in [b"ok \xff ok".as_slice(), b"cut off \xe2\x82"] {
            fs::write(&path, bad).unwrap();
            let refused = Buffer::open(&path).err().map(|cause| cause.kind());
            assert_eq!(refused, fs::read_to_string(&path).err().map(|cause| cause.kind()));
            assert_eq!(refused, Some(io::ErrorKind::InvalidData));
        }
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
    fn colours_kept_from_an_earlier_frame_are_the_ones_a_fresh_look_gives() {
        let mut buffer = Buffer::new_file(Path::new("main.rs"));
        let text = "/// Adds.\nfn add(a: u32, b: u32) -> u32 {\n    a + b // sum\n}\n\n".repeat(900);
        buffer.replace(0..0, &text);
        let fresh = fresh_tokens(&buffer);
        let kept = |buffer: &Buffer| {
            let cache = buffer.token_cache.borrow();
            cache.as_ref().map(|cache| cache.range.clone())
        };

        // A screenful, as a frame asks for it, and the same again.
        let screen = 20_000..23_000;
        assert_eq!(buffer.tokens(screen.clone()).unwrap(), fresh[screen.clone()]);
        assert_eq!(kept(&buffer), Some(screen.clone()));
        assert_eq!(buffer.tokens(screen.clone()).unwrap(), fresh[screen.clone()]);

        // Scrolled a little: looked up well past what is on screen, so that
        // the next frames, and a question about one place, are answered
        // from what is kept.
        let scrolled = 20_100..23_100;
        assert_eq!(buffer.tokens(scrolled.clone()).unwrap(), fresh[scrolled.clone()]);
        let wide = kept(&buffer).unwrap();
        assert_eq!(wide, scrolled.start - TOKEN_MARGIN..scrolled.end + TOKEN_MARGIN);
        for range in [24_000..27_000, 15_000..18_000, 22_222..22_223] {
            assert_eq!(buffer.tokens(range.clone()).unwrap(), fresh[range]);
            assert_eq!(kept(&buffer), Some(wide.clone()));
        }
        // One place far away is answered on its own, and what is kept stays.
        assert_eq!(buffer.tokens(50_000..50_010).unwrap(), fresh[50_000..50_010]);
        assert_eq!(kept(&buffer), Some(wide.clone()));
        // The ends of the text are as far as it goes.
        let last = buffer.len() - 3_000..buffer.len();
        assert_eq!(buffer.tokens(0..3_000).unwrap(), fresh[0..3_000]);
        assert_eq!(buffer.tokens(last.clone()).unwrap(), fresh[last.clone()]);
        assert_eq!(kept(&buffer).unwrap().end, buffer.len());

        // Changed text is looked up afresh, for what was asked and no more.
        buffer.replace(20_500..20_500, "/* ");
        let fresh = fresh_tokens(&buffer);
        assert_eq!(buffer.tokens(screen.clone()).unwrap(), fresh[screen.clone()]);
        assert_eq!(kept(&buffer), Some(screen));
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
