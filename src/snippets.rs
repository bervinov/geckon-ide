//! Snippets: short shapes of code that Tab puts in place of a prefix, with
//! places in them to type in one after another.
//!
//! Bodies are written as VS Code writes them, so the snippets people have
//! and those language servers send work unchanged:
//!
//! - `$1`, `$2`: places to type in, visited in order of their numbers;
//! - `${1:name}`: a place that starts out holding `name`, which may itself
//!   hold other places;
//! - `${1|one,two|}`: a place that starts out holding the first choice;
//! - `$0`: where the cursor ends up (the end of the text if it is missing);
//! - the same number twice: both are typed in at once;
//! - `$TM_SELECTED_TEXT`, `$TM_FILENAME`, `$TM_FILENAME_BASE`, or with a
//!   default as `${TM_FILENAME:name}`; others are left empty;
//! - `\$`, `\}` and `\\` for the characters themselves.
//!
//! The built-in snippets are here; the user's own are read from
//! `snippets.json` beside the settings, in the format of VS Code's
//! `.code-snippets` files:
//!
//! ```json
//! {
//!   "Print a value": {
//!     "scope": "rust",
//!     "prefix": "dbg",
//!     "body": ["dbg!(&$1);", "$0"],
//!     "description": "Prints what it is given, with where"
//!   }
//! }
//! ```

use std::collections::{BTreeMap, HashMap};
use std::ops::Range;
use std::path::Path;

use gpui::{App, Global};
use serde_json::Value;

use crate::display::TAB_SIZE;

/// What the file holds when geckon writes it out for the first time.
pub const STARTER: &str = "\
// Your own snippets. Saving this file puts them in force.
//
// Each has a name and says what to type before Tab (\"prefix\"), what to put
// there (\"body\", a line or a list of lines), and for which languages
// (\"scope\": names such as rust, python, go, javascript, typescript, tsx,
// separated by commas; leave it out for every language). In the body, $1
// and $2 are places to type in, ${1:name} one that starts out holding
// \"name\", and $0 where the cursor ends up. One with the prefix of a
// built-in snippet replaces it. Snippets copied from VS Code work as they are.
//
//   \"Print a value\": {
//     \"scope\": \"rust\",
//     \"prefix\": \"dbg\",
//     \"body\": [\"dbg!(&$1);\", \"$0\"],
//     \"description\": \"Prints what it is given, with where\"
//   }
{
}
";

/// A snippet: what to type before Tab, and what to put there.
#[derive(Clone, Debug, PartialEq)]
pub struct Snippet {
    pub prefix: String,
    pub body: String,
    pub description: String,
    /// The names of the languages it is for, as geckon names them; none
    /// for every language.
    pub languages: Vec<String>,
}

impl Snippet {
    fn is_for(&self, language: &str) -> bool {
        self.languages.is_empty() || self.languages.iter().any(|name| name == language)
    }
}

/// The user's own snippets, as last read from their file.
#[derive(Default)]
pub struct UserSnippets(pub Vec<Snippet>);

impl Global for UserSnippets {}

/// A body put into words: the text, and the places to type in.
#[derive(Debug, PartialEq)]
pub struct Expansion {
    pub text: String,
    /// The places in the order they are visited, each with every range it
    /// holds in `text`; the last is where the cursor ends up.
    pub stops: Vec<Vec<Range<usize>>>,
}

/// What the variables of a body stand for.
#[derive(Default)]
pub struct Variables {
    pub selected_text: String,
    /// The path of the file, if it has one.
    pub file: Option<std::path::PathBuf>,
}

impl Variables {
    fn get(&self, name: &str) -> Option<String> {
        let file = self.file.as_deref();
        match name {
            "TM_SELECTED_TEXT" => Some(self.selected_text.clone()),
            "TM_FILENAME" => file.and_then(Path::file_name).map(|name| name.to_string_lossy().into_owned()),
            "TM_FILENAME_BASE" => file.and_then(Path::file_stem).map(|name| name.to_string_lossy().into_owned()),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
enum Part {
    Text(String),
    /// A place to type in, with what it starts out holding.
    Place(u32, Vec<Part>),
    Variable(String, Vec<Part>),
}

/// Reads a body into its parts. `closing` is set inside `${...}`, where an
/// unescaped `}` ends the parts.
fn parse(chars: &mut std::iter::Peekable<std::str::Chars>, closing: bool) -> Vec<Part> {
    let mut parts = Vec::new();
    let mut text = String::new();
    let flush = |text: &mut String, parts: &mut Vec<Part>| {
        if !text.is_empty() {
            parts.push(Part::Text(std::mem::take(text)));
        }
    };
    while let Some(&ch) = chars.peek() {
        match ch {
            '\\' => {
                chars.next();
                match chars.peek() {
                    Some(&escaped @ ('$' | '}' | '\\')) => {
                        chars.next();
                        text.push(escaped);
                    }
                    _ => text.push('\\'),
                }
            }
            '}' if closing => break,
            '$' => {
                chars.next();
                match chars.peek() {
                    Some(digit) if digit.is_ascii_digit() => {
                        flush(&mut text, &mut parts);
                        parts.push(Part::Place(number(chars), Vec::new()));
                    }
                    Some(&first) if first == '_' || first.is_ascii_alphabetic() => {
                        flush(&mut text, &mut parts);
                        parts.push(Part::Variable(name(chars), Vec::new()));
                    }
                    Some('{') => {
                        let mut ahead = chars.clone();
                        ahead.next();
                        match braced(&mut ahead) {
                            Some(part) => {
                                *chars = ahead;
                                flush(&mut text, &mut parts);
                                parts.push(part);
                            }
                            None => text.push('$'),
                        }
                    }
                    _ => text.push('$'),
                }
            }
            _ => {
                chars.next();
                text.push(ch);
            }
        }
    }
    flush(&mut text, &mut parts);
    parts
}

fn number(chars: &mut std::iter::Peekable<std::str::Chars>) -> u32 {
    let mut number = 0u32;
    while let Some(digit) = chars.peek().and_then(|ch| ch.to_digit(10)) {
        chars.next();
        number = number.saturating_mul(10).saturating_add(digit);
    }
    number
}

fn name(chars: &mut std::iter::Peekable<std::str::Chars>) -> String {
    let mut name = String::new();
    while let Some(&ch) = chars.peek().filter(|ch| **ch == '_' || ch.is_ascii_alphanumeric()) {
        chars.next();
        name.push(ch);
    }
    name
}

/// What follows `${`, up to and with its `}`. `None` if it is not a place
/// or a variable after all, in which case the text stays as it is.
fn braced(chars: &mut std::iter::Peekable<std::str::Chars>) -> Option<Part> {
    let first = *chars.peek()?;
    if first.is_ascii_digit() {
        let number = number(chars);
        match chars.next()? {
            '}' => Some(Part::Place(number, Vec::new())),
            ':' => {
                let inner = parse(chars, true);
                (chars.next()? == '}').then_some(Part::Place(number, inner))
            }
            '|' => {
                // The choices, of which the first is what the place holds.
                let mut choice = String::new();
                let mut first = None;
                loop {
                    match chars.next()? {
                        '\\' => choice.extend(chars.next()),
                        ',' => {
                            first.get_or_insert(std::mem::take(&mut choice));
                        }
                        '|' => break,
                        other => choice.push(other),
                    }
                }
                let first = first.unwrap_or(choice);
                (chars.next()? == '}').then_some(Part::Place(number, vec![Part::Text(first)]))
            }
            _ => None,
        }
    } else if first == '_' || first.is_ascii_alphabetic() {
        let name = name(chars);
        match chars.next()? {
            '}' => Some(Part::Variable(name, Vec::new())),
            ':' => {
                let default = parse(chars, true);
                (chars.next()? == '}').then_some(Part::Variable(name, default))
            }
            _ => None,
        }
    } else {
        None
    }
}

/// What each place first written with something in it starts out holding,
/// for the places of the same number written bare.
fn defaults(parts: &[Part], found: &mut HashMap<u32, Vec<Part>>) {
    for part in parts {
        match part {
            Part::Place(number, inner) => {
                if !inner.is_empty() {
                    found.entry(*number).or_insert_with(|| inner.clone());
                }
                defaults(inner, found);
            }
            Part::Variable(_, default) => defaults(default, found),
            Part::Text(_) => {}
        }
    }
}

struct Writer<'a> {
    text: String,
    places: BTreeMap<u32, Vec<Range<usize>>>,
    defaults: HashMap<u32, Vec<Part>>,
    variables: &'a Variables,
    indent: &'a str,
    /// The places being written, so that one holding itself ends.
    within: Vec<u32>,
}

impl Writer<'_> {
    /// Text as the file is to have it: each line after the first indented as
    /// the line the snippet is put on, and tabs as spaces.
    fn push(&mut self, text: &str) {
        for ch in text.chars() {
            match ch {
                '\n' => {
                    self.text.push('\n');
                    self.text.push_str(self.indent);
                }
                '\t' => self.text.push_str(&" ".repeat(TAB_SIZE)),
                '\r' => {}
                other => self.text.push(other),
            }
        }
    }

    fn write(&mut self, parts: &[Part]) {
        for part in parts {
            match part {
                Part::Text(text) => self.push(text),
                Part::Place(number, inner) => {
                    let start = self.text.len();
                    if !self.within.contains(number) {
                        self.within.push(*number);
                        let inner = if inner.is_empty() {
                            self.defaults.get(number).cloned().unwrap_or_default()
                        } else {
                            inner.clone()
                        };
                        self.write(&inner);
                        self.within.pop();
                    }
                    self.places.entry(*number).or_default().push(start..self.text.len());
                }
                Part::Variable(name, default) => match self.variables.get(name) {
                    Some(value) if !value.is_empty() => self.push(&value),
                    _ => self.write(default),
                },
            }
        }
    }
}

/// Puts a body into words for a line indented by `indent`.
pub fn expand(body: &str, indent: &str, variables: &Variables) -> Expansion {
    let parts = parse(&mut body.chars().peekable(), false);
    let mut found = HashMap::new();
    defaults(&parts, &mut found);
    let mut writer = Writer {
        text: String::new(),
        places: BTreeMap::new(),
        defaults: found,
        variables,
        indent,
        within: Vec::new(),
    };
    writer.write(&parts);
    let end_of_text = writer.text.len();
    let end = writer.places.remove(&0).unwrap_or_else(|| std::iter::once(end_of_text..end_of_text).collect());
    let mut stops: Vec<Vec<Range<usize>>> = writer.places.into_values().collect();
    stops.push(end);
    Expansion { text: writer.text, stops }
}

/// The plain text of a body, as it is put into the file.
pub fn plain_text(body: &str) -> String {
    expand(body, "", &Variables::default()).text
}

/// The snippet whose prefix the text before the cursor ends with, for a
/// file in `language`: the one with the longest such prefix, the user's
/// before a built-in one. A prefix that starts with a letter must not be
/// the end of a longer word.
pub fn at_end_of(before: &str, language: &str, user: &[Snippet]) -> Option<Snippet> {
    let is_word = |ch: char| ch.is_alphanumeric() || ch == '_';
    let fits = |prefix: &str| {
        before
            .strip_suffix(prefix)
            .is_some_and(|rest| !prefix.is_empty() && !(prefix.starts_with(is_word) && rest.ends_with(is_word)))
    };
    let mine = user
        .iter()
        .filter(|snippet| snippet.is_for(language) && fits(&snippet.prefix))
        .max_by_key(|snippet| snippet.prefix.len());
    let built_in = built_in(language)
        .filter(|(prefix, ..)| fits(prefix))
        .max_by_key(|(prefix, ..)| prefix.len())
        .map(|(prefix, description, body)| Snippet {
            prefix: prefix.to_string(),
            body: body.to_string(),
            description: description.to_string(),
            languages: vec![language.to_string()],
        });
    match (mine, built_in) {
        (Some(mine), Some(built_in)) if built_in.prefix.len() > mine.prefix.len() => Some(built_in),
        (Some(mine), _) => Some(mine.clone()),
        (None, built_in) => built_in,
    }
}

/// Every snippet for a file in `language`: the user's, then the built-in
/// ones whose prefix the user has not taken.
pub fn for_language(language: &str, user: &[Snippet]) -> Vec<Snippet> {
    let mut all: Vec<Snippet> = user.iter().filter(|snippet| snippet.is_for(language)).cloned().collect();
    for (prefix, description, body) in built_in(language) {
        if !all.iter().any(|snippet| snippet.prefix == prefix) {
            all.push(Snippet {
                prefix: prefix.to_string(),
                body: body.to_string(),
                description: description.to_string(),
                languages: vec![language.to_string()],
            });
        }
    }
    all
}

type BuiltIn = (&'static str, &'static str, &'static str);

const RUST: &[BuiltIn] = &[
    ("fn", "A function", "fn ${1:name}($2)${3: -> ${4:()}} {\n\t$0\n}"),
    ("test", "A test", "#[test]\nfn ${1:name}() {\n\t$0\n}"),
    ("tests", "A module of tests", "#[cfg(test)]\nmod tests {\n\tuse super::*;\n\n\t#[test]\n\tfn ${1:name}() {\n\t\t$0\n\t}\n}"),
    ("impl", "An impl block", "impl ${1:Type} {\n\t$0\n}"),
    ("struct", "A struct", "struct ${1:Name} {\n\t$0\n}"),
    ("enum", "An enum", "enum ${1:Name} {\n\t$0\n}"),
    ("match", "A match", "match ${1:value} {\n\t${2:pattern} => $0,\n}"),
    ("iflet", "An if let", "if let ${1:Some(value)} = ${2:option} {\n\t$0\n}"),
    ("for", "A for loop", "for ${1:item} in ${2:items} {\n\t$0\n}"),
    ("derive", "A derive", "#[derive(${1:Debug, Clone})]"),
];

const PYTHON: &[BuiltIn] = &[
    ("def", "A function", "def ${1:name}($2):\n\t${0:pass}"),
    ("class", "A class", "class ${1:Name}:\n\tdef __init__(self$2):\n\t\t${0:pass}"),
    ("test", "A test", "def test_${1:name}():\n\t${0:pass}"),
    ("ifmain", "Run as a script", "if __name__ == \"__main__\":\n\t${0:main()}"),
    ("for", "A for loop", "for ${1:item} in ${2:items}:\n\t${0:pass}"),
    ("with", "A with block", "with ${1:open(path)} as ${2:file}:\n\t${0:pass}"),
    ("try", "A try block", "try:\n\t${1:pass}\nexcept ${2:Exception} as ${3:error}:\n\t${0:raise}"),
];

const GO: &[BuiltIn] = &[
    ("func", "A function", "func ${1:name}($2) $3{\n\t$0\n}"),
    ("iferr", "Return the error", "if err != nil {\n\treturn ${1:err}\n}"),
    ("test", "A test", "func Test${1:Name}(t *testing.T) {\n\t$0\n}"),
    ("for", "A for loop", "for ${1:i} := 0; $1 < ${2:n}; $1++ {\n\t$0\n}"),
    ("forr", "A for range loop", "for ${1:_}, ${2:item} := range ${3:items} {\n\t$0\n}"),
    ("struct", "A struct", "type ${1:Name} struct {\n\t$0\n}"),
];

const JAVASCRIPT: &[BuiltIn] = &[
    ("fn", "A function", "function ${1:name}($2) {\n\t$0\n}"),
    ("af", "An arrow function", "($1) => {\n\t$0\n}"),
    ("log", "Print to the console", "console.log($1);$0"),
    ("describe", "A group of tests", "describe(\"${1:name}\", () => {\n\t$0\n});"),
    ("test", "A test", "test(\"${1:name}\", () => {\n\t$0\n});"),
    ("it", "A test", "it(\"${1:does something}\", () => {\n\t$0\n});"),
    ("imp", "An import", "import { $2 } from \"${1:module}\";$0"),
    ("for", "A for of loop", "for (const ${1:item} of ${2:items}) {\n\t$0\n}"),
];

/// The built-in snippets for a language, as (prefix, description, body).
pub fn built_in(language: &str) -> impl Iterator<Item = (&'static str, &'static str, &'static str)> {
    let set: &[BuiltIn] = match language {
        "Rust" => RUST,
        "Python" => PYTHON,
        "Go" => GO,
        "JavaScript" | "TypeScript" | "TSX" => JAVASCRIPT,
        _ => &[],
    };
    set.iter().copied()
}

/// The language geckon means by a name in a snippet's scope: its own names
/// in any case, and the names VS Code gives languages.
fn language_named(scope: &str) -> Option<&'static str> {
    let scope = scope.trim().to_lowercase();
    let named = match scope.as_str() {
        "typescriptreact" => "TSX",
        "javascriptreact" => "JavaScript",
        "cpp" => "C++",
        "shellscript" | "bash" | "sh" => "Shell",
        "jsonc" => "JSON",
        _ => return crate::syntax::Language::for_name(&scope).map(|language| language.name),
    };
    Some(named)
}

/// A line or a list of lines, as `prefix` and `body` may be written.
fn lines(value: &Value) -> Option<Vec<String>> {
    match value {
        Value::String(text) => Some(vec![text.clone()]),
        Value::Array(items) => items.iter().map(|item| item.as_str().map(str::to_string)).collect(),
        _ => None,
    }
}

/// Reads the text of a snippets file. What can be understood of it is given
/// back along with what is wrong with the rest, snippet by snippet.
pub fn parse_file(text: &str) -> (Vec<Snippet>, Vec<String>) {
    // Lines of comment are allowed, and blanked rather than dropped so that
    // an error still names the right line.
    let json: String = text
        .lines()
        .map(|line| if line.trim_start().starts_with("//") { "" } else { line })
        .collect::<Vec<_>>()
        .join("\n");
    if json.trim().is_empty() {
        return (Vec::new(), Vec::new());
    }
    let saved: Value = match serde_json::from_str(&json) {
        Ok(saved) => saved,
        Err(cause) => return (Vec::new(), vec![format!("not valid JSON: {cause}")]),
    };
    let Some(saved) = saved.as_object() else {
        return (Vec::new(), vec!["the file must be a JSON object of named snippets".to_string()]);
    };
    let mut snippets = Vec::new();
    let mut wrong = Vec::new();
    for (name, entry) in saved {
        let Some(prefixes) = lines(&entry["prefix"]).filter(|prefixes| !prefixes.is_empty()) else {
            wrong.push(format!("\"{name}\" has no \"prefix\""));
            continue;
        };
        let Some(body) = lines(&entry["body"]) else {
            wrong.push(format!("\"{name}\" has no \"body\" (a line or a list of lines)"));
            continue;
        };
        let mut languages = Vec::new();
        if let Some(scope) = entry["scope"].as_str() {
            for word in scope.split(',').filter(|word| !word.trim().is_empty()) {
                match language_named(word) {
                    Some(language) => languages.push(language.to_string()),
                    None => wrong.push(format!("\"{name}\": geckon has no language called \"{}\"", word.trim())),
                }
            }
            if languages.is_empty() {
                continue;
            }
        }
        let description = entry["description"].as_str().unwrap_or(name).to_string();
        for prefix in prefixes {
            snippets.push(Snippet {
                prefix,
                body: body.join("\n"),
                description: description.clone(),
                languages: languages.clone(),
            });
        }
    }
    (snippets, wrong)
}

/// Puts the snippets of a file's text in force, and says what was wrong.
pub fn apply(text: &str, cx: &mut App) -> Vec<String> {
    let (snippets, wrong) = parse_file(text);
    cx.set_global(UserSnippets(snippets));
    wrong
}

/// Reads a snippets file and puts it in force. A file that is not there
/// leaves only the built-in snippets.
pub fn load(file: &Path, cx: &mut App) -> Vec<String> {
    apply(&std::fs::read_to_string(file).unwrap_or_default(), cx)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expanded(body: &str) -> (String, Vec<Vec<Range<usize>>>) {
        let expansion = expand(body, "", &Variables::default());
        (expansion.text, expansion.stops)
    }

    #[test]
    fn places_are_visited_in_order_and_the_end_comes_last() {
        assert_eq!(expanded("println!($0)"), ("println!()".into(), vec![vec![9..9]]));
        assert_eq!(
            expanded("for ${1:item} in ${2:items} {\n\t$0\n}"),
            ("for item in items {\n    \n}".into(), vec![vec![4..8], vec![12..17], vec![24..24]])
        );
        // No $0: the cursor ends after the text.
        assert_eq!(expanded("f($2, $1)"), ("f(, )".into(), vec![vec![4..4], vec![2..2], vec![5..5]]));
        assert_eq!(expanded("plain"), ("plain".into(), vec![vec![5..5]]));
    }

    #[test]
    fn places_hold_others_and_choices_and_mirrors() {
        assert_eq!(expanded("${1:fn ${2:name}()}"), ("fn name()".into(), vec![vec![0..9], vec![3..7], vec![9..9]]));
        assert_eq!(expanded("${1|one,two|} $0"), ("one ".into(), vec![vec![0..3], vec![4..4]]));
        // A place written twice holds the same text at both, its default
        // written at either.
        assert_eq!(expanded("$1 = ${1:x};"), ("x = x;".into(), vec![vec![0..1, 4..5], vec![6..6]]));
        // One that holds itself does not go on for ever.
        assert_eq!(expanded("${1:a$1}").0, "a");
    }

    #[test]
    fn escapes_and_what_is_not_a_place_stay_as_text() {
        assert_eq!(expanded("cost: \\$5 \\} \\\\ \\n").0, "cost: $5 } \\ \\n");
        assert_eq!(expanded("a $ b ${ c").0, "a $ b ${ c");
        assert_eq!(expanded("${1:unclosed").0, "${1:unclosed");
    }

    #[test]
    fn lines_take_the_indent_and_tabs_become_spaces() {
        let expansion = expand("if x {\n\t$0\n}", "  ", &Variables::default());
        assert_eq!(expansion.text, "if x {\n      \n  }");
        assert_eq!(expansion.stops, vec![vec![13..13]]);
    }

    #[test]
    fn variables_are_filled_in_or_fall_back() {
        let variables = Variables { selected_text: String::new(), file: Some("/p/src/main.rs".into()) };
        let expansion = expand("$TM_FILENAME ${TM_FILENAME_BASE} ${TM_SELECTED_TEXT:none} $UNKNOWN.", "", &variables);
        assert_eq!(expansion.text, "main.rs main none .");
        assert_eq!(plain_text("${1:a}${2|x,y|}$0"), "ax");
    }

    #[test]
    fn the_longest_prefix_wins_and_the_users_come_first() {
        let found = |before: &str, language: &str, user: &[Snippet]| at_end_of(before, language, user).map(|snippet| snippet.body);
        assert_eq!(found("    for", "Go", &[]), Some(GO[3].2.to_string()));
        assert_eq!(found("forr", "Go", &[]), Some(GO[4].2.to_string()));
        // Not the end of a longer word, and not a language without them.
        assert_eq!(found("before", "Go", &[]), None);
        assert_eq!(found("for", "Markdown", &[]), None);
        let mine = Snippet { prefix: "for".into(), body: "mine".into(), description: String::new(), languages: vec!["Go".into()] };
        let everywhere = Snippet { prefix: "@@".into(), body: "at".into(), description: String::new(), languages: vec![] };
        let user = [mine, everywhere];
        assert_eq!(found("for", "Go", &user), Some("mine".into()));
        assert_eq!(found("forr", "Go", &user), Some(GO[4].2.to_string()));
        assert_eq!(found("for", "Rust", &user), Some(RUST[8].2.to_string()));
        assert_eq!(found("x@@", "Markdown", &user), Some("at".into()));
    }

    #[test]
    fn a_languages_snippets_are_the_users_then_the_built_in_ones() {
        let mine = Snippet { prefix: "for".into(), body: "mine".into(), description: "Mine".into(), languages: vec!["Go".into()] };
        let elsewhere = Snippet { prefix: "x".into(), body: "x".into(), description: String::new(), languages: vec!["Rust".into()] };
        let all = for_language("Go", &[mine, elsewhere]);
        let prefixes: Vec<&str> = all.iter().map(|snippet| snippet.prefix.as_str()).collect();
        assert_eq!(prefixes, ["for", "func", "iferr", "test", "forr", "struct"]);
        assert_eq!(all[0].body, "mine");
        assert!(for_language("Markdown", &[]).is_empty());
    }

    #[test]
    fn every_built_in_snippet_reads() {
        for language in ["Rust", "Python", "Go", "JavaScript"] {
            for (prefix, _, body) in built_in(language) {
                let expansion = expand(body, "", &Variables::default());
                assert!(!expansion.text.contains('$'), "{language} {prefix}: {}", expansion.text);
            }
        }
    }

    #[test]
    fn the_users_file_is_read_as_vs_code_writes_it() {
        let (snippets, wrong) = parse_file(STARTER);
        assert_eq!((snippets, wrong), (Vec::new(), Vec::new()));
        let text = r#"
// a comment
{
  "Print": {"scope": "rust,typescriptreact", "prefix": ["dbg", "pr"], "body": ["dbg!($1);", "$0"]},
  "Everywhere": {"prefix": "now", "body": "x", "description": "Said"},
  "No prefix": {"body": "x"},
  "Elsewhere": {"scope": "cobol", "prefix": "c", "body": "x"}
}"#;
        let (snippets, wrong) = parse_file(text);
        let summary: Vec<(String, String, String, Vec<String>)> = snippets
            .into_iter()
            .map(|snippet| (snippet.prefix, snippet.body, snippet.description, snippet.languages))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("dbg".into(), "dbg!($1);\n$0".into(), "Print".into(), vec!["Rust".into(), "TSX".into()]),
                ("pr".into(), "dbg!($1);\n$0".into(), "Print".into(), vec!["Rust".into(), "TSX".into()]),
                ("now".into(), "x".into(), "Said".into(), vec![]),
            ]
        );
        assert_eq!(wrong, vec!["\"No prefix\" has no \"prefix\"".to_string(), "\"Elsewhere\": geckon has no language called \"cobol\"".to_string()]);
        assert!(parse_file("[1]").1[0].contains("JSON object"));
        assert!(parse_file("{").1[0].starts_with("not valid JSON"));
    }
}
