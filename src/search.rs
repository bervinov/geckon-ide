//! Finding text: in one text, and across the files of a folder.
//!
//! Matching is "smart case": a query written all in lowercase finds any
//! capitalization, and one with a capital letter in it is taken literally.
//! A query can also be a regular expression.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub(crate) mod cache;

pub use cache::{TextCache, warm};

/// The cache of file text every search of the editor shares. A watcher of
/// the folder tells it what has changed; see `TextCache::set_watched`.
pub fn text_cache() -> &'static TextCache {
    cache::shared()
}

/// Files larger than this are skipped when searching a folder: they are
/// almost never source code, and reading them would stall the search.
const MAX_SEARCHED_BYTES: u64 = 2 * 1024 * 1024;
/// The longest piece of a line shown for a match.
const MAX_SHOWN_LINE: usize = 240;

/// What to look for: plain text, or a regular expression.
pub struct Matcher {
    query: String,
    /// Set when the query is to be read as a regular expression.
    pattern: Option<regex::Regex>,
    /// For plain lowercase ASCII, the query as a pattern that folds ASCII
    /// case and nothing else: the same matches as `find_all`'s comparison
    /// at every byte, found by skipping ahead to where they can start,
    /// which makes searching text kept in memory several times faster.
    folded: Option<regex::bytes::Regex>,
}

impl Matcher {
    /// A matcher for `query`. As a regular expression it may fail to parse;
    /// the error says where, in the user's own terms.
    pub fn new(query: &str, is_regex: bool) -> Result<Self, String> {
        let pattern = if is_regex && !query.is_empty() {
            let pattern = regex::RegexBuilder::new(query)
                .case_insensitive(!query.chars().any(char::is_uppercase))
                // `^` and `$` are about lines, as they are in an editor.
                .multi_line(true)
                .build()
                .map_err(|cause| match cause {
                    regex::Error::Syntax(message) => {
                        // The last line of the message is the one that names the fault.
                        let fault = message.lines().last().unwrap_or("it is not valid");
                        format!("Bad pattern: {}", fault.trim_start_matches("error: "))
                    }
                    other => format!("Bad pattern: {other}"),
                })?;
            Some(pattern)
        } else {
            None
        };
        let folded = (!is_regex && !query.is_empty() && query.is_ascii() && !query.chars().any(char::is_uppercase))
            .then(|| regex::bytes::RegexBuilder::new(&regex::escape(query)).case_insensitive(true).unicode(false).build().ok())
            .flatten();
        Ok(Self {
            query: query.to_string(),
            pattern,
            folded,
        })
    }

    /// Where the query occurs in `text`, in order and without overlaps.
    /// Stops after `limit` matches.
    pub fn find_all(&self, text: &str, limit: usize) -> Vec<Range<usize>> {
        if let Some(folded) = &self.folded {
            return folded.find_iter(text.as_bytes()).map(|found| found.range()).take(limit).collect();
        }
        match &self.pattern {
            None => find_all(text, &self.query, limit),
            // A pattern such as `x*` matches nothing at every position;
            // those matches are of no use to anyone.
            Some(pattern) => pattern
                .find_iter(text)
                .map(|found| found.range())
                .filter(|range| !range.is_empty())
                .take(limit)
                .collect(),
        }
    }
}

/// Where the plain text `query` occurs in `text`, in order and without
/// overlaps. Stops after `limit` matches.
pub fn find_all(text: &str, query: &str, limit: usize) -> Vec<Range<usize>> {
    let mut matches = Vec::new();
    if query.is_empty() {
        return matches;
    }
    if query.chars().any(char::is_uppercase) {
        for (start, found) in text.match_indices(query).take(limit) {
            matches.push(start..start + found.len());
        }
    } else if query.is_ascii() {
        // An ASCII query can only start on a char boundary of valid UTF-8,
        // so the text can be scanned as bytes.
        let (text, query) = (text.as_bytes(), query.as_bytes());
        let mut start = 0;
        while start + query.len() <= text.len() && matches.len() < limit {
            if text[start..start + query.len()].eq_ignore_ascii_case(query) {
                matches.push(start..start + query.len());
                start += query.len();
            } else {
                start += 1;
            }
        }
    } else {
        let query: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
        let mut skip_until = 0;
        for (start, _) in text.char_indices() {
            if start < skip_until {
                continue;
            }
            if let Some(len) = folded_prefix_len(&text[start..], &query) {
                matches.push(start..start + len);
                skip_until = start + len;
                if matches.len() == limit {
                    break;
                }
            }
        }
    }
    matches
}

/// The byte length of the start of `text` that equals the lowercase `query`
/// when lowercased itself, if `text` starts that way.
fn folded_prefix_len(text: &str, query: &[char]) -> Option<usize> {
    let mut wanted = query.iter();
    for (index, ch) in text.char_indices() {
        for lower in ch.to_lowercase() {
            match wanted.next() {
                Some(expected) if *expected == lower => {}
                Some(_) => return None,
                // The query ran out in the middle of this char's lowercase form.
                None => return None,
            }
        }
        if wanted.len() == 0 {
            return Some(index + ch.len_utf8());
        }
    }
    None
}

/// One line of a file in which the query was found.
#[derive(Clone, Debug, PartialEq)]
pub struct FileMatch {
    /// Relative to the searched folder.
    pub path: PathBuf,
    /// One-based.
    pub line: usize,
    /// One-based, in chars.
    pub column: usize,
    /// The line, without leading whitespace and cut to a sensible length.
    pub text: String,
    /// The match inside `text`.
    pub range: Range<usize>,
}

#[derive(Debug, Default, PartialEq)]
pub struct FileMatches {
    pub matches: Vec<FileMatch>,
    /// There were more matches than the limit allowed.
    pub truncated: bool,
}

/// Searches `files`, given relative to `root`, for `query`. `unsaved` holds
/// the current text of files that are open with changes not yet on disk; it
/// is searched instead of the stale copy on disk. The search gives up early
/// when `cancelled` is set.
///
/// The text of the files is kept in memory once read (see `TextCache`), so
/// that a second search does not open them again. Opening is what a first
/// search spends its time on, and it is done one file at a time: reading
/// on several threads at once was tried, and on an Apple-silicon Mac it
/// took twice as long (see `ROADMAP.md`).
pub fn search_files(
    root: &Path,
    files: &Arc<Vec<PathBuf>>,
    unsaved: &HashMap<PathBuf, String>,
    query: &Matcher,
    limit: usize,
    cancelled: &AtomicBool,
) -> FileMatches {
    search_files_in(text_cache(), root, files, unsaved, query, limit, cancelled)
}

/// `search_files`, with the text of the files kept in `cache`.
pub fn search_files_in(
    cache: &TextCache,
    root: &Path,
    files: &Arc<Vec<PathBuf>>,
    unsaved: &HashMap<PathBuf, String>,
    query: &Matcher,
    limit: usize,
    cancelled: &AtomicBool,
) -> FileMatches {
    let mut found = FileMatches::default();
    let mut texts = cache.reader(root, files);
    for (index, path) in files.iter().enumerate() {
        if cancelled.load(Ordering::Relaxed) {
            break;
        }
        let from_disk;
        let text = match unsaved.get(path) {
            Some(text) => text.as_str(),
            None => match texts.text(index) {
                Some(text) => {
                    from_disk = text;
                    &*from_disk
                }
                None => continue,
            },
        };
        let room = limit - found.matches.len();
        let ranges = query.find_all(text, room + 1);
        if ranges.len() > room {
            found.truncated = true;
        }
        found.matches.extend(
            line_matches(text, &ranges[..ranges.len().min(room)])
                .into_iter()
                .map(|(line, column, text, range)| FileMatch {
                    path: path.clone(),
                    line,
                    column,
                    text,
                    range,
                }),
        );
        if found.truncated {
            break;
        }
    }
    found
}

/// The one edit that puts `replacement` in place of every one of
/// `matches`, which are in order and apart: what to replace, from the first
/// match to the last, and the text to put there, with what lies between the
/// matches carried over. `None` if there is nothing to replace.
pub fn replacing(text: &str, matches: &[Range<usize>], replacement: &str) -> Option<(Range<usize>, String)> {
    let (first, last) = (matches.first()?, matches.last()?);
    let mut replaced = String::new();
    let mut copied_to = first.start;
    for range in matches {
        replaced.push_str(&text[copied_to..range.start]);
        replaced.push_str(replacement);
        copied_to = range.end;
    }
    Some((first.start..last.end, replaced))
}

/// What replacing across files came to.
#[derive(Debug, Default, PartialEq)]
pub struct Replaced {
    /// How many matches were replaced, in how many files.
    pub matches: usize,
    pub files: usize,
    /// The files that could not be written, and why.
    pub failed: Vec<(PathBuf, String)>,
}

/// Replaces every match of `query` in `files`, given relative to `root`,
/// with `replacement`, writing each changed file back to disk. The files
/// in `open` are left alone: they are changed in the editor instead, where
/// the change can be undone. Stops early when `cancelled` is set.
pub fn replace_in_files(
    root: &Path,
    files: &[PathBuf],
    open: &HashSet<PathBuf>,
    query: &Matcher,
    replacement: &str,
    cancelled: &AtomicBool,
) -> Replaced {
    let mut done = Replaced::default();
    for path in files.iter().filter(|path| !open.contains(*path)) {
        if cancelled.load(Ordering::Relaxed) {
            break;
        }
        let file = root.join(path);
        let Some(text) = read_text(&file) else {
            continue;
        };
        let matches = query.find_all(&text, usize::MAX);
        let Some((span, replaced)) = replacing(&text, &matches, replacement) else {
            continue;
        };
        let new_text = format!("{}{replaced}{}", &text[..span.start], &text[span.end..]);
        let written = fs::write(&file, new_text);
        // Whatever came of it, what was kept of the file may be out of
        // date now.
        text_cache().forget_written(std::slice::from_ref(&file));
        match written {
            Ok(()) => {
                done.matches += matches.len();
                done.files += 1;
            }
            Err(cause) => done.failed.push((path.clone(), cause.to_string())),
        }
    }
    done
}

/// The text of a file, unless it is too large, binary or not UTF-8.
fn read_text(path: &Path) -> Option<String> {
    if fs::metadata(path).ok()?.len() > MAX_SEARCHED_BYTES {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    if bytes.contains(&0) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

/// Turns match offsets into what is shown for them: the one-based line and
/// column, the line's text and the match's place in it. `ranges` are sorted.
///
/// Each part of the text is read once, however many matches a line holds:
/// a minified file is one line of a megabyte or two, and reading it from
/// its start again for every match took 110 ms for 2,000 matches of a
/// word, against 0.15 ms now.
pub fn line_matches(text: &str, ranges: &[Range<usize>]) -> Vec<(usize, usize, String, Range<usize>)> {
    let mut shown = Vec::with_capacity(ranges.len());
    let mut line = 1;
    let mut line_start = 0;
    // Newlines before this offset have been counted.
    let mut scanned = 0;
    // The end and the indent of the line at `line_start`, once found.
    let mut this_line: Option<(usize, usize)> = None;
    // An offset on the line, and how many chars lie before it on the line.
    let mut counted = (0, 0);
    for range in ranges {
        // Walk forward to the line the match starts on.
        let passed = &text[scanned..range.start];
        if let Some(last) = passed.rfind('\n') {
            line += passed.bytes().filter(|byte| *byte == b'\n').count();
            line_start = scanned + last + 1;
            this_line = None;
            counted = (line_start, 0);
        }
        scanned = range.start;
        let (line_end, indent) = *this_line.get_or_insert_with(|| {
            let line_end = text[line_start..].find('\n').map_or(text.len(), |newline| line_start + newline);
            let whole = text[line_start..line_end].trim_end_matches('\r');
            (line_end, whole.len() - whole.trim_start().len())
        });
        let whole = text[line_start..line_end].trim_end_matches('\r');
        counted = (range.start, counted.1 + text[counted.0..range.start].chars().count());
        let column = counted.1 + 1;

        // Show the line from its first non-blank char, or from a little before
        // the match if that lies far into a long line.
        let match_start = range.start - line_start;
        let mut from = indent.min(match_start);
        if match_start - from > MAX_SHOWN_LINE / 2 {
            from = match_start - MAX_SHOWN_LINE / 4;
            while !whole.is_char_boundary(from) {
                from -= 1;
            }
        }
        let mut to = whole.len().min(from + MAX_SHOWN_LINE);
        while !whole.is_char_boundary(to) {
            to -= 1;
        }
        let match_end = (range.end - line_start).clamp(match_start, to.max(match_start));
        shown.push((
            line,
            column,
            whole[from..to.max(match_end)].to_string(),
            match_start - from..match_end - from,
        ));
    }
    shown
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::testing::TempProject;

    /// How matches were shown before each part of the text was read once.
    fn line_matches_the_simple_way(text: &str, ranges: &[Range<usize>]) -> Vec<(usize, usize, String, Range<usize>)> {
        let mut shown = Vec::with_capacity(ranges.len());
        let mut line = 1;
        let mut line_start = 0;
        for range in ranges {
            // Walk forward to the line the match starts on.
            while let Some(newline) = text[line_start..range.start].find('\n') {
                line_start += newline + 1;
                line += 1;
            }
            let line_end = text[line_start..]
                .find('\n')
                .map_or(text.len(), |newline| line_start + newline);
            let whole = text[line_start..line_end].trim_end_matches('\r');
            let column = text[line_start..range.start].chars().count() + 1;

            // Show the line from its first non-blank char, or from a little before
            // the match if that lies far into a long line.
            let indent = whole.len() - whole.trim_start().len();
            let match_start = range.start - line_start;
            let mut from = indent.min(match_start);
            if match_start - from > MAX_SHOWN_LINE / 2 {
                from = match_start - MAX_SHOWN_LINE / 4;
                while !whole.is_char_boundary(from) {
                    from -= 1;
                }
            }
            let mut to = whole.len().min(from + MAX_SHOWN_LINE);
            while !whole.is_char_boundary(to) {
                to -= 1;
            }
            let match_end = (range.end - line_start).clamp(match_start, to.max(match_start));
            shown.push((
                line,
                column,
                whole[from..to.max(match_end)].to_string(),
                match_start - from..match_end - from,
            ));
        }
        shown
    }

    #[test]
    fn matches_are_shown_as_they_were_however_many_share_a_line() {
        use crate::project::testing::Random;
        let mut random = Random::new(5);
        let pieces = ["needle", " ", "  ", "\t", "\n", "\r\n", "é", "ナ", "x", "needleneedle", "\n\n"];
        for _ in 0..300 {
            let text: String = (0..random.below(400)).map(|_| *random.pick(&pieces).unwrap()).collect();
            let ranges = find_all(&text, "needle", usize::MAX);
            assert_eq!(line_matches(&text, &ranges), line_matches_the_simple_way(&text, &ranges), "{text:?}");
        }
        // One line of two megabytes, as a minified file is, with a match
        // every few bytes: read once, it takes a moment.
        let text = "a needle ".repeat(2 * 1024 * 1024 / 9);
        let ranges = find_all(&text, "needle", 2000);
        let start = std::time::Instant::now();
        let shown = line_matches(&text, &ranges);
        assert!(start.elapsed() < std::time::Duration::from_millis(200), "{:?}", start.elapsed());
        assert_eq!(shown[1999].1, 2000 * 9 - 6);
    }

    /// Not a test: how long showing 2,000 matches on one line of two
    /// megabytes takes, the old way and the new. Run with `cargo test
    /// --release --offline -- --ignored measure_line_matches --nocapture`.
    #[test]
    #[ignore]
    fn measure_line_matches_on_one_long_line() {
        let text = "a needle ".repeat(2 * 1024 * 1024 / 9);
        let ranges = find_all(&text, "needle", 2000);
        for (how, way) in [("before", line_matches_the_simple_way as fn(&str, &[Range<usize>]) -> _), ("after", line_matches)] {
            let mut times: Vec<std::time::Duration> = (0..5)
                .map(|_| {
                    let start = std::time::Instant::now();
                    std::hint::black_box(way(&text, &ranges));
                    start.elapsed()
                })
                .collect();
            times.sort();
            println!("{how}: median {:?}, fastest {:?}, slowest {:?}", times[2], times[0], times[4]);
        }
    }

    #[test]
    fn lowercase_queries_ignore_case_and_others_do_not() {
        let text = "Foo foo FOO";
        assert_eq!(find_all(text, "foo", 99), [0..3, 4..7, 8..11]);
        assert_eq!(find_all(text, "Foo", 99), [0..3]);
        assert_eq!(find_all(text, "foo", 2), [0..3, 4..7]);
        assert!(find_all(text, "", 99).is_empty());
        assert!(find_all(text, "bar", 99).is_empty());
        // Matches do not overlap.
        assert_eq!(find_all("aaaa", "aa", 99), [0..2, 2..4]);
    }

    #[test]
    fn other_alphabets_are_matched_without_regard_to_case() {
        let text = "Привет, привет! ПРИВЕТ";
        let found = find_all(text, "привет", 99);
        assert_eq!(found.len(), 3);
        assert_eq!(&text[found[2].clone()], "ПРИВЕТ");
        assert_eq!(find_all(text, "Привет", 99).len(), 1);
        // An ASCII query in non-ASCII text lands on char boundaries.
        let found = find_all("я Rust и rust", "rust", 99);
        assert_eq!(found.len(), 2);
    }

    #[test]
    fn a_plain_query_finds_the_same_however_it_is_searched_for() {
        let text = "Foo fOO foo aaaa a.b( A.B( \u{212a}elvin kelvin \u{17f}un sun Straße STRASSE";
        for query in ["foo", "aa", "a.b(", "kelvin", "sun", "stra", "Foo", "straße", "x"] {
            let matcher = Matcher::new(query, false).unwrap();
            for limit in [1, 2, 99] {
                assert_eq!(matcher.find_all(text, limit), find_all(text, query, limit), "{query} {limit}");
            }
        }
    }

    #[test]
    fn a_query_can_be_a_regular_expression() {
        let text = "fn alpha() {}\nfn Beta() {}\nlet fn_count = 2;\n";
        let find = |pattern: &str| -> Vec<&str> {
            let matcher = Matcher::new(pattern, true).unwrap();
            matcher.find_all(text, 99).into_iter().map(|range| &text[range]).collect()
        };
        assert_eq!(find(r"^fn \w+"), ["fn alpha", "fn Beta"]);
        // Smart case applies to patterns too.
        assert_eq!(find("beta"), ["Beta"]);
        assert_eq!(find("Alpha"), Vec::<&str>::new());
        assert_eq!(find(r"\d+;$"), ["2;"]);
        // Matches of nothing are left out, however many there are.
        assert_eq!(find("z*"), Vec::<&str>::new());

        let error = Matcher::new("fn (", true).err().unwrap();
        assert!(error.starts_with("Bad pattern: "), "{error}");
        // The same text is fine when it is not a pattern.
        let literal = Matcher::new("fn (", false).unwrap();
        assert_eq!(literal.find_all("call fn (x)", 9), [5..9]);
    }

    #[test]
    fn a_folder_is_searched_file_by_file() {
        let folder = TempProject::new(&[
            ("src/a.rs", "fn alpha() {}\n    let needle = 1;\n"),
            ("src/b.rs", "// Needle here and needle there\n"),
            ("image.bin", "needle\0binary"),
        ]);
        let files: Arc<Vec<PathBuf>> = Arc::new(
            ["image.bin", "src/a.rs", "src/b.rs", "src/gone.rs"]
                .iter()
                .map(PathBuf::from)
                .collect(),
        );
        let cancelled = AtomicBool::new(false);
        let needle = Matcher::new("needle", false).unwrap();
        let found = search_files(&folder.root, &files, &HashMap::new(), &needle, 99, &cancelled);
        assert!(!found.truncated);
        let shown: Vec<String> = found
            .matches
            .iter()
            .map(|m| format!("{}:{}:{} {}", m.path.display(), m.line, m.column, &m.text[m.range.clone()]))
            .collect();
        assert_eq!(shown, ["src/a.rs:2:9 needle", "src/b.rs:1:4 Needle", "src/b.rs:1:20 needle"]);
        // The line is shown without its indentation.
        assert_eq!(found.matches[0].text, "let needle = 1;");

        // The limit cuts the list short and says so.
        let found = search_files(&folder.root, &files, &HashMap::new(), &needle, 2, &cancelled);
        assert_eq!((found.matches.len(), found.truncated), (2, true));

        // A pattern is matched line by line across the same files.
        let pattern = Matcher::new(r"^\s+let \w+", true).unwrap();
        let found = search_files(&folder.root, &files, &HashMap::new(), &pattern, 99, &cancelled);
        assert_eq!(found.matches.len(), 1);
        // The match takes in the indentation, so the line is shown with it.
        assert_eq!(&found.matches[0].text[found.matches[0].range.clone()], "    let needle");

        // Unsaved text is searched in place of the file on disk.
        let unsaved = HashMap::from([(PathBuf::from("src/a.rs"), "nothing".to_string())]);
        let found = search_files(&folder.root, &files, &unsaved, &needle, 99, &cancelled);
        assert_eq!(found.matches.len(), 2);

        cancelled.store(true, Ordering::Relaxed);
        let found = search_files(&folder.root, &files, &HashMap::new(), &needle, 99, &cancelled);
        assert_eq!(found, FileMatches::default());
    }

    #[test]
    fn searching_again_finds_what_is_on_disk_now() {
        let mut files: Vec<(String, String)> = (0..12).map(|file| (format!("src/file_{file:02}.rs"), format!("fn f{file}() {{}}\n"))).collect();
        files[3].1.push_str("let needle = 3;\n");
        files[7].1.push_str("let needle = 7;\n");
        files.push(("ignored.rs".into(), "let needle = 0;\n".into()));
        files.push((".gitignore".into(), "ignored.rs\n".into()));
        let folder = TempProject::new(&files.iter().map(|(path, text)| (path.as_str(), text.as_str())).collect::<Vec<_>>());
        // Nothing waits to be kept: these files were all written just now.
        let cache = TextCache::new(64 * 1024 * 1024, std::time::Duration::ZERO);
        let needle = Matcher::new("needle", false).unwrap();
        let search = |cache: &TextCache, files: &Arc<Vec<PathBuf>>| -> Vec<String> {
            let found = search_files_in(cache, &folder.root, files, &HashMap::new(), &needle, 99, &AtomicBool::new(false));
            found.matches.iter().map(|m| format!("{}:{} {}", m.path.display(), m.line, m.text)).collect()
        };
        let listed = Arc::new(crate::project::walk(&folder.root));
        let first = search(&cache, &listed);
        assert_eq!(first, ["src/file_03.rs:2 let needle = 3;", "src/file_07.rs:2 let needle = 7;"]);
        // What .gitignore leaves out is neither searched nor kept.
        assert_eq!(cache.held().files, listed.len());
        assert_eq!(search(&cache, &listed), first);

        // Changed at another length, changed at the same length, removed,
        // and added.
        folder.write("src/file_01.rs", "fn f1() {}\nlet needle = 1;\n");
        folder.write("src/file_03.rs", "fn f3() {}\nlet eldeen = 3;\n");
        std::fs::remove_file(folder.path("src/file_07.rs")).unwrap();
        folder.write("src/file_12.rs", "let needle = 12;\n");
        // Searched with the list from before the changes, as happens until
        // the folder is listed again.
        assert_eq!(search(&cache, &listed), ["src/file_01.rs:2 let needle = 1;"]);
        let listed = Arc::new(crate::project::walk(&folder.root));
        let second = search(&cache, &listed);
        assert_eq!(second, ["src/file_01.rs:2 let needle = 1;", "src/file_12.rs:1 let needle = 12;"]);
        // The same as a search that keeps nothing from before.
        assert_eq!(search(&TextCache::new(0, std::time::Duration::ZERO), &listed), second);
        // The removed file is let go of.
        assert_eq!(cache.held().files, listed.len());
    }

    #[test]
    fn a_match_deep_in_a_long_line_is_shown_with_what_is_around_it() {
        let text = format!("{}needle{}", "x".repeat(1000), "y".repeat(1000));
        let ranges = find_all(&text, "needle", 9);
        let (line, column, shown, range) = line_matches(&text, &ranges).remove(0);
        assert_eq!((line, column), (1, 1001));
        assert!(shown.len() <= MAX_SHOWN_LINE);
        assert_eq!(&shown[range], "needle");
    }
}
