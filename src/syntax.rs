//! Syntax highlighting: the languages geckon knows, and the syntax tree kept
//! for a buffer.
//!
//! Parsing is done by tree-sitter. A buffer's tree is updated incrementally on
//! every edit, and colours are looked up only for the bytes on screen, so
//! neither typing nor scrolling depends on the size of the file.

use std::cell::{Cell, Ref, RefCell};
use std::cmp::Reverse;
use std::ops::Range;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use crate::theme::Role;

use ropey::Rope;
use tree_sitter::{InputEdit, Node, Parser, Point, Query, QueryCursor, StreamingIterator, Tree};

/// Files larger than this are shown without colours. Parsing takes about
/// 40 ms per megabyte when a file is opened and 1 ms per megabyte on each
/// edit, which past this size would be felt while typing.
const MAX_HIGHLIGHTED_BYTES: usize = 4 * 1024 * 1024;

/// What a piece of code is, as far as its colour goes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Token {
    #[default]
    Plain,
    Attribute,
    Comment,
    Constant,
    Function,
    Keyword,
    Link,
    /// Operators, escape sequences and other special marks.
    Operator,
    Property,
    Punctuation,
    String,
    Tag,
    Title,
    Type,
}

impl Token {
    /// The colour of the token, or `None` for the surrounding text colour.
    pub fn color(self) -> Option<Role> {
        Some(match self {
            Token::Plain => return None,
            Token::Attribute | Token::Constant => Role::TokenConstant,
            Token::Comment => Role::TokenComment,
            Token::Function | Token::Link => Role::TokenFunction,
            Token::Keyword => Role::TokenKeyword,
            Token::Operator => Role::TokenOperator,
            Token::Property | Token::Tag | Token::Title => Role::TokenProperty,
            Token::Punctuation => Role::TokenPunctuation,
            Token::String => Role::TokenString,
            Token::Type => Role::TokenType,
        })
    }

    /// The token for a capture name of a highlight query. A dotted name falls
    /// back to its prefixes, so `function.method` is coloured as `function`.
    fn for_capture(name: &str) -> Option<Token> {
        const CAPTURES: &[(&str, Token)] = &[
            ("attribute", Token::Attribute),
            ("boolean", Token::Constant),
            ("charset", Token::Keyword),
            ("comment", Token::Comment),
            ("constant", Token::Constant),
            ("constructor", Token::Type),
            ("delimiter", Token::Punctuation),
            ("embedded", Token::Plain),
            ("escape", Token::Operator),
            ("function", Token::Function),
            ("import", Token::Keyword),
            ("keyframes", Token::Keyword),
            ("keyword", Token::Keyword),
            ("label", Token::Operator),
            ("media", Token::Keyword),
            ("module", Token::Type),
            ("namespace", Token::Type),
            ("none", Token::Plain),
            ("number", Token::Constant),
            ("operator", Token::Operator),
            ("property", Token::Property),
            ("punctuation", Token::Punctuation),
            ("punctuation.special", Token::Operator),
            ("string", Token::String),
            ("string.escape", Token::Operator),
            ("string.special", Token::Operator),
            ("string.special.key", Token::Property),
            ("supports", Token::Keyword),
            ("tag", Token::Tag),
            ("text.literal", Token::String),
            ("text.reference", Token::Link),
            ("text.title", Token::Title),
            ("text.uri", Token::Link),
            ("type", Token::Type),
            ("variable", Token::Plain),
            ("variable.builtin", Token::Property),
        ];
        let mut name = name;
        loop {
            if let Some((_, token)) = CAPTURES.iter().find(|(capture, _)| *capture == name) {
                return Some(*token);
            }
            name = &name[..name.rfind('.')?];
        }
    }
}

/// A language geckon can highlight.
pub struct Language {
    pub name: &'static str,
    /// File extensions, lowercase. They also name the language on a code fence.
    extensions: &'static [&'static str],
    /// Whole file names that are in this language whatever their extension.
    file_names: &'static [&'static str],
    /// More names a code fence may use.
    aliases: &'static [&'static str],
    grammar: fn() -> tree_sitter::Language,
    /// Highlight queries, joined in order. Later patterns win, so a language
    /// built on another one lists the base query first.
    queries: &'static [&'static str],
    /// The compiled grammar and query, built the first time they are needed.
    loaded: OnceLock<Option<Loaded>>,
}

struct Loaded {
    grammar: tree_sitter::Language,
    query: Query,
    /// The token of each capture of `query`, by capture index.
    tokens: Vec<Option<Token>>,
}

const fn language(
    name: &'static str,
    extensions: &'static [&'static str],
    file_names: &'static [&'static str],
    aliases: &'static [&'static str],
    grammar: fn() -> tree_sitter::Language,
    queries: &'static [&'static str],
) -> Language {
    Language {
        name,
        extensions,
        file_names,
        aliases,
        grammar,
        queries,
        loaded: OnceLock::new(),
    }
}

static LANGUAGES: [Language; 15] = [
    language(
        "Rust",
        &["rs"],
        &[],
        &[],
        || tree_sitter_rust::LANGUAGE.into(),
        &[tree_sitter_rust::HIGHLIGHTS_QUERY],
    ),
    language(
        "Python",
        &["py", "pyi", "pyw"],
        &[],
        &[],
        || tree_sitter_python::LANGUAGE.into(),
        &[tree_sitter_python::HIGHLIGHTS_QUERY],
    ),
    language(
        "JavaScript",
        &["js", "mjs", "cjs", "jsx"],
        &[],
        &[],
        || tree_sitter_javascript::LANGUAGE.into(),
        &[
            tree_sitter_javascript::HIGHLIGHT_QUERY,
            tree_sitter_javascript::JSX_HIGHLIGHT_QUERY,
        ],
    ),
    language(
        "TypeScript",
        &["ts", "mts", "cts"],
        &[],
        &[],
        || tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        &[
            tree_sitter_javascript::HIGHLIGHT_QUERY,
            tree_sitter_typescript::HIGHLIGHTS_QUERY,
        ],
    ),
    language(
        "TSX",
        &["tsx"],
        &[],
        &[],
        || tree_sitter_typescript::LANGUAGE_TSX.into(),
        &[
            tree_sitter_javascript::HIGHLIGHT_QUERY,
            tree_sitter_javascript::JSX_HIGHLIGHT_QUERY,
            tree_sitter_typescript::HIGHLIGHTS_QUERY,
        ],
    ),
    language(
        "JSON",
        &["json", "jsonc", "geojson", "webmanifest"],
        &[],
        &[],
        || tree_sitter_json::LANGUAGE.into(),
        &[tree_sitter_json::HIGHLIGHTS_QUERY],
    ),
    language(
        "Go",
        &["go"],
        &[],
        &["golang"],
        || tree_sitter_go::LANGUAGE.into(),
        &[tree_sitter_go::HIGHLIGHTS_QUERY],
    ),
    language(
        "C",
        &["c", "h"],
        &[],
        &[],
        || tree_sitter_c::LANGUAGE.into(),
        &[tree_sitter_c::HIGHLIGHT_QUERY],
    ),
    language(
        "C++",
        &["cc", "cpp", "cxx", "hh", "hpp", "hxx"],
        &[],
        &[],
        || tree_sitter_cpp::LANGUAGE.into(),
        &[tree_sitter_c::HIGHLIGHT_QUERY, tree_sitter_cpp::HIGHLIGHT_QUERY],
    ),
    language(
        "Shell",
        &["sh", "bash", "zsh"],
        &[".bashrc", ".bash_profile", ".profile", ".zshrc", ".zprofile", ".zshenv"],
        &[],
        || tree_sitter_bash::LANGUAGE.into(),
        &[tree_sitter_bash::HIGHLIGHT_QUERY],
    ),
    language(
        "HTML",
        &["html", "htm"],
        &[],
        &[],
        || tree_sitter_html::LANGUAGE.into(),
        &[tree_sitter_html::HIGHLIGHTS_QUERY],
    ),
    language(
        "CSS",
        &["css"],
        &[],
        &[],
        || tree_sitter_css::LANGUAGE.into(),
        &[tree_sitter_css::HIGHLIGHTS_QUERY],
    ),
    language(
        "TOML",
        &["toml"],
        &["Cargo.lock"],
        &[],
        || tree_sitter_toml_ng::LANGUAGE.into(),
        &[tree_sitter_toml_ng::HIGHLIGHTS_QUERY],
    ),
    language(
        "YAML",
        &["yaml", "yml"],
        &[],
        &[],
        || tree_sitter_yaml::LANGUAGE.into(),
        &[tree_sitter_yaml::HIGHLIGHTS_QUERY],
    ),
    // Only the block structure: headings, lists, code blocks and links. Emphasis
    // and inline code need the separate inline grammar.
    language(
        "Markdown",
        &["md", "markdown"],
        &[],
        &[],
        || tree_sitter_md::LANGUAGE.into(),
        &[tree_sitter_md::HIGHLIGHT_QUERY_BLOCK],
    ),
];

impl Language {
    /// The language of a file, judged by its name.
    pub fn for_path(path: &Path) -> Option<&'static Language> {
        let file_name = path.file_name()?.to_str()?;
        let extension = path
            .extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase);
        LANGUAGES.iter().find(|language| {
            language.file_names.contains(&file_name)
                || extension
                    .as_deref()
                    .is_some_and(|extension| language.extensions.contains(&extension))
        })
    }

    /// What starts a comment that runs to the end of the line, in languages
    /// that have such comments.
    pub fn line_comment(&self) -> Option<&'static str> {
        match self.name {
            "Rust" | "JavaScript" | "TypeScript" | "TSX" | "JSON" | "Go" | "C" | "C++" => Some("//"),
            "Python" | "Shell" | "TOML" | "YAML" => Some("#"),
            _ => None,
        }
    }

    /// The language a code fence names, as in "```rust" or "```py".
    pub fn for_name(name: &str) -> Option<&'static Language> {
        let name = name.trim().to_ascii_lowercase();
        LANGUAGES.iter().find(|language| {
            language.name.eq_ignore_ascii_case(&name)
                || language.extensions.contains(&name.as_str())
                || language.aliases.contains(&name.as_str())
        })
    }

    /// Compiles the highlight query now, so that the first text in the
    /// language does not wait for it. Meant for a thread of its own: the
    /// query of a large language such as Rust takes some 8 ms to compile.
    pub fn load_ahead(&self) {
        self.loaded();
    }

    /// The compiled grammar and query, or `None` if the query does not fit
    /// the grammar. The tests check that this never happens.
    fn loaded(&self) -> Option<&Loaded> {
        self.loaded
            .get_or_init(|| {
                let grammar = (self.grammar)();
                let query = Query::new(&grammar, &self.queries.join("\n")).ok()?;
                let tokens = query
                    .capture_names()
                    .iter()
                    .map(|name| Token::for_capture(name))
                    .collect();
                Some(Loaded {
                    grammar,
                    query,
                    tokens,
                })
            })
            .as_ref()
    }
}

/// A tree parsed ahead on another thread, waiting for the buffer that
/// shows the text it was parsed from.
enum Ahead {
    /// Nothing has been parsed ahead, or not yet.
    Waiting,
    Parsed {
        language: &'static str,
        text: String,
        tree: Tree,
    },
    /// The time for it is past: a tree parsed now would never be taken.
    Closed,
}

static PARSED_AHEAD: Mutex<Ahead> = Mutex::new(Ahead::Waiting);

/// Parses the file at `path` on the calling thread, for the buffer that
/// will show it to take the tree rather than parse the text itself. Meant
/// for the file the window opens with, on a thread of its own while the
/// application starts: parsing a file of several thousand lines takes some
/// 20 ms, which the first frame would otherwise wait for. Whether a tree
/// was parsed: a folder, or a file in no language geckon highlights, has none.
pub fn parse_ahead(path: &Path) -> bool {
    let Some(language) = Language::for_path(path) else {
        return false;
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    if text.len() > MAX_HIGHLIGHTED_BYTES {
        return false;
    }
    let Some(loaded) = language.loaded() else {
        return false;
    };
    let mut parser = Parser::new();
    if parser.set_language(&loaded.grammar).is_err() {
        return false;
    }
    let Some(tree) = parser.parse(&text, None) else {
        return false;
    };
    let mut ahead = PARSED_AHEAD.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if !matches!(*ahead, Ahead::Waiting) {
        return false;
    }
    *ahead = Ahead::Parsed { language: language.name, text, tree };
    true
}

/// Lets go of a tree parsed ahead that no buffer has taken, such as one of
/// a file that changed in the meantime, and of any parsed from now on.
pub fn stop_parsing_ahead() {
    *PARSED_AHEAD.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Ahead::Closed;
}

/// The tree parsed ahead, if it was parsed from just this text in this
/// language. A tree parsed from the same bytes by the same grammar is the
/// tree the text would have, whichever file they came from.
fn take_parsed_ahead(language: &Language, rope: &Rope) -> Option<Tree> {
    let mut ahead = PARSED_AHEAD.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let Ahead::Parsed { language: name, text, .. } = &*ahead else {
        return None;
    };
    if *name != language.name || *rope != text.as_str() {
        return None;
    }
    match std::mem::replace(&mut *ahead, Ahead::Closed) {
        Ahead::Parsed { tree, .. } => Some(tree),
        _ => None,
    }
}

/// The syntax tree of one text, kept in step with its edits.
///
/// The kinds of node that are a function, class or module: Rust's, Python's,
/// and Go's and JavaScript's functions.
const SCOPE_KINDS: [&str; 5] = ["function_item", "mod_item", "function_definition", "class_definition", "function_declaration"];
/// The functions a JavaScript test or group of tests is written with, as in
/// `describe("sums", () => …)` and `test("adds", () => …)`.
const TEST_CALLS: [&str; 3] = ["describe", "test", "it"];
/// The kinds of node written over one: Rust's attributes, Python's decorators.
const MARK_KINDS: [&str; 2] = ["attribute_item", "decorator"];

/// A JavaScript test or group of tests: `describe`, `test` or `it` (or
/// one of them with `.only`, `.skip` or the like) called with a name in
/// quotes, as the function it is and the name.
fn test_call(node: Node, text: &impl Fn(Node) -> String) -> Option<(&'static str, String)> {
    if node.kind() != "call_expression" {
        return None;
    }
    let mut callee = node.child_by_field_name("function")?;
    if callee.kind() == "member_expression" {
        callee = callee.child_by_field_name("object")?;
    }
    let call = TEST_CALLS.iter().copied().find(|call| callee.kind() == "identifier" && text(callee) == *call)?;
    let arguments = node.child_by_field_name("arguments")?;
    let first = arguments.named_child(0)?;
    if !matches!(first.kind(), "string" | "template_string") || first.named_child_count() > first.children(&mut first.walk()).filter(|child| child.kind() == "string_fragment").count() {
        return None;
    }
    let quoted = text(first);
    let name = quoted.get(1..quoted.len().saturating_sub(1))?.to_string();
    Some((call, name))
}

/// A function, class or module around a place in the text.
#[derive(Clone, Debug, PartialEq)]
pub struct Scope {
    /// What the syntax tree calls it, such as `function_item` or
    /// `class_definition`; `call_expression` for a JavaScript test.
    pub kind: &'static str,
    /// Its name; a JavaScript test's is the text it is called with.
    pub name: String,
    /// The attributes or decorators over it, as written; for a JavaScript
    /// test, the function it is called with: `describe`, `test` or `it`.
    pub marks: Vec<String>,
}

/// A file's text is parsed only when something about it is first asked,
/// most often its colours for the first frame that shows it. A tab brought
/// back with the session is then parsed when it is shown, and the window
/// does not wait at launch for the parse of every tab behind the one in
/// front: each takes 5 to 10 ms for a file of a few thousand lines.
pub struct Syntax {
    language: &'static Language,
    loaded: &'static Loaded,
    parser: RefCell<Parser>,
    tree: RefCell<Option<Tree>>,
    /// The text has not been parsed yet. Until it is, edits need not be
    /// told to a tree: the first parse reads the text as it is by then.
    put_off: Cell<bool>,
}

impl Syntax {
    pub fn new(language: &'static Language, rope: &Rope) -> Option<Self> {
        let syntax = Self::unparsed(language)?;
        syntax.tree(rope);
        Some(syntax)
    }

    /// Like [`Self::new`], but the text is parsed only when the tree is
    /// first needed.
    fn unparsed(language: &'static Language) -> Option<Self> {
        let loaded = language.loaded()?;
        let mut parser = Parser::new();
        parser.set_language(&loaded.grammar).ok()?;
        Some(Self {
            language,
            loaded,
            parser: RefCell::new(parser),
            tree: RefCell::new(None),
            put_off: Cell::new(true),
        })
    }

    /// The syntax of a file, if its language is known and it is small
    /// enough. Its text is parsed when the tree is first needed.
    pub fn for_path(path: &Path, rope: &Rope) -> Option<Self> {
        if rope.len_bytes() > MAX_HIGHLIGHTED_BYTES {
            return None;
        }
        Self::unparsed(Language::for_path(path)?)
    }

    pub fn language(&self) -> &'static Language {
        self.language
    }

    /// Updates the tree after `range` of `before` was replaced by `new_len`
    /// bytes, giving `after`. Only the part of the tree the edit touched is
    /// parsed again.
    pub fn edit(&mut self, before: &Rope, after: &Rope, range: Range<usize>, new_len: usize) {
        if self.put_off.get() {
            return;
        }
        self.note_edit(before, after, range, new_len);
        self.parse(after);
    }

    /// Tells the tree of an edit without parsing yet, for when more edits
    /// follow at once. [`Self::parse`] is to be called after the last.
    pub fn note_edit(&mut self, before: &Rope, after: &Rope, range: Range<usize>, new_len: usize) {
        if let Some(tree) = self.tree.get_mut() {
            let new_end = range.start + new_len;
            tree.edit(&InputEdit {
                start_byte: range.start,
                old_end_byte: range.end,
                new_end_byte: new_end,
                start_position: point(before, range.start),
                old_end_position: point(before, range.end),
                new_end_position: point(after, new_end),
            });
        }
    }

    /// Brings the tree up to date with the edits it was told of. A text
    /// not parsed yet stays so until the tree is needed.
    pub fn parse(&mut self, rope: &Rope) {
        if !self.put_off.get() {
            self.parse_now(rope);
        }
    }

    /// Parses `rope`, again from the tree there is, if any.
    fn parse_now(&self, rope: &Rope) {
        let mut read = |offset: usize, _: Point| {
            let (chunk, chunk_start, _, _) = rope.chunk_at_byte(offset);
            &chunk.as_bytes()[offset - chunk_start..]
        };
        let old = self.tree.borrow();
        let tree = self
            .parser
            .borrow_mut()
            .parse_with_options(&mut read, old.as_ref(), None);
        drop(old);
        *self.tree.borrow_mut() = tree;
    }

    /// The tree of `rope`, parsed first if it has not been yet, unless it
    /// was parsed ahead.
    fn tree(&self, rope: &Rope) -> Ref<'_, Option<Tree>> {
        if self.put_off.replace(false) {
            match take_parsed_ahead(self.language, rope) {
                Some(tree) => *self.tree.borrow_mut() = Some(tree),
                None => self.parse_now(rope),
            }
        }
        self.tree.borrow()
    }

    /// Where the bracket that pairs with the one at `offset` is, if the
    /// tree has that bracket as a piece of syntax with a partner beside it.
    /// Costs in proportion to the depth of the tree, not to the text.
    pub fn bracket_partner(&self, rope: &Rope, offset: usize) -> Option<usize> {
        let tree = self.tree(rope);
        let bracket = tree.as_ref()?.root_node().descendant_for_byte_range(offset, offset + 1)?;
        if bracket.is_named() || bracket.byte_range() != (offset..offset + 1) {
            return None;
        }
        let (partner, forward) = match bracket.kind() {
            "(" => (")", true),
            "[" => ("]", true),
            "{" => ("}", true),
            ")" => ("(", false),
            "]" => ("[", false),
            "}" => ("{", false),
            _ => return None,
        };
        // The partner is the nearest sibling of the other kind on that side.
        let mut sibling = bracket;
        loop {
            sibling = if forward { sibling.next_sibling()? } else { sibling.prev_sibling()? };
            if !sibling.is_named() && sibling.kind() == partner {
                return Some(sibling.start_byte());
            }
        }
    }

    /// The functions, classes and modules around `offset`, the outermost
    /// first, each with the attributes or decorators written over it. On an
    /// attribute or decorator, it is the one it is written over that counts.
    pub fn scopes_at(&self, rope: &Rope, offset: usize) -> Vec<Scope> {
        let tree = self.tree(rope);
        let Some(mut node) = tree.as_ref().and_then(|tree| tree.root_node().descendant_for_byte_range(offset, offset)) else {
            return Vec::new();
        };
        // From an attribute, to the item it is over.
        let mut up = Some(node);
        while let Some(at) = up {
            match at.kind() {
                "attribute_item" => {
                    let mut next = at.next_named_sibling();
                    while let Some(sibling) = next.filter(|sibling| MARK_KINDS.contains(&sibling.kind()) || sibling.kind().ends_with("comment")) {
                        next = sibling.next_named_sibling();
                    }
                    if let Some(item) = next {
                        node = item;
                    }
                    break;
                }
                "decorator" => {
                    if let Some(definition) = at.parent().and_then(|parent| parent.child_by_field_name("definition")) {
                        node = definition;
                    }
                    break;
                }
                _ => up = at.parent(),
            }
        }
        let text = |node: Node| rope.byte_slice(node.byte_range()).to_string();
        let mut scopes = Vec::new();
        let mut up = Some(node);
        while let Some(at) = up {
            up = at.parent();
            if let Some((call, name)) = test_call(at, &text) {
                scopes.push(Scope { kind: "call_expression", name, marks: vec![call.to_string()] });
                continue;
            }
            let Some(kind) = SCOPE_KINDS.iter().copied().find(|kind| *kind == at.kind()) else {
                continue;
            };
            let Some(name) = at.child_by_field_name("name") else {
                continue;
            };
            let mut marks = Vec::new();
            // Rust's attributes are the item's siblings before it, and so
            // are Python's decorators, in the definition that wraps both.
            let mut before = at.prev_named_sibling();
            while let Some(sibling) = before.filter(|sibling| MARK_KINDS.contains(&sibling.kind()) || sibling.kind().ends_with("comment")) {
                if MARK_KINDS.contains(&sibling.kind()) {
                    marks.insert(0, text(sibling));
                }
                before = sibling.prev_named_sibling();
            }
            scopes.push(Scope { kind, name: text(name), marks });
        }
        scopes.reverse();
        scopes
    }

    /// The token of every byte in `range`. Costs in proportion to the range,
    /// not to the text.
    pub fn tokens(&self, rope: &Rope, range: Range<usize>) -> Vec<Token> {
        let mut tokens = vec![Token::Plain; range.len()];
        let tree = self.tree(rope);
        let Some(tree) = tree.as_ref() else {
            return tokens;
        };
        let mut cursor = QueryCursor::new();
        cursor.set_byte_range(range.clone());
        let text = |node: Node| {
            rope.byte_slice(node.byte_range())
                .chunks()
                .map(str::as_bytes)
        };
        let mut captures = cursor.captures(&self.loaded.query, tree.root_node(), text);
        let mut spans = Vec::new();
        while let Some((matched, index)) = captures.next() {
            let capture = matched.captures()[*index];
            if let Some(token) = self.loaded.tokens[capture.index as usize] {
                let node = capture.node.byte_range();
                spans.push((node.start, node.end, matched.pattern_index, token));
            }
        }
        // Paint outer nodes first and inner ones over them; on the same node the
        // later pattern wins, which is the order highlight queries are written in.
        spans.sort_by_key(|(start, end, pattern, _)| (*start, Reverse(*end), *pattern));
        for (start, end, _, token) in spans {
            let from = start.max(range.start) - range.start;
            let to = end.min(range.end).saturating_sub(range.start);
            if from < to {
                tokens[from..to].fill(token);
            }
        }
        tokens
    }
}

/// The row and byte column of an offset, as tree-sitter counts them.
fn point(rope: &Rope, offset: usize) -> Point {
    let row = rope.byte_to_line(offset);
    Point::new(row, offset - rope.line_to_byte(row))
}

/// The coloured parts of a piece of code that is shown but not edited.
pub fn highlight(language: &'static Language, text: &str) -> Vec<(Range<usize>, Token)> {
    let rope = Rope::from_str(text);
    let Some(syntax) = Syntax::new(language, &rope) else {
        return Vec::new();
    };
    let mut spans: Vec<(Range<usize>, Token)> = Vec::new();
    for (offset, token) in syntax.tokens(&rope, 0..text.len()).into_iter().enumerate() {
        match spans.last_mut() {
            Some((range, last)) if *last == token && range.end == offset => range.end += 1,
            _ if token != Token::Plain => spans.push((offset..offset + 1, token)),
            _ => {}
        }
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The coloured pieces of `text`, in order, with what they are.
    fn coloured(language: &str, text: &str) -> Vec<(String, Token)> {
        let language = Language::for_name(language).unwrap();
        highlight(language, text)
            .into_iter()
            .map(|(range, token)| (text[range].to_string(), token))
            .collect()
    }

    fn token_of(pieces: &[(String, Token)], text: &str) -> Option<Token> {
        pieces
            .iter()
            .find(|(piece, _)| piece == text)
            .map(|(_, token)| *token)
    }

    /// The scopes at the first place `here` is written in `text`, each as
    /// its kind, name and marks.
    fn scopes_where(language: &str, text: &str, here: &str) -> Vec<String> {
        let rope = Rope::from_str(text);
        let syntax = Syntax::new(Language::for_name(language).unwrap(), &rope).unwrap();
        let offset = text.find(here).unwrap();
        syntax.scopes_at(&rope, offset).iter().map(|scope| format!("{} {} {:?}", scope.kind, scope.name, scope.marks)).collect()
    }

    #[test]
    fn the_functions_and_modules_around_a_place_are_found_with_their_marks() {
        let rust = "fn helper() {}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    // why\n    #[should_panic]\n    fn falls() {\n        let f = || { helper(); };\n    }\n}\n";
        assert_eq!(scopes_where("rust", rust, "helper();"), ["mod_item tests [\"#[cfg(test)]\"]", "function_item falls [\"#[test]\", \"#[should_panic]\"]"]);
        // On an attribute, it is the function under it.
        assert_eq!(scopes_where("rust", rust, "should_panic"), scopes_where("rust", rust, "let f"));
        assert_eq!(scopes_where("rust", rust, "use super"), ["mod_item tests [\"#[cfg(test)]\"]"]);
        assert_eq!(scopes_where("rust", rust, "fn helper"), ["function_item helper []"]);

        let python = "import pytest\n\nclass TestSums:\n    @pytest.mark.slow\n    def test_big(self):\n        assert 1\n";
        assert_eq!(scopes_where("python", python, "assert"), ["class_definition TestSums []", "function_definition test_big [\"@pytest.mark.slow\"]"]);
        assert_eq!(scopes_where("python", python, "pytest.mark"), scopes_where("python", python, "assert"));
        assert!(scopes_where("python", python, "import").is_empty());

        let go = "package sums\n\nfunc TestAdd(t *testing.T) {\n\tt.Run(\"one\", func(t *testing.T) {})\n}\n";
        assert_eq!(scopes_where("go", go, "t.Run"), ["function_declaration TestAdd []"]);

        let js = "describe('sums', () => {\n  it.only(\"adds\", () => {\n    expect(add(1, 2)).toBe(3);\n  });\n  test(`by ${name}`, () => {});\n});\nfunction helper() {}\n";
        assert_eq!(scopes_where("javascript", js, "expect"), ["call_expression sums [\"describe\"]", "call_expression adds [\"it\"]"]);
        // A name worked out when it runs is not one a test can be picked by.
        assert_eq!(scopes_where("javascript", js, "() => {})"), ["call_expression sums [\"describe\"]"]);
        assert_eq!(scopes_where("javascript", js, "helper"), ["function_declaration helper []"]);
        assert_eq!(scopes_where("typescript", "test('typed', () => { const n: number = 1; });\n", "const n"), ["call_expression typed [\"test\"]"]);
    }

    #[test]
    fn every_language_has_a_working_query() {
        for language in &LANGUAGES {
            assert!(language.loaded().is_some(), "{} does not load", language.name);
        }
    }

    #[test]
    fn a_file_name_tells_the_language() {
        let name = |path: &str| Language::for_path(Path::new(path)).map(|language| language.name);
        assert_eq!(name("src/main.rs"), Some("Rust"));
        assert_eq!(name("App.TSX"), Some("TSX"));
        assert_eq!(name("/project/Cargo.lock"), Some("TOML"));
        assert_eq!(name("/home/me/.zshrc"), Some("Shell"));
        assert_eq!(name("notes.txt"), None);
        assert_eq!(name("Makefile"), None);
    }

    #[test]
    fn a_code_fence_names_the_language() {
        let name = |fence: &str| Language::for_name(fence).map(|language| language.name);
        assert_eq!(name("rust"), Some("Rust"));
        assert_eq!(name("py"), Some("Python"));
        assert_eq!(name("TypeScript"), Some("TypeScript"));
        assert_eq!(name("c++"), Some("C++"));
        assert_eq!(name("golang"), Some("Go"));
        assert_eq!(name("sh"), Some("Shell"));
        assert_eq!(name(""), None);
        assert_eq!(name("text"), None);
    }

    #[test]
    fn rust_code_is_coloured_by_what_it_is() {
        let pieces = coloured(
            "rust",
            "// note\nfn main() {\n    let name: String = \"a\\n\".into();\n}\n",
        );
        assert_eq!(token_of(&pieces, "// note"), Some(Token::Comment));
        assert_eq!(token_of(&pieces, "fn"), Some(Token::Keyword));
        assert_eq!(token_of(&pieces, "main"), Some(Token::Function));
        assert_eq!(token_of(&pieces, "String"), Some(Token::Type));
        assert_eq!(token_of(&pieces, "\"a"), Some(Token::String));
        // The escape sequence is painted over the string it sits in.
        assert_eq!(token_of(&pieces, "\\n"), Some(Token::Operator));
        // Plain identifiers keep the text colour.
        assert_eq!(token_of(&pieces, "name"), None);
    }

    #[test]
    fn a_language_built_on_another_keeps_the_base_colours() {
        let pieces = coloured("ts", "const total: number = add(1, 2);");
        assert_eq!(token_of(&pieces, "const"), Some(Token::Keyword));
        assert_eq!(token_of(&pieces, "number"), Some(Token::Type));
        assert_eq!(token_of(&pieces, "add"), Some(Token::Function));
        assert_eq!(token_of(&pieces, "1"), Some(Token::Constant));

        let pieces = coloured("cpp", "class Shape { virtual int area() { return 0; } };");
        assert_eq!(token_of(&pieces, "class"), Some(Token::Keyword));
        assert_eq!(token_of(&pieces, "return"), Some(Token::Keyword));
        assert_eq!(token_of(&pieces, "area"), Some(Token::Function));
    }

    #[test]
    fn other_languages_are_coloured_too() {
        let pieces = coloured("python", "def greet(name):\n    return f\"hi {name}\"  # say hi\n");
        assert_eq!(token_of(&pieces, "def"), Some(Token::Keyword));
        assert_eq!(token_of(&pieces, "greet"), Some(Token::Function));
        assert_eq!(token_of(&pieces, "# say hi"), Some(Token::Comment));

        let pieces = coloured("json", "{\"name\": \"geckon\", \"fast\": true}");
        assert_eq!(token_of(&pieces, "\"geckon\""), Some(Token::String));
        assert_eq!(token_of(&pieces, "true"), Some(Token::Constant));

        let pieces = coloured("md", "# Title\n\nSome text.\n");
        assert_eq!(token_of(&pieces, "Title"), Some(Token::Title));
    }

    #[test]
    fn only_the_asked_range_is_coloured() {
        let text = "fn a() {}\nfn b() {}\n";
        let rope = Rope::from_str(text);
        let syntax = Syntax::new(Language::for_name("rust").unwrap(), &rope).unwrap();
        let all = syntax.tokens(&rope, 0..text.len());
        assert_eq!(syntax.tokens(&rope, 10..19), all[10..19]);
        // A range that starts inside a token still gets that token's colour.
        assert_eq!(syntax.tokens(&rope, 11..12), [Token::Keyword]);
        assert_eq!(syntax.tokens(&rope, 5..5), []);
    }

    #[test]
    fn a_file_is_parsed_when_first_asked_about() {
        let path = Path::new("a.rs");
        let before = Rope::from_str("fn a() {}\n");
        let mut syntax = Syntax::for_path(path, &before).unwrap();
        assert!(syntax.put_off.get() && syntax.tree.borrow().is_none());
        // An edit before the first parse leaves nothing to update: the
        // parse reads the text as it is by then.
        let mut after = before.clone();
        after.insert(0, "// note\n");
        syntax.edit(&before, &after, 0..0, 8);
        assert!(syntax.put_off.get());
        let fresh = Syntax::new(Language::for_path(path).unwrap(), &after).unwrap();
        assert_eq!(syntax.tokens(&after, 0..after.len_bytes()), fresh.tokens(&after, 0..after.len_bytes()));
        assert_eq!(syntax.tokens(&after, 0..2), [Token::Comment; 2]);
        assert!(!syntax.put_off.get());
    }

    #[test]
    fn a_tree_parsed_ahead_is_taken_only_for_its_own_text() {
        let text = "fn parsed_ahead() { let only_here = 1; }\n";
        let folder = crate::project::testing::TempProject::new(&[("ahead.rs", text)]);
        let path = folder.path("ahead.rs");
        assert!(parse_ahead(&path));
        let is_waiting = || matches!(*PARSED_AHEAD.lock().unwrap(), Ahead::Parsed { .. });
        assert!(is_waiting());

        let other = Rope::from_str("fn parsed_ahead() {}\n");
        let syntax = Syntax::for_path(&path, &other).unwrap();
        assert_eq!(syntax.tokens(&other, 0..2), [Token::Keyword; 2]);
        assert!(is_waiting(), "a tree of other text was taken");

        let same = Rope::from_str(text);
        let syntax = Syntax::for_path(&path, &same).unwrap();
        let fresh = Syntax::new(Language::for_path(&path).unwrap(), &same).unwrap();
        assert_eq!(syntax.tokens(&same, 0..text.len()), fresh.tokens(&same, 0..text.len()));
        assert!(matches!(*PARSED_AHEAD.lock().unwrap(), Ahead::Closed));
    }
}
