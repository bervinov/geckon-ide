//! Proof, as near as a test can come to it, that what is kept of the open
//! folder never gives a wrong answer. A writer changes a folder of a few
//! hundred files at random, in every way a program can, while searches
//! run through caches of every kind, watched and not. Whenever the writer
//! rests, every answer is held to one found with nothing kept, over the
//! folder listed afresh. The same is done for the list of files the
//! watcher keeps.
//!
//! What the writer does is decided by a seed alone, and a failure prints
//! the seed and what was done. The timing is the machine's, so a race may
//! need a few runs of the same seed to show again.
//!
//! A short run is part of `cargo test`. A long one is run by hand:
//! `GECKON_STRESS_SECONDS=600 GECKON_STRESS_SEED=7 cargo test --release
//! --offline -- --ignored for_minutes --nocapture`.

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use super::forget_kept_text;
use crate::project::testing::{Random, TempProject};
use crate::project::walk;
use crate::search::cache::SETTLE;
use crate::search::{FileMatches, Matcher, TextCache, search_files_in};
use crate::watcher::{Batch, Now, Watcher};

/// Words the files are written with: some the queries look for, in more
/// than one case and alphabet, and some they do not.
const WORDS: &[&str] = &[
    "alpha", "beta", "needle", "noodle", "Needle", "NEEDLE", "straße", "STRASSE", "ärger", "Ärger", "fn", "main()", "let", "x", "=", "1;", "τέλος", "{", "}",
];

/// What is searched for at every quiet moment, and whether as a pattern.
const QUERIES: &[(&str, bool)] = &[
    ("needle", false),
    ("Needle", false),
    ("noodle", false),
    ("straße", false),
    ("ärger", false),
    ("τέλος", false),
    ("fn main", false),
    ("x = 1", false),
    (r"ne+dle\b", true),
    (r"^\s*let", true),
];

/// Lines a rules file is made of, a few at a time. None of them hides the
/// sentinel's folder.
const RULES: &[&str] = &["build/", "*.log", "!keep.log", "d1/", "d2/e1/", "*.tmp", "e3/", "*.md", "/d3", "x*", "n1*/"];

/// Where the writer marks the end of what it did, so that the watcher's
/// news of it is known to have come.
const SENTINEL: &str = ".sentinel";

/// More matches than any search here finds: answers are compared whole.
const NO_LIMIT: usize = 1_000_000;

/// Room enough for every file of the folder many times over. A cache that
/// is not watched keeps what it read of files since renamed or removed
/// until it is full, so a long run fills it whatever its size.
const ROOMY: usize = 32 * 1024 * 1024;

/// How many of the watcher's batches are kept for the story of a failure.
const BATCHES_KEPT: usize = 2000;

/// How long the seconds-long run in `cargo test` lasts.
const SHORT_RUN: Duration = Duration::from_secs(3);

/// The folder the writer changes, and what it did there.
struct Writer {
    root: PathBuf,
    random: Random,
    /// What was done, each with the round it was done in.
    done: Vec<(usize, String)>,
    round: usize,
    /// The number in the next new name, so that names are not reused by
    /// chance.
    named: usize,
}

impl Writer {
    fn new(root: &Path, seed: u64) -> Self {
        Self { root: root.to_path_buf(), random: Random::new(seed), done: Vec::new(), round: 0, named: 0 }
    }

    /// Lays out the folder: nested folders of files of every kind, a
    /// folder git ignores from the start, rules in two places and a git
    /// repository whose own exclusions are changed too.
    fn lay_out(&mut self) {
        let mut files = vec![
            (".gitignore".to_string(), "build/\n*.log\n!keep.log\n".to_string()),
            ("d0/.gitignore".to_string(), "*.md\n".to_string()),
            ("keep.log".to_string(), self.text()),
        ];
        for top in 0..5 {
            for inner in 0..4 {
                for file in 0..12 {
                    let name = match file % 6 {
                        0..=2 => format!("d{top}/e{inner}/f{file}.rs"),
                        3 => format!("d{top}/e{inner}/n{file}.md"),
                        4 => format!("d{top}/e{inner}/x{file}.log"),
                        _ => format!("d{top}/e{inner}/t{file}.txt"),
                    };
                    files.push((name, self.text()));
                }
            }
        }
        for file in 0..20 {
            files.push((format!("top{file}.rs"), self.text()));
        }
        for file in 0..30 {
            files.push((format!("build/out{file}.rs"), self.text()));
        }
        for (path, text) in files {
            let path = self.root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let git = |args: &[&str]| {
            let done = std::process::Command::new("git").arg("-C").arg(&self.root).args(args).output().unwrap();
            assert!(done.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&done.stderr));
        };
        git(&["init", "-q", "-b", "trunk"]);
        fs::create_dir_all(self.root.join(".git/info")).unwrap();
        fs::write(self.root.join(".git/info/exclude"), "").unwrap();
        fs::create_dir_all(self.root.join(SENTINEL)).unwrap();
    }

    fn name(&mut self) -> usize {
        self.named += 1;
        self.named
    }

    fn note(&mut self, what: String) {
        self.done.push((self.round, what));
    }

    /// A few lines of the words, sometimes with blank lines and indents.
    fn text(&mut self) -> String {
        let mut text = String::new();
        for _ in 0..self.random.below(30) {
            if self.random.one_in(4) {
                text.push_str("    ");
            }
            for word in 0..1 + self.random.below(8) {
                if word > 0 {
                    text.push(' ');
                }
                text.push_str(self.random.pick(WORDS).unwrap());
            }
            text.push('\n');
        }
        text
    }

    /// What a new file holds: usually text, now and then something no
    /// search reads (too large, binary, not UTF-8).
    fn contents(&mut self) -> (Vec<u8>, &'static str) {
        match self.random.below(200) {
            0 => {
                let mut large = b"needle ".repeat((2 * 1024 * 1024) / 7 + 2);
                large.truncate(2 * 1024 * 1024 + self.random.below(3));
                (large, "too large")
            }
            1 => {
                let mut binary = self.text().into_bytes();
                binary.insert(binary.len() / 2, 0);
                (binary, "binary")
            }
            2 => {
                let mut bad = self.text().into_bytes();
                bad.push(0xff);
                (bad, "not UTF-8")
            }
            _ => (self.text().into_bytes(), "text"),
        }
    }

    /// The files and folders there are now, relative to the root, without
    /// following links; git's folder and the sentinel's are left out.
    fn scan(&self) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let (mut files, mut folders) = (Vec::new(), Vec::new());
        let mut pending = vec![PathBuf::new()];
        while let Some(folder) = pending.pop() {
            let Ok(entries) = fs::read_dir(self.root.join(&folder)) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = folder.join(entry.file_name());
                if path == Path::new(".git") || path == Path::new(SENTINEL) {
                    continue;
                }
                match entry.file_type() {
                    Ok(kind) if kind.is_dir() => {
                        folders.push(path.clone());
                        pending.push(path);
                    }
                    Ok(kind) if kind.is_file() => files.push(path),
                    _ => {}
                }
            }
        }
        files.sort();
        folders.sort();
        (files, folders)
    }

    /// A file that is not a rules file, if there is one.
    fn some_file(&mut self) -> Option<PathBuf> {
        let (files, _) = self.scan();
        let files: Vec<PathBuf> = files.into_iter().filter(|file| !is_rules(file)).collect();
        self.random.pick(&files).cloned()
    }

    /// A folder, or the root (as an empty path).
    fn some_folder(&mut self) -> PathBuf {
        let (_, mut folders) = self.scan();
        folders.push(PathBuf::new());
        self.random.pick(&folders).cloned().unwrap()
    }

    fn new_file_name(&mut self) -> String {
        let number = self.name();
        let kind = *self.random.pick(&["rs", "rs", "rs", "md", "log", "txt", "tmp"]).unwrap();
        format!("{}{number}.{kind}", self.random.pick(&["f", "n", "x", "t", "k"]).unwrap())
    }

    /// Does one thing to the folder, at random, and notes it.
    fn step(&mut self) {
        let root = self.root.clone();
        match self.random.below(100) {
            // Written with new text.
            0..=17 => {
                let Some(file) = self.some_file() else { return };
                let (bytes, kind) = self.contents();
                let done = fs::write(root.join(&file), &bytes);
                self.note(format!("write {} ({kind}, {} bytes): {done:?}", file.display(), bytes.len()));
            }
            // Written with other text of the same length.
            18..=29 => {
                let Some(file) = self.some_file() else { return };
                self.same_length(&file, false);
            }
            // The same, with the time of the change put back.
            30..=37 => {
                let Some(file) = self.some_file() else { return };
                self.same_length(&file, true);
            }
            // A new file.
            38..=47 => {
                let folder = self.some_folder();
                let file = folder.join(self.new_file_name());
                let (bytes, kind) = self.contents();
                let done = fs::write(root.join(&file), &bytes);
                self.note(format!("make {} ({kind}): {done:?}", file.display()));
            }
            // A new folder with files in it.
            48..=51 => {
                let folder = self.some_folder().join(format!("n{}", self.name()));
                let done = fs::create_dir_all(root.join(&folder));
                self.note(format!("make folder {}: {done:?}", folder.display()));
                for _ in 0..1 + self.random.below(4) {
                    let file = folder.join(self.new_file_name());
                    let text = self.text();
                    let done = fs::write(root.join(&file), text);
                    self.note(format!("make {}: {done:?}", file.display()));
                }
            }
            // A file removed.
            52..=58 => {
                let Some(file) = self.some_file() else { return };
                let done = fs::remove_file(root.join(&file));
                self.note(format!("remove {}: {done:?}", file.display()));
            }
            // A file renamed, sometimes over another one.
            59..=67 => {
                let Some(file) = self.some_file() else { return };
                let target = match self.random.below(4) {
                    0 => self.some_file().unwrap_or_else(|| file.clone()),
                    _ => self.some_folder().join(self.new_file_name()),
                };
                if target != file {
                    let done = fs::rename(root.join(&file), root.join(&target));
                    self.note(format!("rename {} to {}: {done:?}", file.display(), target.display()));
                }
            }
            // A whole folder renamed, or moved into another.
            68..=73 => {
                let folder = self.some_folder();
                let parent = self.some_folder();
                if folder.as_os_str().is_empty() || parent.starts_with(&folder) {
                    return;
                }
                let target = parent.join(format!("n{}", self.name()));
                let done = fs::rename(root.join(&folder), root.join(&target));
                self.note(format!("rename folder {} to {}: {done:?}", folder.display(), target.display()));
            }
            // A whole folder removed.
            74..=76 => {
                let folder = self.some_folder();
                if folder.as_os_str().is_empty() {
                    return;
                }
                let done = fs::remove_dir_all(root.join(&folder));
                self.note(format!("remove folder {}: {done:?}", folder.display()));
            }
            // What is ignored changes.
            77..=83 => self.change_rules(),
            // A file becomes a folder of the same name.
            84..=85 => {
                let Some(file) = self.some_file() else { return };
                let removed = fs::remove_file(root.join(&file));
                let made = fs::create_dir(root.join(&file));
                self.note(format!("replace {} by a folder: {removed:?} {made:?}", file.display()));
                for _ in 0..1 + self.random.below(3) {
                    let inside = file.join(self.new_file_name());
                    let text = self.text();
                    let done = fs::write(root.join(&inside), text);
                    self.note(format!("make {}: {done:?}", inside.display()));
                }
            }
            // A folder becomes a file of the same name.
            86..=87 => {
                let folder = self.some_folder();
                if folder.as_os_str().is_empty() {
                    return;
                }
                let removed = fs::remove_dir_all(root.join(&folder));
                let text = self.text();
                let made = fs::write(root.join(&folder), text);
                self.note(format!("replace folder {} by a file: {removed:?} {made:?}", folder.display()));
            }
            // Written to through its name in other capitals, which on most
            // Macs is the same file.
            88..=91 => {
                let Some(file) = self.some_file() else { return };
                let name = file.file_name().unwrap().to_string_lossy().to_uppercase();
                let other = file.with_file_name(name);
                let text = self.text();
                let done = fs::write(root.join(&other), text);
                self.note(format!("write {} as {}: {done:?}", file.display(), other.display()));
            }
            // Renamed to other capitals only.
            92..=93 => {
                let Some(file) = self.some_file() else { return };
                let name = file.file_name().unwrap().to_string_lossy().to_uppercase();
                let other = file.with_file_name(name);
                let done = fs::rename(root.join(&file), root.join(&other));
                self.note(format!("rename {} to {}: {done:?}", file.display(), other.display()));
            }
            // A second name for a file, which the list holds as a file of
            // its own; what is written through one name is in the other.
            94 => {
                let Some(file) = self.some_file() else { return };
                let other = self.some_folder().join(self.new_file_name());
                let done = fs::hard_link(root.join(&file), root.join(&other));
                self.note(format!("hard link {} to {}: {done:?}", other.display(), file.display()));
            }
            // A link, to a file or a folder, which the list leaves out.
            95..=96 => {
                let target = if self.random.one_in(2) { self.some_file() } else { Some(self.some_folder()) };
                let Some(target) = target else { return };
                let link = self.some_folder().join(format!("l{}.rs", self.name()));
                let done = std::os::unix::fs::symlink(root.join(&target), root.join(&link));
                self.note(format!("link {} to {}: {done:?}", link.display(), target.display()));
            }
            // Written to through a link.
            _ => {
                let (_, folders) = self.scan();
                let links: Vec<PathBuf> = folders
                    .iter()
                    .chain([PathBuf::new()].iter())
                    .flat_map(|folder| fs::read_dir(root.join(folder)).into_iter().flatten().flatten().map(move |entry| (folder.clone(), entry)))
                    .filter(|(_, entry)| entry.file_type().is_ok_and(|kind| kind.is_symlink()) && fs::metadata(entry.path()).is_ok_and(|found| found.is_file()))
                    .map(|(folder, entry)| folder.join(entry.file_name()))
                    .collect();
                let Some(link) = self.random.pick(&links).cloned() else { return };
                let text = self.text();
                let done = fs::write(root.join(&link), text);
                self.note(format!("write through link {}: {done:?}", link.display()));
            }
        }
    }

    /// Writes other text of the same length to `file`; with `back`, puts
    /// its modification time back to what it was.
    fn same_length(&mut self, file: &Path, back: bool) {
        let path = self.root.join(file);
        let Ok(mut bytes) = fs::read(&path) else { return };
        let Ok(modified) = fs::metadata(&path).and_then(|found| found.modified()) else { return };
        let swap = |bytes: &mut Vec<u8>, from: &[u8], to: &[u8]| match bytes.windows(from.len()).position(|window| window == from) {
            Some(at) => {
                bytes[at..at + from.len()].copy_from_slice(to);
                true
            }
            None => false,
        };
        if !swap(&mut bytes, b"needle", b"noodle") && !swap(&mut bytes, b"noodle", b"needle") {
            match bytes.iter().position(u8::is_ascii_lowercase) {
                Some(at) => bytes[at] = if bytes[at] == b'z' { b'a' } else { bytes[at] + 1 },
                None => return,
            }
        }
        let written = fs::OpenOptions::new().write(true).truncate(true).open(&path).and_then(|mut opened| {
            opened.write_all(&bytes)?;
            if back {
                opened.set_modified(modified)?;
            }
            Ok(())
        });
        let how = if back { ", modified time put back" } else { "" };
        self.note(format!("write {} (same length{how}): {written:?}", file.display()));
    }

    /// Rewrites a rules file with a few rules, or removes it.
    fn change_rules(&mut self) {
        let file = *self.random.pick(&[".gitignore", ".gitignore", "d0/.gitignore", ".git/info/exclude"]).unwrap();
        let path = self.root.join(file);
        if self.random.one_in(5) && file != ".git/info/exclude" {
            let done = fs::remove_file(&path);
            self.note(format!("remove rules {file}: {done:?}"));
            return;
        }
        let rules: Vec<&str> = RULES.iter().copied().filter(|_| self.random.one_in(4)).collect();
        let text = rules.join("\n") + "\n";
        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder).ok();
        }
        let done = fs::write(&path, &text);
        self.note(format!("rules {file} = {rules:?}: {done:?}"));
    }

    /// Marks the end of a round where the watcher will see it.
    fn mark(&self, round: usize) {
        let folder = self.root.join(SENTINEL);
        fs::create_dir_all(&folder).unwrap();
        if round > 0 {
            fs::remove_file(folder.join((round - 1).to_string())).ok();
        }
        fs::write(folder.join(round.to_string()), "sentinel\n").unwrap();
    }

    /// What was done that touched `path`, or a folder it is in, and all
    /// that was done in the last round: the story of a failure. All that
    /// was done goes to a file, named at the end.
    fn story(&self, path: &Path) -> String {
        let everything: Vec<String> = self.done.iter().map(|(round, what)| format!("round {round}: {what}")).collect();
        let file = std::env::temp_dir().join(format!("geckon-stress-{}-{}.txt", std::process::id(), self.round));
        fs::write(&file, everything.join("\n")).ok();
        let names: Vec<String> = path.ancestors().filter(|part| !part.as_os_str().is_empty()).map(|part| part.display().to_string()).collect();
        let lines: Vec<String> = self
            .done
            .iter()
            .filter(|(round, what)| *round + 1 >= self.round || names.iter().any(|name| what.contains(name.as_str())))
            .map(|(round, what)| format!("  round {round}: {what}"))
            .collect();
        format!("{}\nAll that was done: {}", lines.join("\n"), file.display())
    }
}

fn is_rules(path: &Path) -> bool {
    path.file_name().is_some_and(|name| name == ".gitignore" || name == ".ignore")
}

/// The number of the round a batch tells has been marked, if any.
fn marked_in(batch: &Batch) -> Option<u64> {
    batch
        .changes
        .iter()
        .filter(|change| change.now == Now::File && change.path.starts_with(SENTINEL))
        .filter_map(|change| change.path.file_name()?.to_str()?.parse().ok())
        .max()
}

/// The answers found with nothing kept, over the folder listed afresh.
struct Truth {
    files: Arc<Vec<PathBuf>>,
    texts: Vec<Option<String>>,
    found: Vec<FileMatches>,
    /// The same with few matches allowed, where a search stops early.
    found_few: Vec<FileMatches>,
}

fn matchers() -> Vec<Matcher> {
    QUERIES.iter().map(|(query, is_regex)| Matcher::new(query, *is_regex).unwrap()).collect()
}

/// Searches through `cache` as find in files does.
fn search(cache: &TextCache, root: &Path, files: &Arc<Vec<PathBuf>>, matcher: &Matcher, limit: usize) -> FileMatches {
    search_files_in(cache, root, files, &HashMap::new(), matcher, limit, &AtomicBool::new(false))
}

impl Truth {
    fn now(root: &Path, matchers: &[Matcher]) -> Self {
        let files = Arc::new(walk(root));
        // A cache that keeps nothing reads every file from disk each time.
        let nothing = || TextCache::new(0, Duration::ZERO);
        let texts = {
            let cache = nothing();
            let mut reader = cache.reader(root, &files);
            (0..files.len()).map(|at| reader.text(at).map(|text| text.to_string())).collect()
        };
        let found = matchers.iter().map(|matcher| search(&nothing(), root, &files, matcher, NO_LIMIT)).collect();
        let found_few = matchers.iter().map(|matcher| search(&nothing(), root, &files, matcher, 7)).collect();
        Self { files, texts, found, found_few }
    }

    /// Where `cache` answers otherwise: the file, and how.
    fn differs(&self, cache: &TextCache, root: &Path, matchers: &[Matcher]) -> Option<(PathBuf, String)> {
        let shown = |text: Option<&str>| text.map(|text| text.chars().take(80).collect::<String>());
        let mut reader = cache.reader(root, &self.files);
        for (at, truth) in self.texts.iter().enumerate() {
            let kept = reader.text(at);
            if kept.as_deref() != truth.as_deref() {
                return Some((self.files[at].clone(), format!("its text is {:?}, on disk {:?}", shown(kept.as_deref()), shown(truth.as_deref()))));
            }
        }
        drop(reader);
        // The same files in another order, which is not sorted: what is
        // kept is carried over to it, and must be the same.
        let reversed: Arc<Vec<PathBuf>> = Arc::new(self.files.iter().rev().cloned().collect());
        let mut reader = cache.reader(root, &reversed);
        for (at, truth) in self.texts.iter().rev().enumerate() {
            let kept = reader.text(at);
            if kept.as_deref() != truth.as_deref() {
                return Some((reversed[at].clone(), format!("listed out of order, its text is {:?}, on disk {:?}", shown(kept.as_deref()), shown(truth.as_deref()))));
            }
        }
        drop(reader);
        for (index, matcher) in matchers.iter().enumerate() {
            for (limit, truth) in [(NO_LIMIT, &self.found[index]), (7, &self.found_few[index])] {
                let found = search(cache, root, &self.files, matcher, limit);
                if found != *truth {
                    let wrong = found.matches.iter().find(|found| !truth.matches.contains(found)).or_else(|| truth.matches.iter().find(|truth| !found.matches.contains(truth)));
                    let path = wrong.map(|wrong| wrong.path.clone()).unwrap_or_default();
                    return Some((path, format!("searching for {:?} (at most {limit}) found {:?}, on disk {:?}", QUERIES[index].0, found.matches.len(), truth.matches.len())));
                }
            }
        }
        None
    }
}

/// One of the caches under test.
struct Kind {
    name: &'static str,
    cache: Arc<TextCache>,
    watched: bool,
}

fn kinds() -> Vec<Kind> {
    let kind = |name, cap, settle, watched| Kind { name, cache: Arc::new(TextCache::new(cap, settle)), watched };
    vec![
        kind("watched", ROOMY, Duration::ZERO, true),
        kind("watched, settling", ROOMY, SETTLE, true),
        kind("watched, small", 16 * 1024, Duration::ZERO, true),
        kind("stamped", ROOMY, Duration::ZERO, false),
        kind("stamped, settling", ROOMY, SETTLE, false),
        kind("stamped, small", 16 * 1024, Duration::ZERO, false),
    ]
}

/// What the watcher's thread shares with the test: the last round it has
/// been told was marked, and whether it can still be trusted with the
/// caches, which it says it cannot when it no longer hears of everything.
struct Told {
    marked: AtomicU64,
    trusted: Mutex<bool>,
    /// Every batch told, for the story of a failure.
    batches: Mutex<Vec<String>>,
}

/// Starts a watcher that tells the watched caches what changed, as the
/// window's does with the shared one.
fn watch(root: &Path, kinds: &[Kind], told: &Arc<Told>, since: u64) -> Watcher {
    let caches: Vec<Arc<TextCache>> = kinds.iter().filter(|kind| kind.watched).map(|kind| kind.cache.clone()).collect();
    let (root_for_handler, told_for_handler) = (root.to_path_buf(), told.clone());
    let watcher = Watcher::start_since(root, Some(since), move |batch: Batch| {
        // Under the lock, so that the test does not trust the caches again
        // in the middle of this.
        let mut trusted = told_for_handler.trusted.lock().unwrap();
        for cache in &caches {
            forget_kept_text(cache, &root_for_handler, &batch);
        }
        if caches.iter().any(|cache| !cache.is_watched(&root_for_handler)) {
            *trusted = false;
        }
        drop(trusted);
        let mut batches = told_for_handler.batches.lock().unwrap();
        if batches.len() == BATCHES_KEPT {
            batches.drain(..BATCHES_KEPT / 2);
        }
        batches.push(format!("{batch:?}"));
        drop(batches);
        if let Some(round) = marked_in(&batch) {
            told_for_handler.marked.fetch_max(round, Ordering::SeqCst);
        }
    })
    .unwrap();
    let mut trusted = told.trusted.lock().unwrap();
    for kind in kinds.iter().filter(|kind| kind.watched) {
        kind.cache.set_watched(root, true);
    }
    *trusted = true;
    watcher
}

/// Writes and searches at random for `length`, holding every answer to
/// the truth whenever the writer rests. Says how many rounds it ran.
fn run(seed: u64, length: Duration) -> usize {
    let folder = TempProject::new(&[]);
    let root = folder.root.clone();
    let mut writer = Writer::new(&root, seed);
    writer.lay_out();
    let kinds = kinds();
    let told = Arc::new(Told { marked: AtomicU64::new(0), trusted: Mutex::new(false), batches: Mutex::default() });
    let mut watcher = watch(&root, &kinds, &told, crate::watcher::current_event());
    let matchers = matchers();
    let start = Instant::now();
    let mut chooser = Random::new(seed.wrapping_add(1));
    while start.elapsed() < length {
        writer.round += 1;
        let round = writer.round;

        // The writer at work, the searches and the background filling
        // going on at the same time.
        let listed = Mutex::new(Arc::new(walk(&root)));
        let resting = AtomicBool::new(false);
        let steps = 1 + chooser.below(40);
        let searcher_seed = chooser.next();
        std::thread::scope(|scope| {
            let searching = scope.spawn(|| {
                let mut random = Random::new(searcher_seed);
                while !resting.load(Ordering::SeqCst) {
                    let kind = random.pick(&kinds).unwrap();
                    let files = listed.lock().unwrap().clone();
                    let matcher = random.pick(&matchers).unwrap();
                    search(&kind.cache, &root, &files, matcher, if random.one_in(3) { 7 } else { NO_LIMIT });
                    if random.one_in(20) {
                        *listed.lock().unwrap() = Arc::new(walk(&root));
                    }
                    // Trust taken away and given back while searches run,
                    // as when a window closes and another opens the folder.
                    if kind.watched && random.one_in(30) {
                        let trusted = told.trusted.lock().unwrap();
                        kind.cache.set_watched(&root, false);
                        if *trusted {
                            kind.cache.set_watched(&root, true);
                        }
                    }
                }
            });
            let filling = scope.spawn(|| {
                let mut random = Random::new(searcher_seed ^ 1);
                while !resting.load(Ordering::SeqCst) {
                    let kind = random.pick(&kinds).unwrap();
                    let files = listed.lock().unwrap().clone();
                    kind.cache.fill(&root, &files, || resting.load(Ordering::SeqCst));
                    std::thread::sleep(Duration::from_millis(1));
                }
            });
            for _ in 0..steps {
                writer.step();
                if writer.random.one_in(4) {
                    std::thread::sleep(Duration::from_micros(writer.random.below(3000) as u64));
                }
            }
            resting.store(true, Ordering::SeqCst);
            searching.join().unwrap();
            filling.join().unwrap();
        });

        // A quiet moment: once the watcher has told of all of it, every
        // cache must answer as the disk does.
        writer.mark(round);
        let waiting = Instant::now();
        while told.marked.load(Ordering::SeqCst) < round as u64 {
            watcher.flush();
            assert!(waiting.elapsed() < Duration::from_secs(10), "seed {seed}: the watcher never told of round {round}");
            std::thread::sleep(Duration::from_millis(1));
        }
        // The system may tell of the mark being written before it tells
        // of what was done earlier, even of the mark being made: what it
        // still holds is asked for once more.
        watcher.flush();
        if !*told.trusted.lock().unwrap() {
            // It said it no longer hears of everything: a new one is
            // started, as the window does.
            let since = crate::watcher::current_event();
            drop(watcher);
            watcher = watch(&root, &kinds, &told, since);
            writer.note("the watcher started again".into());
        }
        let truth = Truth::now(&root, &matchers);
        for kind in &kinds {
            if let Some((path, how)) = truth.differs(&kind.cache, &root, &matchers) {
                let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                for batch in told.batches.lock().unwrap().iter().filter(|batch| batch.contains(&name) || batch.contains("rules: true")) {
                    println!("told: {batch}");
                }
                panic!(
                    "seed {seed}, round {round}: the {} cache is wrong about {}: {how}\nWhat was done to it, and in the last round:\n{}",
                    kind.name,
                    path.display(),
                    writer.story(&path)
                );
            }
        }
    }
    drop(watcher);
    writer.round
}

/// The seed of a run, from `GECKON_STRESS_SEED` or else the clock.
fn seed() -> u64 {
    std::env::var("GECKON_STRESS_SEED").ok().and_then(|seed| seed.parse().ok()).unwrap_or_else(|| {
        SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(1, |since| since.as_nanos() as u64)
    })
}

#[test]
fn kept_text_answers_as_the_disk_does_while_files_change() {
    for seed in [1, 2] {
        run(seed, SHORT_RUN / 2);
    }
}

/// The long run, by hand; see the top of the file.
#[test]
#[ignore]
fn kept_text_answers_as_the_disk_does_for_minutes() {
    let seconds: u64 = std::env::var("GECKON_STRESS_SECONDS").ok().and_then(|seconds| seconds.parse().ok()).unwrap_or(60);
    let seed = seed();
    println!("seed {seed}, {seconds} s");
    let rounds = run(seed, Duration::from_secs(seconds));
    println!("seed {seed}: {rounds} rounds in {seconds} s, every answer right");
}

/// Writes at random for `length` while a window's folder is watched,
/// holding the list of files it keeps, and what find in files finds
/// through the cache every window shares, to the folder listed afresh
/// whenever the writer rests. Says how many rounds it ran.
fn run_in_a_window(seed: u64, length: Duration, cx: &mut gpui::TestAppContext) -> usize {
    use crate::project::{Project, WatchInTests};
    use gpui::AppContext as _;

    cx.update(|cx| cx.set_global(WatchInTests));
    let folder = TempProject::new(&[]);
    let root = folder.root.clone();
    let mut writer = Writer::new(&root, seed);
    writer.lay_out();
    let project = cx.new(|_| Project::new());
    project.update(cx, |project, cx| project.set_root(&root, cx).unwrap());
    let until = |what: &str, cx: &mut gpui::TestAppContext, done: &dyn Fn(&mut gpui::TestAppContext) -> bool| {
        let start = Instant::now();
        loop {
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            project.read_with(cx, |project, _| project.flush_watcher());
            assert!(start.elapsed() < Duration::from_secs(20), "seed {seed}: waited in vain for {what}");
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    until("the watcher to start", cx, &|cx| project.read_with(cx, |project, _| project.is_watched()));
    let matchers = matchers();
    let start = Instant::now();
    let mut chooser = Random::new(seed.wrapping_add(1));
    while start.elapsed() < length {
        writer.round += 1;
        let round = writer.round;
        // The writer on a thread of its own, while the window takes in
        // what the watcher tells as it comes.
        let steps = 1 + chooser.below(40);
        let working = std::thread::spawn(move || {
            for _ in 0..steps {
                writer.step();
                if writer.random.one_in(4) {
                    std::thread::sleep(Duration::from_micros(writer.random.below(3000) as u64));
                }
            }
            writer
        });
        while !working.is_finished() {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_micros(200));
        }
        writer = working.join().unwrap();

        writer.mark(round);
        let marked = PathBuf::from(SENTINEL).join(round.to_string());
        let marked_before = PathBuf::from(SENTINEL).join((round - 1).to_string());
        until("the mark to be listed", cx, &|cx| {
            project.read_with(cx, |project, _| project.files().binary_search(&marked).is_ok() && project.files().binary_search(&marked_before).is_err())
        });
        // The system may tell of the mark being written before it tells
        // of what was done earlier, even of the mark being made: what it
        // still holds is asked for once more.
        project.read_with(cx, |project, _| project.flush_watcher());
        cx.run_until_parked();
        let listed = project.read_with(cx, |project, _| project.files());
        let truth = Truth::now(&root, &matchers);
        if *listed != *truth.files {
            let extra: Vec<&PathBuf> = listed.iter().filter(|file| !truth.files.contains(file)).collect();
            let missing: Vec<&PathBuf> = truth.files.iter().filter(|file| !listed.contains(file)).collect();
            let path = extra.first().or(missing.first()).map(|path| path.to_path_buf()).unwrap_or_default();
            panic!(
                "seed {seed}, round {round}: the list of files is wrong: listed but not there {extra:?}, there but not listed {missing:?}\nWhat was done to {}, and in the last round:\n{}",
                path.display(),
                writer.story(&path)
            );
        }
        if let Some((path, how)) = truth.differs(crate::search::text_cache(), &root, &matchers) {
            panic!("seed {seed}, round {round}: the shared cache is wrong about {}: {how}\nWhat was done to it, and in the last round:\n{}", path.display(), writer.story(&path));
        }
    }
    writer.round
}

#[gpui::test]
fn the_list_of_files_is_the_folder_as_it_is_while_files_change(cx: &mut gpui::TestAppContext) {
    run_in_a_window(3, SHORT_RUN, cx);
}

/// The long run, by hand, as for the kept text.
#[gpui::test]
#[ignore]
fn the_list_of_files_is_the_folder_as_it_is_for_minutes(cx: &mut gpui::TestAppContext) {
    let seconds: u64 = std::env::var("GECKON_STRESS_SECONDS").ok().and_then(|seconds| seconds.parse().ok()).unwrap_or(60);
    let seed = seed();
    println!("seed {seed}, {seconds} s");
    let rounds = run_in_a_window(seed, Duration::from_secs(seconds), cx);
    println!("seed {seed}: {rounds} rounds in {seconds} s, every list right");
}
