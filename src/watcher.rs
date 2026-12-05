//! The system telling us what changed in the open folder, instead of the
//! window looking every little while.
//!
//! A `Watcher` asks macOS's FSEvents for every file made, written, removed
//! or renamed under the folder, and under the git folder that belongs to it
//! if that lies elsewhere. The events arrive on a queue of their own, off the
//! main thread, a few tens of milliseconds after the change. There they are
//! sorted: what `.gitignore` excludes is dropped, so a build writing
//! thousands of files into `target/` costs this queue a few microseconds a
//! file and the window nothing; what is left is handed over in a `Batch`.
//! While nothing changes nothing runs: there is no timer.
//!
//! Elsewhere than on macOS there is no watcher, and the window keeps looking
//! as it did before.

use std::collections::HashMap;
use std::io;
use std::path::{Component, Path, PathBuf};

use ignore::Match;
use ignore::gitignore::{Gitignore, GitignoreBuilder};

/// How long FSEvents gathers events before handing them over. The first
/// change after a quiet spell is handed over at once (`NoDefer`); this is
/// how long the ones that follow it are held, so that a burst arrives as
/// a few batches and not as thousands.
const LATENCY_SECONDS: f64 = 0.03;

/// What changed in a moment, sorted and stripped of what is ignored.
#[derive(Debug, Default, PartialEq)]
pub struct Batch {
    /// Anything may have changed: the system lost events, or the folder
    /// itself was moved or removed. Only reading everything again is right.
    pub rescan: bool,
    /// A `.gitignore` or `.ignore` file changed, so what is listed may be
    /// other than before: the folder is to be listed again.
    pub rules: bool,
    /// Something git keeps changed: the branch, the index, a ref.
    pub git: bool,
    /// The watcher no longer hears of everything that is listed: a folder
    /// the system was asked to leave out, as ignored, is not ignored any
    /// more. It is to be started again; until then, what it tells is not
    /// all there is.
    pub restart: bool,
    /// A file with more than one name changed. The system tells of it by
    /// any one of its names, not always the one it was changed through,
    /// so the folder is to be listed again and whatever is kept of its
    /// files checked once more.
    pub linked: bool,
    /// Something ignored was made or removed right in a folder that is not
    /// ignored, `target/` in the open folder for one: the list of files
    /// does not change, but the tree shows it.
    pub tree: bool,
    /// The files and folders, not ignored, that were made, written, removed
    /// or renamed, relative to the open folder, each once.
    pub changes: Vec<Change>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub path: PathBuf,
    /// What is at the path now.
    pub now: Now,
    /// The path was made, removed or renamed, not only written to.
    pub moved: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Now {
    File,
    Folder,
    /// Nothing, or something the list of files does not hold, such as a
    /// symbolic link.
    Gone,
}

impl Batch {
    pub fn is_empty(&self) -> bool {
        !self.rescan && !self.rules && !self.git && !self.restart && !self.linked && !self.tree && self.changes.is_empty()
    }

    /// Takes in a batch that came after this one. A path is kept once,
    /// as it was seen last.
    pub fn merge(&mut self, later: Batch) {
        self.rescan |= later.rescan;
        self.rules |= later.rules;
        self.git |= later.git;
        self.restart |= later.restart;
        self.linked |= later.linked;
        self.tree |= later.tree;
        for change in later.changes {
            match self.changes.iter_mut().find(|known| known.path == change.path) {
                Some(known) => {
                    known.moved |= change.moved;
                    known.now = change.now;
                }
                None => self.changes.push(change),
            }
        }
    }
}

/// Whether paths under the open folder are excluded by its `.gitignore`
/// files, its `.ignore` files, `.git/info/exclude` and the user's global
/// excludes: the rules the list of files is made with. The rules of a
/// folder are read the first time a path in it is asked about.
pub struct Ignores {
    root: PathBuf,
    /// The rules found above the open folder, up to the top of its
    /// repository, and git's own: they hold everywhere under it.
    outer: Vec<Gitignore>,
    /// The rules of each folder that has been asked about, if it has any.
    folders: HashMap<PathBuf, Option<Gitignore>>,
}

impl Ignores {
    pub fn new(root: &Path) -> Self {
        let mut outer = Vec::new();
        // The innermost first, as the rules of a folder outweigh those of
        // the folders it is in.
        for above in root.ancestors().skip(1) {
            if let Some(rules) = rules_in(above) {
                outer.push(rules);
            }
            if above.join(".git").exists() {
                break;
            }
        }
        let mut exclude = GitignoreBuilder::new(root);
        exclude.add(root.join(".git/info/exclude"));
        outer.extend(exclude.build().ok().filter(|rules| !rules.is_empty()));
        let (global, _) = GitignoreBuilder::new(root).build_global();
        if !global.is_empty() {
            outer.push(global);
        }
        Self { root: root.to_path_buf(), outer, folders: HashMap::new() }
    }

    /// Forgets the rules read so far, after one of their files changed.
    pub fn forget(&mut self) {
        *self = Self::new(&self.root.clone());
    }

    /// How `relative`, a path under the open folder, stands: `None` if it is
    /// not ignored, else whether the folder it is in is ignored too.
    pub fn ignored(&mut self, relative: &Path, is_dir: bool) -> Option<bool> {
        let names: Vec<&std::ffi::OsStr> = relative
            .components()
            .filter_map(|part| match part {
                Component::Normal(name) => Some(name),
                _ => None,
            })
            .collect();
        // From the top down: a folder that is ignored hides everything in
        // it, whatever the rules further down say.
        let mut path = self.root.clone();
        for (at, name) in names.iter().enumerate() {
            let folder = path.clone();
            path.push(name);
            let last = at + 1 == names.len();
            if self.excludes(&folder, &path, is_dir || !last) {
                return Some(!last);
            }
        }
        None
    }

    /// Whether the rules that hold in `folder` exclude `path`, which is in it.
    fn excludes(&mut self, folder: &Path, path: &Path, is_dir: bool) -> bool {
        // The folder's own rules first, then those of each folder it is in.
        for holder in folder.ancestors() {
            if !holder.starts_with(&self.root) {
                break;
            }
            let rules = self.folders.entry(holder.to_path_buf()).or_insert_with(|| rules_in(holder));
            match rules.as_ref().map(|rules| rules.matched(path, is_dir)) {
                Some(Match::Ignore(_)) => return true,
                Some(Match::Whitelist(_)) => return false,
                _ => {}
            }
        }
        for rules in &self.outer {
            let relative = path.strip_prefix(&self.root).unwrap_or(path);
            match rules.matched(relative, is_dir) {
                Match::Ignore(_) => return true,
                Match::Whitelist(_) => return false,
                Match::None => {}
            }
        }
        false
    }
}

/// The files outside the open folder whose rules say what is listed in it,
/// whether they are there or not, since one made counts as much as one
/// changed: the `.gitignore` and `.ignore` files of the folders above it, as
/// far up as `Ignores` reads them, and the user's global excludes; and the
/// git settings that say which file those are, a change to which may name
/// another file to watch.
#[derive(Debug, Default)]
pub struct OuterRules {
    pub files: Vec<PathBuf>,
    pub settings: Vec<PathBuf>,
}

impl OuterRules {
    pub fn of(root: &Path) -> Self {
        let mut rules = Self::default();
        for above in root.ancestors().skip(1) {
            for name in [".gitignore", ".ignore"] {
                add_by_every_name(&mut rules.files, above.join(name));
            }
            if above.join(".git").exists() {
                break;
            }
        }
        if let Some(global) = ignore::gitignore::gitconfig_excludes_path() {
            add_by_every_name(&mut rules.files, global);
        }
        // Where `ignore` looks for the setting, as git does.
        let config = |name: &str| std::env::var_os(name).map(PathBuf::from).filter(|path| !path.as_os_str().is_empty());
        let home = std::env::home_dir();
        match config("GIT_CONFIG_GLOBAL") {
            Some(global) => add_by_every_name(&mut rules.settings, global),
            None => {
                if let Some(home) = &home {
                    add_by_every_name(&mut rules.settings, home.join(".gitconfig"));
                }
                if let Some(xdg) = config("XDG_CONFIG_HOME").or_else(|| Some(home.as_ref()?.join(".config"))) {
                    add_by_every_name(&mut rules.settings, xdg.join("git/config"));
                }
            }
        }
        add_by_every_name(&mut rules.settings, config("GIT_CONFIG_SYSTEM").unwrap_or_else(|| PathBuf::from("/etc/gitconfig")));
        rules
    }

    /// Every path watched.
    pub fn all(&self) -> impl Iterator<Item = &PathBuf> {
        self.files.iter().chain(&self.settings)
    }
}

/// Adds `path`, and the path it leads to through symbolic links if that is
/// another: the system tells of a change by the path that was written, and
/// settings kept elsewhere and linked to, as dotfiles often are, are written
/// through either. For a file not there, its folder's links are followed.
fn add_by_every_name(paths: &mut Vec<PathBuf>, path: PathBuf) {
    let real = std::fs::canonicalize(&path)
        .ok()
        .or_else(|| Some(std::fs::canonicalize(path.parent()?).ok()?.join(path.file_name()?)));
    for path in [Some(path), real].into_iter().flatten() {
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
}

/// The rules of `.gitignore` and `.ignore` in `folder`, if it has any.
fn rules_in(folder: &Path) -> Option<Gitignore> {
    let mut rules = GitignoreBuilder::new(folder);
    let mut found = false;
    for name in [".gitignore", ".ignore"] {
        let file = folder.join(name);
        if file.is_file() {
            rules.add(file);
            found = true;
        }
    }
    found.then(|| rules.build().ok()).flatten().filter(|rules| !rules.is_empty())
}

/// Whether a change to `path`, relative to a git folder, is one to what git
/// says of the files: the branch, the index, refs, a merge. Objects, logs
/// and lock files change along with these, or say nothing new.
fn is_git_state(path: &Path) -> bool {
    let mut parts = path.components().filter_map(|part| match part {
        Component::Normal(name) => name.to_str(),
        _ => None,
    });
    let first = parts.next().unwrap_or("");
    if path.extension().is_some_and(|kind| kind == "lock") {
        return false;
    }
    matches!(first, "HEAD" | "index" | "packed-refs" | "MERGE_HEAD" | "refs")
        // A worktree keeps its own HEAD and index in a folder of the
        // repository's.
        || (first == "worktrees" && matches!(parts.nth(1), Some("HEAD" | "index")))
}

/// The folders git keeps the open folder's state in, when they are not
/// inside it: a worktree's, and the repository's own that it shares.
pub fn git_folders(root: &Path) -> Vec<PathBuf> {
    let asked = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "--absolute-git-dir", "--git-common-dir"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output();
    let Some(said) = asked.ok().filter(|said| said.status.success()) else {
        return Vec::new();
    };
    let mut folders: Vec<PathBuf> = Vec::new();
    for line in String::from_utf8_lossy(&said.stdout).lines() {
        let folder = root.join(line.trim());
        let Ok(folder) = folder.canonicalize() else {
            continue;
        };
        if !folder.starts_with(root) && !folders.contains(&folder) {
            folders.push(folder);
        }
    }
    folders
}

/// Bits of `FSEventStreamEventFlags`.
mod flag {
    pub const MUST_SCAN_SUB_DIRS: u32 = 0x1;
    pub const USER_DROPPED: u32 = 0x2;
    pub const KERNEL_DROPPED: u32 = 0x4;
    pub const ROOT_CHANGED: u32 = 0x20;
    pub const MOUNT: u32 = 0x40;
    pub const UNMOUNT: u32 = 0x80;
    pub const ITEM_CREATED: u32 = 0x100;
    pub const ITEM_REMOVED: u32 = 0x200;
    pub const ITEM_INODE_META_MOD: u32 = 0x400;
    pub const ITEM_RENAMED: u32 = 0x800;
    pub const ITEM_MODIFIED: u32 = 0x1000;
    pub const ITEM_IS_FILE: u32 = 0x10000;
    pub const ITEM_IS_DIR: u32 = 0x20000;
    pub const ITEM_IS_HARDLINK: u32 = 0x10_0000;
    pub const ITEM_IS_LAST_HARDLINK: u32 = 0x20_0000;
}

/// Sorts the events of one hand-over into a batch. Runs on the watcher's
/// queue, so what it costs per event is what a burst costs.
pub struct Sorter {
    root: PathBuf,
    git_folders: Vec<PathBuf>,
    /// The files outside the folder whose rules hold in it, which are
    /// watched with it.
    outer: OuterRules,
    ignores: Ignores,
    /// The folders the system was asked to leave out. It tells of
    /// everything that is listed only while they stay ignored.
    left_out: Vec<PathBuf>,
    /// Files the system told of as having more than one name, each with
    /// its inode. Once a file has had another name, and lost it, the
    /// system tells nothing of the removal of its last one; so each is
    /// looked for whenever anything else is told, and followed into the
    /// folders moved meanwhile, of whose files nothing is told either.
    /// A name made elsewhere is told of only as a change to the folder of
    /// the file, whose files changed lately are then followed too (see
    /// `find_linked_in`).
    linked: HashMap<PathBuf, u64>,
}

/// How many files of more than one name are looked for at most: the
/// looking costs a few microseconds for each, every time.
const LINKED_LOOKED_FOR: usize = 1000;

/// How many entries of a moved folder are looked through at most for the
/// files of more than one name that left their place, and of a folder told
/// of for files that may have been given another name.
const MOVED_LOOKED_THROUGH: usize = 10_000;

/// A file changed this long ago or less, in a folder told of as changed,
/// may have had another name made and removed meanwhile.
const LINKED_RECENT_SECONDS: i64 = 10;

impl Sorter {
    pub fn new(root: &Path, git_folders: Vec<PathBuf>) -> Self {
        Self {
            root: root.to_path_buf(),
            git_folders,
            outer: OuterRules::of(root),
            ignores: Ignores::new(root),
            left_out: Vec::new(),
            linked: HashMap::new(),
        }
    }

    /// The folders right in the open folder that are ignored, `target/`
    /// for one, which the system can leave out of what it tells: what a
    /// build writes there then costs nothing here. It takes 8 at most.
    pub fn left_out(&mut self) -> Vec<PathBuf> {
        let Ok(entries) = std::fs::read_dir(&self.root) else {
            return Vec::new();
        };
        let mut folders: Vec<PathBuf> = entries
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()) && entry.file_name() != ".git")
            .map(|entry| PathBuf::from(entry.file_name()))
            .filter(|name| self.ignores.ignored(name, true).is_some())
            .map(|name| self.root.join(name))
            .collect();
        folders.sort();
        folders.truncate(8);
        self.left_out = folders.clone();
        folders
    }

    pub fn sort<'a>(&mut self, events: impl IntoIterator<Item = (&'a Path, u32)>) -> Batch {
        use flag::*;
        let mut batch = Batch::default();
        let mut seen: HashMap<PathBuf, usize> = HashMap::new();
        for (path, flags) in events {
            // Asked about first: being watched one by one, each is a root
            // of the stream, whose being made or replaced is told as the
            // root changing, which for the folder would mean a rescan.
            let setting = self.outer.settings.iter().any(|file| file == path);
            if setting || self.outer.files.iter().any(|file| file == path) {
                self.ignores.forget();
                batch.rules = true;
                // Another global excludes file may be named now, to be
                // watched in place of this one.
                batch.restart |= setting;
                continue;
            }
            if flags & (MUST_SCAN_SUB_DIRS | USER_DROPPED | KERNEL_DROPPED | ROOT_CHANGED | MOUNT | UNMOUNT) != 0 {
                batch.rescan = true;
                continue;
            }
            // Only a change of the extended attributes or the owner, as a
            // backup or Spotlight makes, is nothing anyone here shows.
            if flags & (ITEM_CREATED | ITEM_REMOVED | ITEM_RENAMED | ITEM_MODIFIED | ITEM_INODE_META_MOD) == 0 {
                continue;
            }
            if let Some(inside) = self.git_folders.iter().find_map(|folder| path.strip_prefix(folder).ok()) {
                batch.git |= is_git_state(inside);
                continue;
            }
            let Ok(relative) = path.strip_prefix(&self.root) else {
                continue;
            };
            if flags & (ITEM_IS_DIR | ITEM_INODE_META_MOD) == ITEM_IS_DIR | ITEM_INODE_META_MOD {
                self.find_linked_in(relative);
            }
            if relative.as_os_str().is_empty() {
                continue;
            }
            if relative.starts_with(".git") {
                if relative == Path::new(".git/info/exclude") {
                    // What git excludes is listed as `.gitignore` is.
                    self.ignores.forget();
                    batch.rules = true;
                    continue;
                }
                // `.git` is a file in a worktree: what it points to moved.
                batch.git |= relative == Path::new(".git") || is_git_state(relative.strip_prefix(".git").unwrap_or(relative));
                continue;
            }
            let name = relative.file_name().and_then(|name| name.to_str()).unwrap_or("");
            if matches!(name, ".gitignore" | ".ignore") {
                self.ignores.forget();
                batch.rules = true;
            }
            let moved = flags & (ITEM_CREATED | ITEM_REMOVED | ITEM_RENAMED) != 0;
            let found = std::fs::symlink_metadata(path).ok();
            let now = match &found {
                Some(found) if found.is_file() => Now::File,
                Some(found) if found.is_dir() => Now::Folder,
                _ => Now::Gone,
            };
            let inode = found.as_ref().map_or(0, std::os::unix::fs::MetadataExt::ino);
            // Whether it is ignored as a folder or as a file goes by what
            // it is now: the event may be of what was there before, a file
            // where a folder is now.
            let is_dir = match now {
                Now::File => false,
                Now::Folder => true,
                Now::Gone => flags & ITEM_IS_DIR != 0,
            };
            // A file of more than one name may be told of by a name that
            // is ignored, though another of its names is listed.
            let has_links = flags & (ITEM_IS_HARDLINK | ITEM_IS_LAST_HARDLINK) != 0;
            batch.linked |= has_links;
            if self.drop_ignored(relative, is_dir, moved, &mut batch) {
                // Ignored now, it may be listed once the rules change.
                if now == Now::File && has_links && self.linked.len() < LINKED_LOOKED_FOR {
                    self.linked.insert(relative.to_path_buf(), inode);
                }
                // The event may be of what was there before as well, the
                // system telling of both in one: a listed file where an
                // ignored folder is now is gone all the same.
                let was_other = match now {
                    Now::File => flags & ITEM_IS_DIR != 0,
                    Now::Folder => flags & ITEM_IS_FILE != 0,
                    Now::Gone => false,
                };
                if was_other && moved && self.ignores.ignored(relative, now == Now::File).is_none() {
                    note(&mut batch, &mut seen, relative, Now::Gone, true);
                }
                continue;
            }
            // The list of files, and the search's cache, know a file by
            // the name it has on disk; the system tells of a change by the
            // name it was made through, which on most Macs may be spelled
            // with other capitals, or with its accents composed otherwise.
            let spelled = spelled_on_disk(path, now == Now::Gone);
            let relative = match spelled.strip_prefix(&self.root) {
                Ok(spelled) if spelled != relative => {
                    if moved && now != Now::Gone {
                        // Renamed to other capitals: the old name is gone,
                        // though the system finds the file by it still.
                        note(&mut batch, &mut seen, relative, Now::Gone, true);
                    }
                    if self.drop_ignored(spelled, is_dir, moved, &mut batch) {
                        continue;
                    }
                    spelled
                }
                _ => relative,
            };
            if now == Now::File && has_links && self.linked.len() < LINKED_LOOKED_FOR {
                self.linked.insert(relative.to_path_buf(), inode);
            } else if now != Now::File {
                self.linked.remove(relative);
            }
            note(&mut batch, &mut seen, relative, now, moved);
        }
        self.look_for_linked(&mut batch, &mut seen);
        if batch.rules {
            let Self { root, ignores, left_out, .. } = self;
            batch.restart |= left_out
                .iter()
                .any(|folder| folder.strip_prefix(&*root).is_ok_and(|name| ignores.ignored(name, true).is_none()));
        }
        batch
    }

    /// Notes the files right in `folder`, relative, that may have been given
    /// another name: those that have one, and those changed a moment ago,
    /// whose other name may be gone again already. A name made for a file
    /// elsewhere, outside the folder or where nothing is watched, is told of
    /// only as a change to the folder the file is in, and from then on its
    /// removal is not told at all; so its files are looked for, as other
    /// files of more than one name are, whenever anything else is told.
    fn find_linked_in(&mut self, folder: &Path) {
        use std::os::unix::fs::MetadataExt;
        if self.linked.len() >= LINKED_LOOKED_FOR || self.ignores.ignored(folder, true).is_some() {
            return;
        }
        let Ok(entries) = std::fs::read_dir(self.root.join(folder)) else {
            return;
        };
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |now| now.as_secs() as i64);
        for entry in entries.flatten().take(MOVED_LOOKED_THROUGH) {
            let Ok(found) = entry.metadata() else {
                continue;
            };
            if !found.is_file() || (found.nlink() < 2 && now - found.ctime() > LINKED_RECENT_SECONDS) {
                continue;
            }
            let relative = folder.join(entry.file_name());
            if self.ignores.ignored(&relative, false).is_none() {
                self.linked.insert(relative, found.ino());
                if self.linked.len() >= LINKED_LOOKED_FOR {
                    return;
                }
            }
        }
    }

    /// Notes as gone the files of more than one name that are no longer
    /// where they were, and follows those that moved with their folder.
    fn look_for_linked(&mut self, batch: &mut Batch, seen: &mut HashMap<PathBuf, usize>) {
        use std::os::unix::fs::MetadataExt;
        if self.linked.is_empty() {
            return;
        }
        let Self { root, linked, .. } = self;
        let mut left: HashMap<u64, PathBuf> = HashMap::new();
        linked.retain(|relative, inode| {
            // What is there in its place may be an ignored folder, which
            // nothing is told of either.
            let there = std::fs::symlink_metadata(root.join(relative)).is_ok_and(|found| found.is_file());
            if !there {
                note(batch, seen, relative, Now::Gone, true);
                left.insert(*inode, relative.clone());
            }
            there
        });
        let moved_in: Vec<PathBuf> =
            batch.changes.iter().filter(|change| change.now == Now::Folder && change.moved).map(|change| change.path.clone()).collect();
        if left.is_empty() || moved_in.is_empty() {
            return;
        }
        let mut looked_through = 0;
        let mut folders: Vec<PathBuf> = moved_in;
        while let Some(folder) = folders.pop() {
            let Ok(entries) = std::fs::read_dir(root.join(&folder)) else {
                continue;
            };
            for entry in entries.flatten() {
                looked_through += 1;
                if looked_through > MOVED_LOOKED_THROUGH || left.is_empty() {
                    return;
                }
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                let relative = folder.join(entry.file_name());
                if kind.is_dir() {
                    folders.push(relative);
                } else if kind.is_file() {
                    let inode = entry.metadata().map_or(0, |found| found.ino());
                    if left.remove(&inode).is_some() && linked.len() < LINKED_LOOKED_FOR {
                        linked.insert(relative, inode);
                    }
                }
            }
        }
    }

    /// Whether `relative` is ignored, and so not told of; notes what the
    /// tree shows of it.
    fn drop_ignored(&mut self, relative: &Path, is_dir: bool, moved: bool, batch: &mut Batch) -> bool {
        match self.ignores.ignored(relative, is_dir) {
            None => false,
            // What is ignored is not listed, but the tree shows the
            // topmost of it.
            Some(false) => {
                batch.tree |= moved;
                true
            }
            Some(true) => true,
        }
    }
}

/// Puts a change in the batch, or if the path is there already, adds to it.
fn note(batch: &mut Batch, seen: &mut HashMap<PathBuf, usize>, path: &Path, now: Now, moved: bool) {
    match seen.get(path) {
        Some(&at) => batch.changes[at].moved |= moved,
        None => {
            seen.insert(path.to_path_buf(), batch.changes.len());
            batch.changes.push(Change { path: path.to_path_buf(), now, moved });
        }
    }
}

/// `path`, which is absolute, as the disk spells it. The last part of a
/// path that is gone, or is a link, is left as it is: there is nothing to
/// ask about, or asking would follow the link.
fn spelled_on_disk(path: &Path, gone_or_link: bool) -> PathBuf {
    let whole = if gone_or_link { None } else { std::fs::canonicalize(path).ok() };
    whole
        .or_else(|| Some(std::fs::canonicalize(path.parent()?).ok()?.join(path.file_name()?)))
        .unwrap_or_else(|| path.to_path_buf())
}

/// The system's count of changes to files so far, everywhere: a watcher
/// started from it (`Watcher::start_since`) tells of every change made after
/// this moment, even one made before the watcher began. 0 where there is no
/// watcher.
pub fn current_event() -> u64 {
    #[cfg(target_os = "macos")]
    {
        mac::current_event()
    }
    #[cfg(not(target_os = "macos"))]
    {
        0
    }
}

/// A stream of FSEvents on a folder, sorted into batches that go to the
/// sender. It stops when it is dropped.
pub struct Watcher {
    #[cfg(target_os = "macos")]
    _stream: mac::Stream,
}

impl Watcher {
    /// Starts watching as `start_since` does, from now on, sending each batch on.
    #[cfg(test)]
    pub fn start(root: &Path, sender: futures::channel::mpsc::UnboundedSender<Batch>) -> io::Result<Self> {
        Self::start_with(root, move |batch| {
            sender.unbounded_send(batch).ok();
        })
    }

    /// Starts watching as `start_since` does, from now on.
    #[cfg(test)]
    pub fn start_with(root: &Path, handle: impl FnMut(Batch) + Send + 'static) -> io::Result<Self> {
        Self::start_since(root, None, handle)
    }

    /// Starts watching `root`, an absolute path with symbolic links
    /// resolved, the git folders that belong to it elsewhere and the files
    /// of rules outside it (`OuterRules`). Takes a
    /// few milliseconds: run it off the main thread. Each batch that is not
    /// empty goes to `handle`, on the watcher's own thread: what must know
    /// of a change at once, before the main thread gets to it, learns of
    /// it there. Told also are the changes made since `since`, a moment
    /// `current_event` gave, so that whatever was listed after that moment,
    /// and before the watcher began, misses nothing.
    pub fn start_since(root: &Path, since: Option<u64>, mut handle: impl FnMut(Batch) + Send + 'static) -> io::Result<Self> {
        #[cfg(target_os = "macos")]
        {
            let git = git_folders(root);
            let mut watched = vec![root.to_path_buf()];
            watched.extend(git.iter().cloned());
            let mut sorter = Sorter::new(root, git);
            watched.extend(sorter.outer.all().cloned());
            let left_out = sorter.left_out();
            let stream = mac::Stream::start(&watched, &left_out, LATENCY_SECONDS, since, move |events| {
                let batch = sorter.sort(events.iter().map(|(path, flags)| (path.as_path(), *flags)));
                if !batch.is_empty() {
                    handle(batch);
                }
            })?;
            Ok(Self { _stream: stream })
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (root, since, &mut handle);
            Err(io::Error::new(io::ErrorKind::Unsupported, "no file watcher on this system"))
        }
    }

    /// Hands over the events the system has so far, before it returns.
    #[cfg(test)]
    pub fn flush(&self) {
        #[cfg(target_os = "macos")]
        self._stream.flush();
    }
}

#[cfg(target_os = "macos")]
mod mac {
    //! FSEvents and the bits of CoreFoundation and libdispatch it needs,
    //! declared by hand: no crate we have offers them.

    use std::ffi::{CStr, c_char, c_void};
    use std::io;
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};

    type CFIndex = isize;
    type CFRef = *const c_void;
    type FSEventStreamRef = *mut c_void;
    type DispatchQueue = *mut c_void;

    #[repr(C)]
    struct FSEventStreamContext {
        version: CFIndex,
        info: *mut c_void,
        retain: Option<extern "C" fn(*const c_void) -> *const c_void>,
        release: Option<extern "C" fn(*const c_void)>,
        copy_description: Option<extern "C" fn(*const c_void) -> CFRef>,
    }

    type Callback = extern "C" fn(FSEventStreamRef, *mut c_void, usize, *mut c_void, *const u32, *const u64);

    const SINCE_NOW: u64 = u64::MAX;
    const NO_DEFER: u32 = 0x2;
    const WATCH_ROOT: u32 = 0x4;
    const FILE_EVENTS: u32 = 0x10;
    const UTF8: u32 = 0x0800_0100;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFTypeArrayCallBacks: c_void;
        fn CFStringCreateWithBytes(allocator: CFRef, bytes: *const u8, length: CFIndex, encoding: u32, external: u8) -> CFRef;
        fn CFArrayCreate(allocator: CFRef, values: *const CFRef, count: CFIndex, callbacks: *const c_void) -> CFRef;
        fn CFRelease(object: CFRef);
    }

    #[link(name = "CoreServices", kind = "framework")]
    unsafe extern "C" {
        fn FSEventStreamCreate(
            allocator: CFRef,
            callback: Callback,
            context: *const FSEventStreamContext,
            paths: CFRef,
            since: u64,
            latency: f64,
            flags: u32,
        ) -> FSEventStreamRef;
        fn FSEventsGetCurrentEventId() -> u64;
        fn FSEventStreamSetDispatchQueue(stream: FSEventStreamRef, queue: DispatchQueue);
        fn FSEventStreamSetExclusionPaths(stream: FSEventStreamRef, paths: CFRef) -> u8;
        fn FSEventStreamStart(stream: FSEventStreamRef) -> u8;
        #[cfg(test)]
        fn FSEventStreamFlushSync(stream: FSEventStreamRef);
        fn FSEventStreamStop(stream: FSEventStreamRef);
        fn FSEventStreamInvalidate(stream: FSEventStreamRef);
        fn FSEventStreamRelease(stream: FSEventStreamRef);
    }

    unsafe extern "C" {
        fn dispatch_queue_create(label: *const c_char, attributes: *const c_void) -> DispatchQueue;
        fn dispatch_release(object: DispatchQueue);
    }

    type Handler = Box<dyn FnMut(Vec<(PathBuf, u32)>) + Send>;

    pub struct Stream {
        stream: FSEventStreamRef,
        queue: DispatchQueue,
    }

    // The stream and its queue are only started, flushed and stopped
    // through these handles, which FSEvents allows from any thread.
    unsafe impl Send for Stream {}

    impl Stream {
        /// Starts telling `handler` of what changes under `paths`, but for
        /// what is under `excluded`, of which the system takes 8 at most.
        pub fn start(
            paths: &[PathBuf],
            excluded: &[PathBuf],
            latency: f64,
            since: Option<u64>,
            handler: impl FnMut(Vec<(PathBuf, u32)>) + Send + 'static,
        ) -> io::Result<Self> {
            let handler: Box<Handler> = Box::new(Box::new(handler));
            let context = FSEventStreamContext {
                version: 0,
                info: Box::into_raw(handler).cast(),
                retain: None,
                // The stream owns the handler, and lets it go when it is
                // done with it: after the last event has been handled.
                release: Some(release),
                copy_description: None,
            };
            unsafe {
                let array = array_of(paths);
                let stream = FSEventStreamCreate(std::ptr::null(), handle, &context, array, since.unwrap_or(SINCE_NOW), latency, NO_DEFER | WATCH_ROOT | FILE_EVENTS);
                CFRelease(array);
                if stream.is_null() {
                    release(context.info);
                    return Err(io::Error::other("FSEvents would not make a stream"));
                }
                if !excluded.is_empty() {
                    // Leaving out is only a saving: what is excluded would
                    // be dropped when sorted all the same.
                    let array = array_of(&excluded[..excluded.len().min(8)]);
                    FSEventStreamSetExclusionPaths(stream, array);
                    CFRelease(array);
                }
                let queue = dispatch_queue_create(c"geckon.watcher".as_ptr(), std::ptr::null());
                FSEventStreamSetDispatchQueue(stream, queue);
                if FSEventStreamStart(stream) == 0 {
                    FSEventStreamInvalidate(stream);
                    FSEventStreamRelease(stream);
                    dispatch_release(queue);
                    return Err(io::Error::other("FSEvents would not start the stream"));
                }
                Ok(Self { stream, queue })
            }
        }

        #[cfg(test)]
        pub fn flush(&self) {
            unsafe { FSEventStreamFlushSync(self.stream) }
        }
    }

    impl Drop for Stream {
        fn drop(&mut self) {
            unsafe {
                FSEventStreamStop(self.stream);
                FSEventStreamInvalidate(self.stream);
                FSEventStreamRelease(self.stream);
                dispatch_release(self.queue);
            }
        }
    }

    pub fn current_event() -> u64 {
        unsafe { FSEventsGetCurrentEventId() }
    }

    /// A CoreFoundation array of the paths as strings, to be released.
    unsafe fn array_of(paths: &[PathBuf]) -> CFRef {
        unsafe {
            let strings: Vec<CFRef> = paths
                .iter()
                .map(|path| {
                    let bytes = path.as_os_str().as_bytes();
                    CFStringCreateWithBytes(std::ptr::null(), bytes.as_ptr(), bytes.len() as CFIndex, UTF8, 0)
                })
                .collect();
            let array = CFArrayCreate(std::ptr::null(), strings.as_ptr(), strings.len() as CFIndex, &raw const kCFTypeArrayCallBacks);
            for string in &strings {
                CFRelease(*string);
            }
            array
        }
    }

    extern "C" fn release(info: *const c_void) {
        drop(unsafe { Box::from_raw(info as *mut Handler) });
    }

    extern "C" fn handle(_: FSEventStreamRef, info: *mut c_void, count: usize, paths: *mut c_void, flags: *const u32, _: *const u64) {
        // The events come one hand-over at a time on the stream's serial
        // queue, so the handler is never in use twice at once.
        let handler = unsafe { &mut *(info as *mut Handler) };
        let paths = paths as *const *const c_char;
        let events = (0..count)
            .map(|at| unsafe {
                let path = CStr::from_ptr(*paths.add(at));
                (Path::new(std::ffi::OsStr::from_bytes(path.to_bytes())).to_path_buf(), *flags.add(at))
            })
            .collect();
        handler(events);
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use futures::channel::mpsc::{TryRecvError, UnboundedReceiver, unbounded};

    use super::*;
    use crate::project::testing::TempProject;

    #[test]
    fn what_git_ignores_is_ignored_and_the_topmost_of_it_noted() {
        let folder = TempProject::new(&[
            (".gitignore", "target/\n*.log\n!keep.log\n"),
            ("src/.gitignore", "generated.rs\n"),
            ("src/main.rs", ""),
        ]);
        let mut ignores = Ignores::new(&folder.root);
        let ignored = |path: &str, is_dir: bool, ignores: &mut Ignores| ignores.ignored(Path::new(path), is_dir);
        assert_eq!(ignored("src/main.rs", false, &mut ignores), None);
        assert_eq!(ignored("src", true, &mut ignores), None);
        assert_eq!(ignored("target", true, &mut ignores), Some(false));
        assert_eq!(ignored("target/debug/build/x.o", false, &mut ignores), Some(true));
        assert_eq!(ignored("build.log", false, &mut ignores), Some(false));
        assert_eq!(ignored("keep.log", false, &mut ignores), None);
        assert_eq!(ignored("src/generated.rs", false, &mut ignores), Some(false));
        assert_eq!(ignored("other/generated.rs", false, &mut ignores), None);

        // What the system is asked to leave out: ignored folders right in
        // the open folder, never git's.
        std::fs::create_dir_all(folder.path("target")).unwrap();
        std::fs::create_dir_all(folder.path(".git")).unwrap();
        assert_eq!(Sorter::new(&folder.root, Vec::new()).left_out(), [folder.path("target")]);
    }

    #[test]
    fn the_git_folders_of_a_worktree_are_watched_with_it() {
        let main = TempProject::new(&[("a.rs", "")]);
        crate::git::testing::init_repo(&main);
        // A plain repository keeps its state inside the folder.
        assert_eq!(git_folders(&main.root), Vec::<PathBuf>::new());
        let elsewhere = TempProject::new(&[]);
        let tree = elsewhere.path("tree");
        let added = std::process::Command::new("git").arg("-C").arg(&main.root).args(["worktree", "add", "-q"]).arg(&tree).output().unwrap();
        assert!(added.status.success());
        assert_eq!(git_folders(&tree), [main.path(".git/worktrees/tree"), main.path(".git")]);
    }

    /// Sorts events as the system would tell of them, each with the
    /// flags of a file written in place, or a folder's.
    fn sort_written(sorter: &mut Sorter, paths: &[PathBuf]) -> Batch {
        sorter.sort(paths.iter().map(|path| (path.as_path(), flag::ITEM_MODIFIED | if path.is_dir() { flag::ITEM_IS_DIR } else { 0 })))
    }

    #[test]
    fn a_file_written_through_its_name_in_other_capitals_is_told_by_its_own() {
        // Most Macs' disks hold one file for "a.rs" and "A.RS", and the
        // system tells of a write by the name it was written through.
        let folder = TempProject::new(&[("Sub/abc.rs", ""), ("Sub/caf\u{e9}.rs", "")]);
        if !folder.path("SUB/ABC.RS").exists() {
            return;
        }
        let mut sorter = Sorter::new(&folder.root, Vec::new());
        let batch = sort_written(&mut sorter, &[folder.path("SUB/ABC.RS"), folder.path("sub/cafe\u{301}.rs")]);
        let told: Vec<&Path> = batch.changes.iter().map(|change| change.path.as_path()).collect();
        assert_eq!(told, [Path::new("Sub/abc.rs"), Path::new("Sub/caf\u{e9}.rs")]);
    }

    #[test]
    fn a_file_renamed_to_other_capitals_is_gone_by_its_old_name() {
        let folder = TempProject::new(&[("readme.md", "")]);
        if !folder.path("README.MD").exists() {
            return;
        }
        std::fs::rename(folder.path("readme.md"), folder.path("README.md")).unwrap();
        let mut sorter = Sorter::new(&folder.root, Vec::new());
        let renamed = flag::ITEM_RENAMED;
        let batch = sorter.sort([(folder.path("readme.md").as_path(), renamed), (folder.path("README.md").as_path(), renamed)]);
        assert_eq!(batch.changes, [Change { path: "readme.md".into(), now: Now::Gone, moved: true }, Change { path: "README.md".into(), now: Now::File, moved: true }]);
    }

    #[test]
    fn what_is_ignored_as_a_folder_goes_by_what_is_there_now() {
        let folder = TempProject::new(&[(".gitignore", "n*/\n"), ("n1/a.rs", ""), ("n2", "")]);
        let mut sorter = Sorter::new(&folder.root, Vec::new());
        // Told of the file that was there, where an ignored folder is now,
        // which is gone; and of the folder that was there, where a file is.
        let batch = sorter.sort([
            (folder.path("n1").as_path(), flag::ITEM_REMOVED | flag::ITEM_IS_FILE),
            (folder.path("n2").as_path(), flag::ITEM_REMOVED | flag::ITEM_IS_DIR),
        ]);
        assert_eq!(
            batch.changes,
            [Change { path: "n1".into(), now: Now::Gone, moved: true }, Change { path: "n2".into(), now: Now::File, moved: true }]
        );
    }

    #[test]
    fn a_change_to_a_file_of_more_than_one_name_is_told_as_such() {
        let folder = TempProject::new(&[(".gitignore", "*.tmp\n"), ("a.rs", "")]);
        std::fs::hard_link(folder.path("a.rs"), folder.path("b.rs")).unwrap();
        std::fs::hard_link(folder.path("a.rs"), folder.path("c.tmp")).unwrap();
        let mut sorter = Sorter::new(&folder.root, Vec::new());
        assert!(!sort_written(&mut sorter, &[folder.path("a.rs")]).linked);
        let batch = sorter.sort([(folder.path("b.rs").as_path(), flag::ITEM_MODIFIED | flag::ITEM_IS_HARDLINK)]);
        assert!(batch.linked && !batch.is_empty());
        // Told of by its ignored name only.
        let batch = sorter.sort([(folder.path("c.tmp").as_path(), flag::ITEM_REMOVED | flag::ITEM_IS_HARDLINK)]);
        assert!(batch.linked && batch.changes.is_empty() && !batch.is_empty());
    }

    #[test]
    fn a_file_that_had_another_name_is_looked_for_whenever_anything_is_told() {
        let folder = TempProject::new(&[(".gitignore", "n*/\n"), ("a.rs", ""), ("b.rs", ""), ("n1", "")]);
        let mut sorter = Sorter::new(&folder.root, Vec::new());
        let linked = flag::ITEM_MODIFIED | flag::ITEM_IS_FILE | flag::ITEM_IS_HARDLINK;
        sorter.sort([(folder.path("a.rs").as_path(), linked), (folder.path("n1").as_path(), linked)]);
        // Removed, and nothing told of it; and the other in place of an
        // ignored folder.
        std::fs::remove_file(folder.path("a.rs")).unwrap();
        std::fs::remove_file(folder.path("n1")).unwrap();
        std::fs::create_dir(folder.path("n1")).unwrap();
        let batch = sorter.sort([
            (folder.path("n1").as_path(), flag::ITEM_CREATED | flag::ITEM_IS_DIR),
            (folder.path("b.rs").as_path(), flag::ITEM_MODIFIED | flag::ITEM_IS_FILE),
        ]);
        for gone in ["a.rs", "n1"] {
            assert!(batch.changes.contains(&Change { path: gone.into(), now: Now::Gone, moved: true }), "{:?}", batch.changes);
        }
        // Told once.
        assert_eq!(sort_written(&mut sorter, &[folder.path("b.rs")]).changes.len(), 1);
        // Moved with its folder, of whose files nothing is told, and then
        // removed.
        folder.write("d1/c.rs", "");
        sorter.sort([(folder.path("d1/c.rs").as_path(), linked)]);
        std::fs::create_dir(folder.path("d2")).unwrap();
        std::fs::rename(folder.path("d1"), folder.path("d2/d3")).unwrap();
        let batch = sorter.sort([
            (folder.path("d1").as_path(), flag::ITEM_RENAMED | flag::ITEM_IS_DIR),
            (folder.path("d2/d3").as_path(), flag::ITEM_RENAMED | flag::ITEM_IS_DIR),
        ]);
        assert!(batch.changes.contains(&Change { path: "d1/c.rs".into(), now: Now::Gone, moved: true }), "{:?}", batch.changes);
        std::fs::remove_file(folder.path("d2/d3/c.rs")).unwrap();
        let batch = sort_written(&mut sorter, &[folder.path("b.rs")]);
        assert!(batch.changes.contains(&Change { path: "d2/d3/c.rs".into(), now: Now::Gone, moved: true }), "{:?}", batch.changes);
        // Told of while ignored, and removed before the rules let it be
        // listed.
        folder.write("n2.tmp", "");
        folder.write(".gitignore", "*.tmp\n");
        sorter.sort([(folder.path(".gitignore").as_path(), flag::ITEM_MODIFIED | flag::ITEM_IS_FILE)]);
        sorter.sort([(folder.path("n2.tmp").as_path(), linked)]);
        std::fs::remove_file(folder.path("n2.tmp")).unwrap();
        folder.write(".gitignore", "");
        let batch = sort_written(&mut sorter, &[folder.path(".gitignore")]);
        assert!(batch.changes.contains(&Change { path: "n2.tmp".into(), now: Now::Gone, moved: true }), "{:?}", batch.changes);
    }

    #[test]
    fn a_change_to_what_git_excludes_changes_the_rules() {
        let folder = TempProject::new(&[("a.rs", ""), (".git/info/exclude", "a.rs\n")]);
        let mut sorter = Sorter::new(&folder.root, Vec::new());
        assert!(sort_written(&mut sorter, &[folder.path("a.rs")]).changes.is_empty());
        folder.write(".git/info/exclude", "");
        let batch = sort_written(&mut sorter, &[folder.path(".git/info/exclude"), folder.path("a.rs")]);
        assert!(batch.rules);
        assert_eq!(batch.changes.iter().map(|change| change.path.as_path()).collect::<Vec<_>>(), [Path::new("a.rs")]);
    }

    #[test]
    fn the_rules_above_the_folder_and_the_global_ones_are_watched() {
        let folder = TempProject::new(&[("repo/.gitignore", "*.log\n"), ("repo/sub/a.rs", ""), ("settings", "")]);
        std::fs::create_dir_all(folder.path("repo/.git")).unwrap();
        let root = folder.path("repo/sub");
        let outer = OuterRules::of(&root);
        // Up to the top of the repository, there or not, and no further.
        assert!(outer.files.contains(&folder.path("repo/.gitignore")) && outer.files.contains(&folder.path("repo/.ignore")));
        assert!(!outer.files.iter().any(|file| file.parent() == Some(folder.root.as_path())), "{outer:?}");

        let mut sorter = Sorter::new(&root, Vec::new());
        sorter.outer.settings = vec![folder.path("settings")];
        // Made, or replaced as an editor saves, it is told as a root of
        // the stream changing: the rules changed, nothing more.
        let made = flag::ROOT_CHANGED | flag::ITEM_CREATED | flag::ITEM_IS_FILE;
        let batch = sorter.sort([(folder.path("repo/.ignore").as_path(), made)]);
        assert!(batch.rules && !batch.rescan && !batch.restart, "{batch:?}");
        // A setting may name another file to watch.
        let batch = sort_written(&mut sorter, &[folder.path("settings")]);
        assert!(batch.rules && batch.restart, "{batch:?}");
        // The folder's own root changing still means a rescan.
        assert!(sorter.sort([(root.as_path(), flag::ROOT_CHANGED)]).rescan);

        // Told by the system, which watches them with the folder.
        let (sender, mut batches) = unbounded();
        let watcher = Watcher::start(&root, sender).unwrap();
        folder.write("repo/.gitignore", "*.tmp\n");
        wait_for(&mut batches, |batch| batch.rules);
        folder.write("repo/.ignore", "x\n");
        wait_for(&mut batches, |batch| batch.rules);
        // What the system still has to tell of these is over first.
        for _ in 0..3 {
            watcher.flush();
            std::thread::sleep(Duration::from_millis(100));
            while batches.try_recv().is_ok() {}
        }
        // Nothing else above the folder is told of.
        folder.write("repo/other.rs", "");
        folder.write("repo/sub/b.rs", "");
        let got = wait_for(&mut batches, |batch| !batch.changes.is_empty());
        watcher.flush();
        assert!(!got.rules && !got.rescan, "{got:?}");
        assert_eq!(got.changes.iter().map(|change| change.path.as_path()).collect::<Vec<_>>(), [Path::new("b.rs")]);
    }

    #[test]
    fn a_folder_left_out_that_is_no_longer_ignored_asks_for_a_new_watcher() {
        let folder = TempProject::new(&[(".gitignore", "target/\n*.log\n"), ("target/a.rs", ""), ("a.rs", "")]);
        let mut sorter = Sorter::new(&folder.root, Vec::new());
        assert_eq!(sorter.left_out(), [folder.path("target")]);
        // Other rules change: what is left out is still ignored.
        folder.write(".gitignore", "target/\n");
        assert!(!sort_written(&mut sorter, &[folder.path(".gitignore")]).restart);
        // It is not any more: the system would not tell of what is
        // written in it, so the watcher is no longer to be trusted.
        folder.write(".gitignore", "");
        let batch = sort_written(&mut sorter, &[folder.path(".gitignore")]);
        assert!(batch.rules && batch.restart);
        assert!(!batch.is_empty());
    }

    #[test]
    fn a_file_given_a_name_elsewhere_is_followed_to_its_removal() {
        let folder = TempProject::new(&[("sub/a.rs", "a"), ("sub/old.rs", "old"), ("top.rs", "top")]);
        let elsewhere = TempProject::new(&[]);
        let (sender, mut batches) = unbounded();
        let watcher = Watcher::start(&folder.root, sender).unwrap();
        // A name made for each outside the folder, and removed at once:
        // the system tells only of the folders the files are in, if that.
        for (file, link) in [("sub/a.rs", "a"), ("top.rs", "top")] {
            std::fs::hard_link(folder.path(file), elsewhere.path(link)).unwrap();
            std::fs::remove_file(elsewhere.path(link)).unwrap();
        }
        std::thread::sleep(Duration::from_millis(300));
        watcher.flush();
        while batches.try_recv().is_ok() {}
        // Their removal is not told of either, but found with the next
        // change of anything else.
        std::fs::remove_file(folder.path("sub/a.rs")).unwrap();
        std::fs::remove_file(folder.path("top.rs")).unwrap();
        folder.write("other.rs", "");
        let gone = |batch: &Batch, path: &str| batch.changes.contains(&Change { path: path.into(), now: Now::Gone, moved: true });
        let got = wait_for(&mut batches, |batch| gone(batch, "sub/a.rs") && gone(batch, "top.rs"));
        assert!(!gone(&got, "sub/old.rs"));
    }

    #[test]
    fn what_git_keeps_is_told_apart_from_its_objects() {
        for (path, said) in [("HEAD", true), ("index", true), ("refs/heads/main", true), ("index.lock", false), ("objects/ab/cdef", false), ("logs/HEAD", false), ("worktrees/x/HEAD", true)] {
            assert_eq!(is_git_state(Path::new(path)), said, "{path}");
        }
    }

    /// Waits for batches until `done` says what has come is enough, and
    /// gives them, merged, or fails after a few seconds.
    fn wait_for(batches: &mut UnboundedReceiver<Batch>, done: impl Fn(&Batch) -> bool) -> Batch {
        let mut got = Batch::default();
        let start = Instant::now();
        while !done(&got) {
            assert!(start.elapsed() < Duration::from_secs(5), "only got {got:?}");
            match batches.try_recv() {
                Ok(batch) => got.merge(batch),
                Err(TryRecvError::Closed) => panic!("the watcher stopped"),
                Err(TryRecvError::Empty) => std::thread::sleep(Duration::from_millis(2)),
            }
        }
        got
    }

    #[test]
    fn files_written_made_and_removed_are_told_and_ignored_ones_are_not() {
        let folder = TempProject::new(&[(".gitignore", "target/\n"), ("a.rs", ""), ("target/old.o", "")]);
        let (sender, mut batches) = unbounded();
        let watcher = Watcher::start(&folder.root, sender).unwrap();
        folder.write("target/new.o", "");
        folder.write("a.rs", "changed");
        folder.write("sub/b.rs", "");
        std::fs::remove_file(folder.path("a.rs")).unwrap();
        let has = |batch: &Batch, path: &str, now: Now| batch.changes.iter().any(|change| change.path == Path::new(path) && change.now == now);
        let got = wait_for(&mut batches, |batch| has(batch, "a.rs", Now::Gone) && has(batch, "sub/b.rs", Now::File));
        assert!(has(&got, "sub", Now::Folder));
        watcher.flush();
        let mut got = got;
        while let Ok(batch) = batches.try_recv() {
            got.merge(batch);
        }
        assert!(got.changes.iter().all(|change| !change.path.starts_with("target")), "{got:?}");
        drop(watcher);
        // The stream lets go of its end of the channel when it stops.
        let start = Instant::now();
        while !matches!(batches.try_recv(), Err(TryRecvError::Closed)) {
            assert!(start.elapsed() < Duration::from_secs(5), "the watcher did not stop");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn a_change_made_before_the_watcher_began_is_told_if_asked_for() {
        let folder = TempProject::new(&[("a.rs", "")]);
        let since = current_event();
        // Written after the folder was, say, listed, and before the
        // watcher has started.
        folder.write("b.rs", "");
        let (sender, mut batches) = unbounded();
        let _watcher = Watcher::start_since(&folder.root, Some(since), move |batch| {
            sender.unbounded_send(batch).ok();
        })
        .unwrap();
        wait_for(&mut batches, |batch| batch.changes.iter().any(|change| change.path == Path::new("b.rs") && change.now == Now::File));
    }

    /// The processor time this process has used, and how many times its
    /// threads have gone to sleep and been woken, as the system counts.
    #[cfg(target_os = "macos")]
    fn usage() -> (Duration, i64) {
        unsafe extern "C" {
            fn getrusage(who: i32, usage: *mut [i64; 18]) -> i32;
        }
        // Two `timeval`s of 16 bytes each, then 14 `long`s, of which the
        // twelfth counts voluntary context switches.
        let mut usage = [0i64; 18];
        assert_eq!(unsafe { getrusage(0, &mut usage) }, 0);
        let time = |at: usize| Duration::from_secs(usage[at] as u64) + Duration::from_micros((usage[at + 1] & 0xffff_ffff) as u64);
        (time(0) + time(2), usage[14])
    }

    /// Not a test: what the watcher costs, and how soon it tells. Run with
    /// `cargo test --release --offline -- --ignored measure_the_watcher
    /// --nocapture`.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore]
    fn measure_the_watcher() {
        use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
        use std::sync::{Arc, Mutex};

        let folder = TempProject::new(&[(".gitignore", "target/\n")]);
        for file in 0..10_000 {
            folder.write(&format!("module_{:03}/file_{file}.rs", file / 10), "pub fn work() {}\n");
        }
        std::fs::create_dir_all(folder.path("target")).unwrap();
        let files = crate::project::walk(&folder.root);

        // What the window did every two seconds before: one look at each
        // folder holding a listed file.
        let mut looks: Vec<Duration> = (0..7)
            .map(|_| {
                let start = Instant::now();
                let places = crate::workspace::places_to_watch(&folder.root, &files);
                std::hint::black_box(crate::workspace::marks_of(&places));
                start.elapsed()
            })
            .collect();
        looks.sort();
        println!("a look at {} folders, as every 2 s before: median {:?}, slowest {:?}", files.len() / 10 + 1, looks[3], looks[6]);

        // The watcher, counting each time it is woken and how long it is busy.
        let calls = Arc::new(AtomicUsize::new(0));
        let events = Arc::new(AtomicUsize::new(0));
        let busy = Arc::new(Mutex::new(Duration::ZERO));
        let start_stream = |left_out: &[PathBuf]| {
            let (sender, batches) = unbounded();
            let mut sorter = Sorter::new(&folder.root, git_folders(&folder.root));
            let (calls, events, busy) = (calls.clone(), events.clone(), busy.clone());
            let stream = mac::Stream::start(std::slice::from_ref(&folder.root), left_out, LATENCY_SECONDS, None, move |told| {
                let start = Instant::now();
                calls.fetch_add(1, Relaxed);
                events.fetch_add(told.len(), Relaxed);
                let batch = sorter.sort(told.iter().map(|(path, flags)| (path.as_path(), *flags)));
                if !batch.is_empty() {
                    sender.unbounded_send((Instant::now(), batch)).ok();
                }
                *busy.lock().unwrap() += start.elapsed();
            })
            .unwrap();
            (stream, batches)
        };
        let (stream, mut batches) = start_stream(&[]);
        std::thread::sleep(Duration::from_millis(300));
        while batches.try_recv().is_ok() {}

        let (time, switches) = usage();
        calls.store(0, Relaxed);
        std::thread::sleep(Duration::from_secs(10));
        let (time_after, switches_after) = usage();
        println!(
            "idle for 10 s: woken {} times, processor {:?}, context switches {} (one is this thread's sleep)",
            calls.load(Relaxed),
            time_after - time,
            switches_after - switches
        );

        // From a write to the batch that tells of it.
        let mut delays: Vec<Duration> = (0..21)
            .map(|run| {
                std::thread::sleep(Duration::from_millis(50));
                let path = folder.path(&format!("module_{:03}/file_{}.rs", run, run * 10));
                let start = Instant::now();
                std::fs::write(&path, format!("pub fn work_{run}() {{}}\n")).unwrap();
                loop {
                    if let Ok((when, batch)) = batches.try_recv()
                        && batch.changes.iter().any(|change| folder.root.join(&change.path) == path)
                    {
                        return when - start;
                    }
                    assert!(start.elapsed() < Duration::from_secs(5));
                    std::thread::sleep(Duration::from_micros(100));
                }
            })
            .collect();
        delays.sort();
        println!("from a write to the batch telling of it: median {:?}, fastest {:?}, slowest {:?}", delays[10], delays[0], delays[20]);

        drop(stream);

        // A build's burst where git ignores, with every event told and with
        // the folder left out of what the system tells.
        for (how, left_out) in [("all told", vec![]), ("target/ left out", vec![folder.path("target")])] {
            let (stream, mut batches) = start_stream(&left_out);
            std::thread::sleep(Duration::from_millis(300));
            let (calls_before, events_before) = (calls.load(Relaxed), events.load(Relaxed));
            *busy.lock().unwrap() = Duration::ZERO;
            let (time, _) = usage();
            let start = Instant::now();
            for file in 0..10_000 {
                folder.write(&format!("target/debug/{}/unit-{file}.o", left_out.len()), "");
            }
            let written = start.elapsed();
            stream.flush();
            std::thread::sleep(Duration::from_millis(200));
            let (time_after, _) = usage();
            let (mut handed, mut rescans) = (0, 0);
            while let Ok((_, batch)) = batches.try_recv() {
                handed += 1;
                rescans += usize::from(batch.rescan);
            }
            println!(
                "10,000 files written in target/ in {written:?}, {how}: woken {} times for {} events, busy {:?}, {handed} batches handed on ({rescans} asking for a rescan), the process's processor time with the writing {:?}",
                calls.load(Relaxed) - calls_before,
                events.load(Relaxed) - events_before,
                *busy.lock().unwrap(),
                time_after - time
            );
        }
    }
}
