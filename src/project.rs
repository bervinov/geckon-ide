//! The open folder and the files open in tabs.
//!
//! `Project` is a model with no view of its own. The workspace draws it, and
//! the file tree, the pickers and the AI panel all go through it to open and
//! find files, so there is one answer to "which files are open".

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use gpui::{App, Context, Entity, EntityId, EventEmitter, Task, prelude::*};

use crate::buffer::Buffer;
use crate::editor::{Editor, EditorEvent};
use crate::git::{self, FileStatus};
use crate::settings::Settings;

mod outside;

pub use outside::DiskChanges;
#[cfg(test)]
pub use outside::WatchInTests;

/// Indexing stops here; a folder with more files is almost certainly not
/// source code, and listing it all would only slow the pickers down.
const MAX_INDEXED_FILES: usize = 200_000;

pub enum ProjectEvent {
    /// Another tab became the one on screen, or the last tab was closed.
    ActiveChanged,
    /// Escape was pressed in a tab.
    Escaped,
    /// Files of the folder may have been created, removed or rewritten.
    FilesChanged,
    /// The watcher saw these files change on disk: by something else, or
    /// by a save here. Whatever keeps something of their contents is to
    /// forget it.
    ChangedOnDisk(Arc<DiskChanges>),
}

/// One of the two panes tabs are shown in. Every tab is in the first
/// unless it was moved beside it, and while none is, there is one pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pane {
    First,
    Second,
}

impl Pane {
    pub fn other(self) -> Pane {
        match self {
            Pane::First => Pane::Second,
            Pane::Second => Pane::First,
        }
    }
}

pub struct Project {
    /// The open folder, as an absolute path with symlinks resolved.
    root: Option<PathBuf>,
    /// The tabs of both panes, each pane showing its own in this order.
    tabs: Vec<Entity<Editor>>,
    /// Index of the tab that has the keyboard; meaningless while there are
    /// no tabs.
    active: usize,
    /// The tabs of the second pane. Never all of the tabs: when the first
    /// pane is left with none, the second takes its place.
    beside: HashSet<EntityId>,
    /// The tab on show in the pane that does not have the keyboard.
    resting: Option<EntityId>,
    /// The files under `root`, relative to it and sorted, minus what
    /// `.gitignore` excludes. Empty until the first indexing run ends.
    files: Arc<Vec<PathBuf>>,
    indexing: Option<Task<()>>,
    /// What git says about the folder, as of the last indexing run.
    git: git::Snapshot,
    /// The folders that have changed files somewhere inside them.
    changed_folders: HashSet<PathBuf>,
    /// Goes up whenever the folder, its files, what git says of them or the
    /// set of tabs changes: everything but what happens inside a tab.
    revision: u64,
    /// What each tab last showed to the rest of the window.
    shown: HashMap<EntityId, TabState>,
    /// The watcher of the open folder, if there is one.
    watching: Option<outside::Watching>,
    /// Folders the watcher told of being listed.
    listings: outside::Listings,
}

/// What the rest of the window shows of a tab, or acts on: its text, where
/// the cursor is, its file and whether it is saved. A tab that scrolls,
/// blinks its cursor or opens a hint changes none of it.
#[derive(Clone, PartialEq)]
struct TabState {
    version: u64,
    is_dirty: bool,
    selection: std::ops::Range<usize>,
    cursors: usize,
    path: Option<PathBuf>,
    /// What is known of who changed its lines, shown for the cursor's.
    blame: u64,
}

impl TabState {
    fn of(editor: &Editor) -> Self {
        let buffer = editor.buffer();
        Self {
            version: buffer.version(),
            is_dirty: buffer.is_dirty(),
            selection: editor.selected_range(),
            cursors: editor.cursor_count(),
            path: buffer.path().map(Path::to_path_buf),
            blame: editor.git_blame_stamp(),
        }
    }

    /// Whether `editor` still shows this. Compares without copying the path.
    fn holds_for(&self, editor: &Editor) -> bool {
        let buffer = editor.buffer();
        self.version == buffer.version()
            && self.is_dirty == buffer.is_dirty()
            && self.selection == editor.selected_range()
            && self.cursors == editor.cursor_count()
            && self.blame == editor.git_blame_stamp()
            && self.path.as_deref() == buffer.path()
    }
}

impl Project {
    pub fn new() -> Self {
        Self {
            root: None,
            tabs: Vec::new(),
            active: 0,
            beside: HashSet::new(),
            resting: None,
            files: Arc::default(),
            indexing: None,
            git: git::Snapshot::default(),
            changed_folders: HashSet::new(),
            revision: 0,
            shown: HashMap::new(),
            watching: None,
            listings: outside::Listings::default(),
        }
    }

    /// Announces a change to anything but the inside of a tab.
    fn changed(&mut self, cx: &mut Context<Self>) {
        self.revision += 1;
        let tabs = &self.tabs;
        self.shown.retain(|id, _| tabs.iter().any(|tab| tab.entity_id() == *id));
        cx.notify();
    }

    /// A number that goes up whenever the folder, its files, what git says
    /// of them or the set of tabs changes. What happens inside a tab leaves
    /// it as it is, so a view that shows none of that can tell when it has
    /// nothing new to draw.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// The git branch the folder is on, if it is a repository.
    pub fn branch(&self) -> Option<&str> {
        self.git.branch.as_deref()
    }

    /// How many commits the branch has that the one it follows elsewhere
    /// has not, and the other way round. `None` if it follows none.
    pub fn git_ahead_behind(&self) -> Option<(usize, usize)> {
        self.git.upstream.as_ref().map(|_| (self.git.ahead, self.git.behind))
    }

    /// Whether a merge has stopped for its conflicts to be resolved.
    pub fn git_merging(&self) -> bool {
        self.git.merging
    }

    /// The branch a rebase that has stopped for its conflicts to be
    /// resolved is rebasing, if one has.
    pub fn git_rebasing(&self) -> Option<&str> {
        self.git.rebasing.as_deref()
    }

    /// The files that differ from the last commit, by path, in order.
    pub fn git_changes(&self) -> Vec<(PathBuf, FileStatus)> {
        let mut changes: Vec<(PathBuf, FileStatus)> =
            self.git.files.iter().map(|(path, status)| (path.clone(), *status)).collect();
        changes.sort_by(|a, b| a.0.cmp(&b.0));
        changes
    }

    /// How many files differ from the last commit.
    pub fn git_change_count(&self) -> usize {
        self.git.files.len()
    }

    /// How a file or folder differs from the last commit. A folder counts as
    /// modified if anything inside it has changed.
    pub fn git_status(&self, path: &Path) -> Option<FileStatus> {
        let folder = || self.changed_folders.contains(path).then_some(FileStatus::Modified);
        self.git.files.get(path).copied().or_else(folder)
    }

    pub fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    /// The folder's own name, for titles.
    pub fn name(&self) -> Option<String> {
        let name = self.root.as_ref()?.file_name()?;
        Some(name.to_string_lossy().into_owned())
    }

    pub fn tabs(&self) -> &[Entity<Editor>] {
        &self.tabs
    }

    pub fn active_index(&self) -> Option<usize> {
        (!self.tabs.is_empty()).then_some(self.active)
    }

    pub fn active_editor(&self) -> Option<&Entity<Editor>> {
        self.tabs.get(self.active)
    }

    /// Whether the tabs are shown in two panes.
    pub fn is_split(&self) -> bool {
        !self.beside.is_empty()
    }

    pub fn pane_of(&self, editor: &Entity<Editor>) -> Pane {
        if self.beside.contains(&editor.entity_id()) { Pane::Second } else { Pane::First }
    }

    /// The pane that has the keyboard.
    pub fn active_pane(&self) -> Pane {
        self.active_editor().map_or(Pane::First, |editor| self.pane_of(editor))
    }

    /// The places among all the tabs of those a pane shows, in order.
    pub fn pane_tabs(&self, pane: Pane) -> Vec<usize> {
        (0..self.tabs.len()).filter(|index| self.pane_of(&self.tabs[*index]) == pane).collect()
    }

    /// The tab on show in a pane.
    pub fn shown_in(&self, pane: Pane) -> Option<&Entity<Editor>> {
        if pane == self.active_pane() {
            return self.active_editor();
        }
        let resting = self.resting?;
        self.tabs.iter().find(|tab| tab.entity_id() == resting)
    }

    /// Brings the panes in line with the tabs after either has changed.
    fn settle_panes(&mut self) {
        let tabs = &self.tabs;
        self.beside.retain(|id| tabs.iter().any(|tab| tab.entity_id() == *id));
        // With nothing left in the first pane, the second is the first.
        if self.beside.len() == self.tabs.len() {
            self.beside.clear();
        }
        if self.beside.is_empty() {
            self.resting = None;
            return;
        }
        let other = self.active_pane().other();
        let rests = |id: &EntityId| self.tabs.iter().any(|tab| tab.entity_id() == *id && self.pane_of(tab) == other);
        if !self.resting.as_ref().is_some_and(rests) {
            let first = self.pane_tabs(other).first().map(|index| self.tabs[*index].entity_id());
            self.resting = first;
        }
    }

    /// The tab of the same pane nearest to the one at `index`: the next, or
    /// failing that the one before.
    fn neighbour_in_pane(&self, index: usize) -> Option<usize> {
        let pane = self.pane_of(self.tabs.get(index)?);
        let in_pane = |other: &usize| self.pane_of(&self.tabs[*other]) == pane;
        (index + 1..self.tabs.len()).find(in_pane).or_else(|| (0..index).rev().find(in_pane))
    }

    /// Moves the tab that has the keyboard to the other pane, which opens
    /// that pane if there is one pane only, and closes the one left behind
    /// if this was its last tab. The keyboard goes with the tab.
    pub fn move_to_other_pane(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.active_editor().cloned() else {
            return;
        };
        // What it leaves behind shows the tab next to it.
        let Some(neighbour) = self.neighbour_in_pane(self.active) else {
            if self.is_split() {
                self.join_panes(cx);
            }
            return;
        };
        self.resting = Some(self.tabs[neighbour].entity_id());
        if !self.beside.remove(&editor.entity_id()) {
            self.beside.insert(editor.entity_id());
        }
        self.settle_panes();
        cx.emit(ProjectEvent::ActiveChanged);
        self.changed(cx);
    }

    /// Puts a tab in `pane`, in front of the tab `before` or after the last
    /// tab there, and gives it the keyboard: what dropping a dragged tab
    /// does. A pane left with no tabs closes, and one that had none opens.
    pub fn move_tab(&mut self, editor: &Entity<Editor>, pane: Pane, before: Option<&Entity<Editor>>, cx: &mut Context<Self>) {
        let Some(from) = self.tabs.iter().position(|tab| tab == editor) else {
            return;
        };
        let came_from = self.pane_of(editor);
        // Dropped on itself, a tab stays where it is.
        if before == Some(editor) && came_from == pane {
            return self.activate(from, cx);
        }
        // The other pane goes on showing what it showed, or, if that was
        // this tab, the tab next to it.
        let shown = self.shown_in(pane.other()).filter(|shown| *shown != editor);
        let left_behind = (came_from != pane).then(|| self.neighbour_in_pane(from)).flatten();
        self.resting = shown.or(left_behind.map(|index| &self.tabs[index])).map(|tab| tab.entity_id());
        let moved = self.tabs.remove(from);
        let at = before
            .and_then(|before| self.tabs.iter().position(|tab| tab == before))
            .unwrap_or(self.tabs.len());
        self.tabs.insert(at, moved);
        match pane {
            Pane::First => self.beside.remove(&editor.entity_id()),
            Pane::Second => self.beside.insert(editor.entity_id()),
        };
        self.active = at;
        self.settle_panes();
        cx.emit(ProjectEvent::ActiveChanged);
        self.changed(cx);
    }

    /// Puts a tab in the second pane without giving it the keyboard, as it
    /// was when the window was last open.
    pub fn put_beside(&mut self, editor: &Entity<Editor>, cx: &mut Context<Self>) {
        self.beside.insert(editor.entity_id());
        self.settle_panes();
        self.changed(cx);
    }

    /// Gives the keyboard to the tab on show in the other pane.
    pub fn focus_other_pane(&mut self, cx: &mut Context<Self>) {
        let resting = self.resting.and_then(|resting| self.tabs.iter().position(|tab| tab.entity_id() == resting));
        if let Some(index) = resting {
            self.activate(index, cx);
        }
    }

    /// Makes one pane of the two, with every tab in it.
    pub fn join_panes(&mut self, cx: &mut Context<Self>) {
        if self.is_split() {
            self.beside.clear();
            self.settle_panes();
            cx.emit(ProjectEvent::ActiveChanged);
            self.changed(cx);
        }
    }

    pub fn files(&self) -> Arc<Vec<PathBuf>> {
        self.files.clone()
    }

    /// Makes `root` the open folder. Tabs are closed: the caller has already
    /// dealt with unsaved changes.
    pub fn set_root(&mut self, root: &Path, cx: &mut Context<Self>) -> io::Result<()> {
        let root = root.canonicalize()?;
        self.root = Some(root);
        self.tabs.clear();
        self.beside.clear();
        self.resting = None;
        self.active = 0;
        self.files = Arc::default();
        self.git = git::Snapshot::default();
        self.changed_folders.clear();
        // Watching starts first, from this moment, so that nothing changed
        // while the folder is listed is missed.
        self.watch(cx);
        self.reindex(cx);
        cx.emit(ProjectEvent::ActiveChanged);
        self.changed(cx);
        Ok(())
    }

    /// Catches up with the disk after something outside the editor may have
    /// changed files: open files without unsaved changes are read again, and
    /// the folder is listed again.
    pub fn files_changed(&mut self, cx: &mut Context<Self>) {
        crate::frame_log::count("on.files-changed");
        for editor in self.tabs.clone() {
            self.read_again(&editor, cx);
        }
        // A commit or a checkout moves what the files are compared against.
        for editor in &self.tabs {
            self.load_git_base(editor, cx);
        }
        self.reindex(cx);
        cx.emit(ProjectEvent::FilesChanged);
        self.changed(cx);
    }

    /// Lists the folder's files again, off the main thread.
    pub fn reindex(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        crate::startup_log::mark("folder listing");
        let read = cx.background_spawn(async move { (walk(&root), git::snapshot(&root)) });
        self.indexing = Some(cx.spawn(async move |this, cx| {
            let (files, git) = read.await;
            crate::startup_log::mark("folder listed");
            this.update(cx, |this, cx| {
                this.files = Arc::new(files);
                this.changed_folders = git
                    .files
                    .keys()
                    .flat_map(|path| path.ancestors().skip(1))
                    .map(Path::to_path_buf)
                    .collect();
                this.git = git;
                for editor in this.tabs.clone() {
                    this.mark_conflicts(&editor, cx);
                }
                this.indexing = None;
                this.changed(cx);
            })
            .ok();
        }));
    }

    /// Tells a tab whether git has its file as one a merge left conflicts in.
    fn mark_conflicts(&self, editor: &Entity<Editor>, cx: &mut Context<Self>) {
        let conflicted = editor.read(cx).buffer().path().is_some_and(|path| self.git.files.get(path) == Some(&FileStatus::Conflicted));
        editor.update(cx, |editor, cx| editor.set_conflicted(conflicted, cx));
    }

    /// Looks up what a tab's file was at the last commit, for its change marks.
    fn load_git_base(&self, editor: &Entity<Editor>, cx: &mut Context<Self>) {
        let Some(path) = editor.read(cx).buffer().path().map(Path::to_path_buf) else {
            return;
        };
        // Who changed which line is asked of git once for each commit the
        // file is seen at, not every time something changes on disk.
        let blamed_at = editor.read(cx).git_blame_head().map(str::to_string);
        let blame_wanted = Settings::get(cx).blame;
        let looked_up = cx.background_spawn(async move {
            let base = git::head_text(&path);
            let blame = match (blame_wanted, git::head(&path)) {
                (true, head) if head.is_some() && head == blamed_at => None,
                (true, Some(_)) => Some(git::blame(&path)),
                _ => Some(None),
            };
            (base, blame)
        });
        let editor = editor.downgrade();
        cx.spawn(async move |_, cx| {
            let (base, blame) = looked_up.await;
            editor
                .update(cx, |editor, cx| {
                    editor.set_git_base(base, cx);
                    if let Some(blame) = blame {
                        editor.set_git_blame(blame, cx);
                    }
                })
                .ok();
        })
        .detach();
    }

    /// Shows a file in a tab, opening it if it is not open yet.
    pub fn open(&mut self, path: &Path, cx: &mut Context<Self>) -> io::Result<Entity<Editor>> {
        // Resolve symlinks so that one file reached by two paths gets one tab.
        let path = path.canonicalize()?;
        if let Some(index) = self.tab_for_path(&path, cx) {
            self.activate(index, cx);
            return Ok(self.tabs[index].clone());
        }
        Ok(self.add(Buffer::open(&path)?, cx))
    }

    /// Like [`Self::open`], but a path that does not exist yet opens as an
    /// empty file that is created on its first save.
    pub fn open_or_create(
        &mut self,
        path: &Path,
        cx: &mut Context<Self>,
    ) -> io::Result<Entity<Editor>> {
        match self.open(path, cx) {
            Err(cause) if cause.kind() == io::ErrorKind::NotFound => {
                let path = std::path::absolute(path)?;
                Ok(match self.tab_for_path(&path, cx) {
                    Some(index) => {
                        self.activate(index, cx);
                        self.tabs[index].clone()
                    }
                    None => self.add(Buffer::new_file(&path), cx),
                })
            }
            result => result,
        }
    }

    /// Puts a buffer in a new tab and shows it. An untouched untitled tab is
    /// reused rather than left behind.
    pub fn add(&mut self, buffer: Buffer, cx: &mut Context<Self>) -> Entity<Editor> {
        let editor = cx.new(|cx| Editor::new(buffer, cx));
        // Whoever follows the project also follows the tab's text, cursor
        // and dirty state, and nothing else of it: a tab that only scrolls
        // or blinks its cursor draws itself and disturbs no one.
        cx.observe(&editor, |this, editor, cx| {
            let id = editor.entity_id();
            let editor = editor.read(cx);
            if this.shown.get(&id).is_some_and(|shown| shown.holds_for(editor)) {
                return;
            }
            let state = TabState::of(editor);
            this.shown.insert(id, state);
            cx.notify();
        })
        .detach();
        cx.subscribe(&editor, |_, _, event, cx| {
            if matches!(event, EditorEvent::Escaped) {
                cx.emit(ProjectEvent::Escaped);
            }
        })
        .detach();
        self.load_git_base(&editor, cx);
        self.mark_conflicts(&editor, cx);
        let is_blank = |editor: &Entity<Editor>| {
            let buffer = editor.read(cx).buffer();
            buffer.path().is_none() && buffer.len() == 0 && !buffer.is_dirty()
        };
        if self.tabs.len() == 1 && is_blank(&self.tabs[0]) {
            self.tabs[0] = editor.clone();
            self.active = 0;
        } else {
            // A new tab opens in the pane that has the keyboard.
            if self.active_pane() == Pane::Second {
                self.beside.insert(editor.entity_id());
            }
            self.tabs.push(editor.clone());
            self.active = self.tabs.len() - 1;
        }
        self.settle_panes();
        cx.emit(ProjectEvent::ActiveChanged);
        self.changed(cx);
        editor
    }

    pub fn activate(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.tabs.len() && index != self.active {
            // A pane the keyboard leaves goes on showing the tab it had.
            if self.pane_of(&self.tabs[index]) != self.active_pane() {
                self.resting = self.active_editor().map(|editor| editor.entity_id());
            }
            self.active = index;
            self.settle_panes();
            cx.emit(ProjectEvent::ActiveChanged);
            self.changed(cx);
        }
    }

    /// Shows the tab `step` places to the right in the pane that has the
    /// keyboard, wrapping around.
    pub fn activate_relative(&mut self, step: isize, cx: &mut Context<Self>) {
        let tabs = self.pane_tabs(self.active_pane());
        let count = tabs.len() as isize;
        if let (true, Some(place)) = (count > 1, tabs.iter().position(|index| *index == self.active)) {
            let place = (place as isize + step).rem_euclid(count);
            self.activate(tabs[place as usize], cx);
        }
    }

    /// Closes a tab, discarding whatever is unsaved in it.
    pub fn close(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        if index == self.active {
            // The keyboard goes to the tab next to it in its pane, or, if
            // that was the pane's last tab, to the other pane.
            let resting = self.resting.and_then(|resting| self.tabs.iter().position(|tab| tab.entity_id() == resting));
            let next = self.neighbour_in_pane(index).or(resting);
            self.tabs.remove(index);
            self.active = match next {
                Some(next) if next > index => next - 1,
                Some(next) => next,
                None => 0,
            };
        } else {
            self.tabs.remove(index);
            if index < self.active {
                self.active -= 1;
            }
        }
        self.settle_panes();
        cx.emit(ProjectEvent::ActiveChanged);
        self.changed(cx);
    }

    pub fn tab_for_path(&self, path: &Path, cx: &App) -> Option<usize> {
        self.tabs
            .iter()
            .position(|editor| editor.read(cx).buffer().path() == Some(path))
    }

    /// Indices of the tabs with unsaved changes.
    pub fn unsaved_tabs(&self, cx: &App) -> Vec<usize> {
        (0..self.tabs.len())
            .filter(|index| self.tabs[*index].read(cx).buffer().is_dirty())
            .collect()
    }

    /// The current text of the open files whose changes are not on disk yet,
    /// by path relative to the open folder. A search uses these in place of
    /// the stale files.
    pub fn unsaved_texts(&self, cx: &App) -> std::collections::HashMap<PathBuf, String> {
        let Some(root) = &self.root else {
            return Default::default();
        };
        self.tabs
            .iter()
            .filter_map(|editor| {
                let buffer = editor.read(cx).buffer();
                let path = buffer.path()?.strip_prefix(root).ok()?;
                buffer.is_dirty().then(|| (path.to_path_buf(), buffer.text()))
            })
            .collect()
    }

    /// A path as it is shown to the user and to the model: relative to the
    /// open folder when it is inside it.
    pub fn display_path(&self, path: &Path) -> String {
        let relative = self
            .root
            .as_ref()
            .and_then(|root| path.strip_prefix(root).ok());
        relative.unwrap_or(path).display().to_string()
    }

    /// The absolute path for a path given relative to the open folder. Paths
    /// that would leave the folder are refused; the error is worded for the
    /// model, which is who gets paths wrong.
    pub fn resolve(&self, path: &str) -> Result<PathBuf, String> {
        let Some(root) = &self.root else {
            return Err("No folder is open, so there are no project files.".into());
        };
        let given = Path::new(path.trim());
        let relative = given.strip_prefix(root).unwrap_or(given);
        let mut resolved = root.clone();
        for component in relative.components() {
            match component {
                Component::Normal(part) => resolved.push(part),
                Component::CurDir => {}
                _ => {
                    return Err(format!(
                        "{path} is outside the project. Give paths relative to the project root."
                    ));
                }
            }
        }
        if resolved == *root {
            return Err("The path is empty. Give a file path relative to the project root.".into());
        }
        Ok(resolved)
    }
}

impl EventEmitter<ProjectEvent> for Project {}

/// The files under `root`, relative to it and sorted. Honors `.gitignore`
/// and skips the `.git` folder itself.
///
/// Folders are read on several threads at once. Each thread keeps what it
/// finds to itself, and the lists are put together and sorted once at the
/// end, the sorting on all cores. Reading a folder of 100,000 files this
/// way took 50-55 ms where reading one folder at a time took 120-130.
///
/// The lists are made to hold a few thousand files each and handed over
/// when full, rather than grown, and the paths are moved into the one list
/// at the end, not copied. The allocator keeps what is freed to use again,
/// and the system counts it against the editor all the while: with 100,000
/// files, of which the list keeps 4 MB, growing a list a thread and copying
/// them had the system count 12-13 MB, this way 10.
pub(crate) fn walk(root: &Path) -> Vec<PathBuf> {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use ignore::{DirEntry, ParallelVisitor, ParallelVisitorBuilder, WalkState};
    use rayon::slice::ParallelSliceMut;

    /// More threads than this read the folders no faster on macOS, and
    /// twelve were slower than six: they wait on each other in the file
    /// system rather than work.
    const THREADS: usize = 6;
    /// How many files a thread finds before it adds them to the count all
    /// the threads share, which is too busy a place to visit for each.
    const COUNTED_TOGETHER: usize = 256;
    /// How many files a thread hands over at once.
    const HANDED_OVER: usize = 4096;

    /// What the threads found, and how many files that is so far.
    struct Found<'a> {
        root: &'a Path,
        lists: Mutex<Vec<Vec<PathBuf>>>,
        count: AtomicUsize,
    }
    /// One thread's share of the walk.
    struct Visitor<'a> {
        found: &'a Found<'a>,
        files: Vec<PathBuf>,
        /// Files found since the count of all of them was last told.
        uncounted: usize,
    }
    impl<'a> ParallelVisitorBuilder<'a> for &'a Found<'a> {
        fn build(&mut self) -> Box<dyn ParallelVisitor + 'a> {
            Box::new(Visitor { found: self, files: Vec::new(), uncounted: 0 })
        }
    }
    impl ParallelVisitor for Visitor<'_> {
        fn visit(&mut self, entry: Result<DirEntry, ignore::Error>) -> WalkState {
            let Ok(entry) = entry else {
                return WalkState::Continue;
            };
            if !entry.file_type().is_some_and(|kind| kind.is_file()) {
                return WalkState::Continue;
            }
            if let Ok(relative) = entry.path().strip_prefix(self.found.root) {
                if self.files.capacity() == 0 {
                    self.files.reserve_exact(HANDED_OVER);
                }
                self.files.push(relative.to_path_buf());
                if self.files.len() == HANDED_OVER {
                    self.hand_over();
                }
            }
            // Which files of a folder with more than that are kept depends
            // on the order its folders happen to be read in, as it did
            // when they were read one at a time: such a folder is not worth
            // reading in full to make the choice the same every time.
            // The count is shared by all the threads, so it is told in
            // batches rather than with every file.
            self.uncounted += 1;
            if self.uncounted == COUNTED_TOGETHER {
                self.uncounted = 0;
                if self.found.count.fetch_add(COUNTED_TOGETHER, Ordering::Relaxed) + COUNTED_TOGETHER >= MAX_INDEXED_FILES {
                    return WalkState::Quit;
                }
            }
            WalkState::Continue
        }
    }
    impl Visitor<'_> {
        fn hand_over(&mut self) {
            let files = std::mem::take(&mut self.files);
            if !files.is_empty() {
                self.found.lists.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).push(files);
            }
        }
    }
    impl Drop for Visitor<'_> {
        fn drop(&mut self) {
            self.hand_over();
        }
    }

    let found = Found { root, lists: Mutex::new(Vec::new()), count: AtomicUsize::new(0) };
    ignore::WalkBuilder::new(root)
        .hidden(false)
        .require_git(false)
        .filter_entry(|entry| entry.file_name() != ".git")
        .threads(THREADS.min(std::thread::available_parallelism().map_or(1, |cores| cores.get())))
        .build_parallel()
        .visit(&mut &found);
    let lists = found.lists.into_inner().unwrap_or_else(|poisoned| poisoned.into_inner());
    let total = lists.iter().map(Vec::len).sum::<usize>().min(MAX_INDEXED_FILES);
    let mut files = Vec::with_capacity(total);
    for list in lists {
        let room = total - files.len();
        files.extend(list.into_iter().take(room));
    }
    files.par_sort_unstable_by(|a, b| compare_paths(a, b));
    files
}

/// The order of `Path`'s own comparison, found faster. `Path` compares
/// component by component, which costs it a parse of both paths every
/// time. For paths as the walk gives them, relative and with one slash
/// between names, that is the order of their bytes with the slash put
/// before every other byte, as the end of a name comes before any more of
/// it. No two paths are equal, so sorting without keeping the order of
/// equals changes nothing.
pub(crate) fn compare_paths(a: &Path, b: &Path) -> std::cmp::Ordering {
    let (a, b) = (a.as_os_str().as_encoded_bytes(), b.as_os_str().as_encoded_bytes());
    let same = a.iter().zip(b).take_while(|(a, b)| a == b).count();
    let rank = |byte: Option<&u8>| byte.map(|byte| if *byte == b'/' { 0 } else { u16::from(*byte) + 1 });
    rank(a.get(same)).cmp(&rank(b.get(same)))
}

#[cfg(test)]
pub mod testing {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A folder of files under the system's temporary directory, removed
    /// when the value is dropped.
    pub struct TempProject {
        pub root: PathBuf,
    }

    impl TempProject {
        /// Creates the folder with `files`, given as relative path and content.
        pub fn new(files: &[(&str, &str)]) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let name = format!(
                "geckon-project-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            );
            let root = std::env::temp_dir().join(name);
            fs::create_dir_all(&root).unwrap();
            let project = Self {
                root: root.canonicalize().unwrap(),
            };
            for (path, content) in files {
                project.write(path, content);
            }
            project
        }

        pub fn write(&self, path: &str, content: &str) {
            let path = self.root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }

        pub fn path(&self, path: &str) -> PathBuf {
            self.root.join(path)
        }

        pub fn read(&self, path: &str) -> String {
            fs::read_to_string(self.root.join(path)).unwrap()
        }
    }

    impl Drop for TempProject {
        fn drop(&mut self) {
            fs::remove_dir_all(Path::new(&self.root)).ok();
        }
    }

    /// Numbers random enough for a test, and the same ones for the same
    /// seed, so that a failure can be run again (xorshift64*).
    pub struct Random(u64);

    impl Random {
        pub fn new(seed: u64) -> Self {
            // Never zero, which would give zeros for ever.
            Self((seed ^ 0x9e37_79b9_7f4a_7c15) | 1)
        }

        pub fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.0 = x;
            x.wrapping_mul(0x2545_f491_4f6c_dd1d)
        }

        /// A number from 0 up to, not including, `count`, which is not 0.
        pub fn below(&mut self, count: usize) -> usize {
            (self.next() % count as u64) as usize
        }

        /// True once in `times`, on average.
        pub fn one_in(&mut self, times: usize) -> bool {
            self.below(times) == 0
        }

        pub fn pick<'a, T>(&mut self, items: &'a [T]) -> Option<&'a T> {
            (!items.is_empty()).then(|| &items[self.below(items.len())])
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use gpui::TestAppContext;

    use super::testing::TempProject;
    use super::*;

    fn paths(project: &Entity<Project>, cx: &mut TestAppContext) -> Vec<String> {
        project.read_with(cx, |project, _| {
            let files = project.files();
            files.iter().map(|path| path.display().to_string()).collect()
        })
    }

    #[gpui::test]
    fn a_folder_is_indexed_without_what_git_ignores(cx: &mut TestAppContext) {
        let folder = TempProject::new(&[
            ("src/main.rs", "fn main() {}"),
            ("README.md", "# hi"),
            (".gitignore", "target/\n*.log\n"),
            ("target/debug/app", "binary"),
            ("build.log", "noise"),
            (".git/config", "[core]"),
        ]);
        let project = cx.new(|_| Project::new());
        project.update(cx, |project, cx| project.set_root(&folder.root, cx).unwrap());
        assert_eq!(paths(&project, cx), Vec::<String>::new());
        cx.run_until_parked();
        assert_eq!(paths(&project, cx), [".gitignore", "README.md", "src/main.rs"]);
    }

    /// The files as the walk found them when it read one folder at a time.
    fn walked_one_folder_at_a_time(root: &Path) -> Vec<PathBuf> {
        let walker = ignore::WalkBuilder::new(root)
            .hidden(false)
            .require_git(false)
            .filter_entry(|entry| entry.file_name() != ".git")
            .build();
        let mut files: Vec<PathBuf> = walker
            .flatten()
            .filter(|entry| entry.file_type().is_some_and(|kind| kind.is_file()))
            .filter_map(|entry| Some(entry.path().strip_prefix(root).ok()?.to_path_buf()))
            .collect();
        files.sort();
        files
    }

    #[test]
    fn the_folder_is_listed_as_when_it_was_read_one_folder_at_a_time() {
        let mut files = vec![
            (".gitignore", "*.log\n/build/\n!keep.log\nnested/**/secret*\n"),
            (".ignore", "skipped_by_dot_ignore/\n"),
            (".hidden/settings.json", "{}"),
            (".git/HEAD", "ref: refs/heads/main\n"),
            ("build/out.o", ""),
            ("src/build/kept.rs", ""),
            ("noise.log", ""),
            ("keep.log", ""),
            ("skipped_by_dot_ignore/a.txt", ""),
            ("nested/a/b/secret.txt", ""),
            ("nested/a/b/public.txt", ""),
            ("nested/.gitignore", "*.tmp\n"),
            ("nested/x.tmp", ""),
            ("nested/deeper/y.tmp", ""),
            ("nested/deeper/y.txt", ""),
            ("Zeta.md", ""),
            ("été/ça.txt", ""),
        ];
        // Names that sort differently by bytes than by parts of a path:
        // '-' and '.' come before '/', but "a" comes before "a-b".
        let crowded: Vec<String> = (0..3_000)
            .map(|index| match index % 5 {
                0 => format!("a/f{index}"),
                1 => format!("a-b/f{index}"),
                2 => format!("a.b/f{index}"),
                3 => format!("a/b-{}/f{index}", index % 17),
                _ => format!("a/b/{}/f{index}.rs", index % 31),
            })
            .collect();
        files.extend(crowded.iter().map(|path| (path.as_str(), "")));
        let folder = TempProject::new(&files);

        let listed = walk(&folder.root);
        assert_eq!(listed, walked_one_folder_at_a_time(&folder.root));
        let shown: Vec<String> = listed.iter().take(4).map(|path| path.display().to_string()).collect();
        assert_eq!(shown, [".gitignore", ".hidden/settings.json", ".ignore", "Zeta.md"]);
        for gone in ["noise.log", "build/out.o", "nested/a/b/secret.txt", "nested/x.tmp", "skipped_by_dot_ignore/a.txt", ".git/HEAD"] {
            assert!(!listed.contains(&PathBuf::from(gone)), "{gone} is listed");
        }
        for kept in ["keep.log", "src/build/kept.rs", "nested/deeper/y.txt", "été/ça.txt"] {
            assert!(listed.contains(&PathBuf::from(kept)), "{kept} is not listed");
        }
    }

    #[gpui::test]
    fn a_tab_that_only_draws_itself_again_disturbs_no_one(cx: &mut TestAppContext) {
        let folder = TempProject::new(&[("a.rs", "one\ntwo\n")]);
        let project = cx.new(|_| Project::new());
        let editor = project.update(cx, |project, cx| project.open(&folder.path("a.rs"), cx).unwrap());
        let heard = Rc::new(Cell::new(0));
        let _listening = cx.update(|cx| {
            let heard = heard.clone();
            cx.observe(&project, move |_, _| heard.set(heard.get() + 1))
        });
        cx.run_until_parked();
        let revision = project.read_with(cx, |project, _| project.revision());

        // Scrolling, a blinking cursor, a hint: the tab asks to be drawn
        // again, and nothing of what others show of it has changed.
        heard.set(0);
        editor.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        assert_eq!(heard.get(), 0);

        // The cursor moves: the line and column are shown elsewhere.
        editor.update(cx, |editor, cx| editor.go_to(2, 1, cx));
        cx.run_until_parked();
        assert_eq!(heard.get(), 1);

        // Text is typed: language servers and the search follow it.
        editor.update(cx, |editor, cx| editor.replace(0..0, "zero ", cx));
        cx.run_until_parked();
        assert_eq!(heard.get(), 2);
        // None of this is a change to the folder or the set of tabs.
        project.read_with(cx, |project, _| assert_eq!(project.revision(), revision));

        // Another tab is.
        project.update(cx, |project, cx| project.add(Buffer::new(), cx));
        cx.run_until_parked();
        project.read_with(cx, |project, _| assert!(project.revision() > revision));
    }

    #[gpui::test]
    fn a_file_gets_one_tab_however_often_it_is_opened(cx: &mut TestAppContext) {
        let folder = TempProject::new(&[("a.rs", "a"), ("b.rs", "b")]);
        let project = cx.new(|_| Project::new());
        project.update(cx, |project, cx| {
            // The blank tab a window starts with is taken over by the first file.
            project.add(Buffer::new(), cx);
            project.open(&folder.path("a.rs"), cx).unwrap();
            assert_eq!(project.tabs().len(), 1);
            project.open(&folder.path("b.rs"), cx).unwrap();
            project.open(&folder.path("./a.rs"), cx).unwrap();
            assert_eq!(project.tabs().len(), 2);
            assert_eq!(project.active_index(), Some(0));
            assert!(project.open(&folder.path("missing.rs"), cx).is_err());

            // A file that does not exist yet opens empty, once.
            project.open_or_create(&folder.path("new.rs"), cx).unwrap();
            project.open_or_create(&folder.path("new.rs"), cx).unwrap();
            assert_eq!(project.tabs().len(), 3);
            assert_eq!(project.active_index(), Some(2));
        });
    }

    #[gpui::test]
    fn files_rewritten_on_disk_are_read_again_unless_changed_here(cx: &mut TestAppContext) {
        let folder = TempProject::new(&[("a.rs", "one\ntwo\n"), ("b.rs", "b")]);
        let project = cx.new(|_| Project::new());
        let (a, b) = project.update(cx, |project, cx| {
            let a = project.open(&folder.path("a.rs"), cx).unwrap();
            let b = project.open(&folder.path("b.rs"), cx).unwrap();
            (a, b)
        });
        a.update(cx, |editor, cx| editor.go_to(2, 2, cx));
        b.update(cx, |editor, cx| editor.replace(0..0, "mine ", cx));
        folder.write("a.rs", "zero\none\ntwo\n");
        folder.write("b.rs", "theirs");

        project.update(cx, |project, cx| project.files_changed(cx));
        a.read_with(cx, |editor, _| {
            assert_eq!(editor.text(), "zero\none\ntwo\n");
            // The cursor keeps its line and column.
            assert_eq!(editor.cursor_line_and_column(), (2, 2));
            assert!(!editor.buffer().is_dirty());
        });
        b.read_with(cx, |editor, _| assert_eq!(editor.text(), "mine b"));
    }

    #[gpui::test]
    fn a_repository_shows_its_branch_and_what_has_changed(cx: &mut TestAppContext) {
        use crate::git::LineChange;
        let folder = TempProject::new(&[("src/a.rs", "one\ntwo\n"), ("src/b.rs", "b\n")]);
        crate::git::testing::init_repo(&folder);
        folder.write("src/b.rs", "changed\n");
        let project = cx.new(|_| Project::new());
        let editor = project.update(cx, |project, cx| {
            project.set_root(&folder.root, cx).unwrap();
            project.open(&folder.path("src/a.rs"), cx).unwrap()
        });
        cx.run_until_parked();
        project.read_with(cx, |project, _| {
            assert_eq!(project.branch(), Some("trunk"));
            assert_eq!(project.git_status(&folder.path("src/a.rs")), None);
            assert_eq!(project.git_status(&folder.path("src/b.rs")), Some(FileStatus::Modified));
            // A folder is marked when something inside it has changed.
            assert_eq!(project.git_status(&folder.path("src")), Some(FileStatus::Modified));
        });

        // The file is compared with its committed text as it is edited.
        editor.update(cx, |editor, cx| {
            assert_eq!(editor.line_changes(), []);
            editor.replace(0..3, "ONE", cx);
            let end = editor.buffer().len();
            editor.replace(end..end, "three\n", cx);
            assert_eq!(
                editor.line_changes(),
                [(0, LineChange::Modified), (2, LineChange::Added)]
            );

            // A change can be looked at and put back, one at a time.
            editor.go_to(1, 2, cx);
            editor.peek_change(cx);
            assert!(editor.has_hover());
            editor.go_to_change(true, cx);
            assert_eq!(editor.cursor_line_and_column(), (3, 1));
            editor.revert_change(cx);
            assert_eq!(editor.text(), "ONE\ntwo\n");
            editor.go_to_change(true, cx);
            assert_eq!(editor.cursor_line_and_column(), (1, 1));
            editor.revert_change(cx);
            assert_eq!(editor.text(), "one\ntwo\n");
            assert_eq!(editor.line_changes(), []);
            // Removed lines come back too.
            editor.replace(4..8, "", cx);
            assert_eq!(editor.line_changes(), [(0, LineChange::RemovedAbove)]);
            editor.go_to(1, 1, cx);
            editor.revert_change(cx);
            assert_eq!(editor.text(), "one\ntwo\n");
        });
    }

    #[gpui::test]
    fn the_line_of_the_cursor_is_traced_to_its_commit(cx: &mut TestAppContext) {
        let folder = TempProject::new(&[("a.rs", "one\ntwo\nthree\n")]);
        crate::git::testing::init_repo(&folder);
        crate::git::testing::set_author(&folder);
        let project = cx.new(|_| Project::new());
        let editor = project.update(cx, |project, cx| {
            project.set_root(&folder.root, cx).unwrap();
            project.open(&folder.path("a.rs"), cx).unwrap()
        });
        cx.run_until_parked();
        let summary_at = |line: usize, cx: &mut TestAppContext| {
            editor.update(cx, |editor, cx| {
                editor.go_to(line, 1, cx);
                editor.blame_at_cursor().map(|commit| commit.summary)
            })
        };
        assert_eq!(summary_at(2, cx).as_deref(), Some("first"));

        // Lines keep their commit as others are put in above them; a line
        // changed since the commit has none yet.
        editor.update(cx, |editor, cx| {
            editor.replace(0..0, "zero\n", cx);
            let two = editor.text().find("two").unwrap();
            editor.replace(two..two + 3, "TWO", cx);
        });
        let found: Vec<Option<String>> = (1..=4).map(|line| summary_at(line, cx)).collect();
        assert_eq!(found, [None, Some("first".to_string()), None, Some("first".to_string())]);

        // After a commit the history is looked up afresh, and whoever shows
        // it hears of it.
        let heard = cx.new(|_| 0usize);
        let _watch = heard.update(cx, |_, cx| cx.observe(&project, |heard: &mut usize, _, _| *heard += 1));
        editor.update(cx, |editor, cx| editor.save(cx)).unwrap();
        crate::git::commit_all(&folder.root, "second").unwrap();
        project.update(cx, |project, cx| project.files_changed(cx));
        cx.run_until_parked();
        let found: Vec<Option<String>> = (1..=4).map(|line| summary_at(line, cx)).collect();
        assert_eq!(found, ["second", "first", "second", "first"].map(|summary| Some(summary.to_string())));
        assert!(heard.read_with(cx, |heard, _| *heard) > 0);

        // A file git was never given has no history, nor has one without a file.
        folder.write("new.rs", "fresh\n");
        let (fresh, untitled) = project.update(cx, |project, cx| {
            (project.open(&folder.path("new.rs"), cx).unwrap(), project.add(Buffer::from_text("x"), cx))
        });
        cx.run_until_parked();
        for editor in [fresh, untitled] {
            assert_eq!(editor.update(cx, |editor, _| editor.blame_at_cursor()), None);
        }

        // The history is not looked up for those who do not want it shown.
        cx.update(|cx| cx.set_global(Settings { blame: false, ..Settings::default() }));
        project.update(cx, |project, cx| project.files_changed(cx));
        cx.run_until_parked();
        assert_eq!(summary_at(2, cx), None);
    }

    #[gpui::test]
    fn tabs_are_kept_in_two_panes_each_showing_one(cx: &mut TestAppContext) {
        let project = cx.new(|_| Project::new());
        let open = |text: &str, cx: &mut TestAppContext| {
            project.update(cx, |project, cx| project.add(Buffer::from_text(text), cx));
        };
        // The tabs of each pane, the one on show in brackets, and the one
        // that has the keyboard.
        let panes = |cx: &mut TestAppContext| -> String {
            project.read_with(cx, |project, cx| {
                let pane = |pane: Pane| -> String {
                    let shown = project.shown_in(pane);
                    let tabs = project.pane_tabs(pane).into_iter().map(|index| {
                        let tab = &project.tabs()[index];
                        let text = tab.read(cx).text();
                        if shown == Some(tab) { format!("[{text}]") } else { text }
                    });
                    tabs.collect::<Vec<_>>().join(" ")
                };
                let active = project.active_editor().map(|editor| editor.read(cx).text()).unwrap_or_default();
                assert_eq!(project.is_split(), !project.pane_tabs(Pane::Second).is_empty());
                format!("{} | {} | {active}", pane(Pane::First), pane(Pane::Second))
            })
        };
        for text in ["a", "b", "c", "d"] {
            open(text, cx);
        }
        assert_eq!(panes(cx), "a b c [d] |  | d");

        // A tab is put where it is dropped: in front of another, at the end,
        // or in the other pane, which that opens and, emptied, shuts.
        let drop = |tab: &str, pane: Pane, before: Option<&str>, cx: &mut TestAppContext| {
            project.update(cx, |project, cx| {
                let find = |text: &str| project.tabs().iter().find(|tab| tab.read(cx).text() == text).cloned().unwrap();
                let (tab, before) = (find(tab), before.map(find));
                project.move_tab(&tab, pane, before.as_ref(), cx);
            });
        };
        drop("d", Pane::First, Some("a"), cx);
        assert_eq!(panes(cx), "[d] a b c |  | d");
        drop("a", Pane::First, None, cx);
        assert_eq!(panes(cx), "d b c [a] |  | a");
        drop("b", Pane::First, Some("b"), cx);
        assert_eq!(panes(cx), "d [b] c a |  | b");
        drop("b", Pane::Second, None, cx);
        assert_eq!(panes(cx), "d [c] a | [b] | b");
        drop("d", Pane::Second, Some("b"), cx);
        assert_eq!(panes(cx), "[c] a | [d] b | d");
        // Moved within the pane without the keyboard, a tab takes it; the
        // pane it leaves goes on showing what it showed.
        drop("a", Pane::First, Some("c"), cx);
        assert_eq!(panes(cx), "[a] c | [d] b | a");
        drop("b", Pane::First, Some("c"), cx);
        assert_eq!(panes(cx), "a [b] c | [d] | b");
        drop("d", Pane::First, None, cx);
        assert_eq!(panes(cx), "a b c [d] |  | d");
        // Back in the order the rest of this goes by.
        drop("c", Pane::First, Some("a"), cx);
        drop("b", Pane::First, Some("c"), cx);
        drop("a", Pane::First, Some("b"), cx);
        drop("d", Pane::First, None, cx);
        assert_eq!(panes(cx), "a b c [d] |  | d");

        // A tab moved beside takes the keyboard along; the pane it leaves
        // shows the tab that was next to it.
        project.update(cx, |project, cx| project.move_to_other_pane(cx));
        assert_eq!(panes(cx), "a b [c] | [d] | d");
        // A new tab opens where the keyboard is, and the tabs are gone
        // through pane by pane.
        open("e", cx);
        assert_eq!(panes(cx), "a b [c] | d [e] | e");
        project.update(cx, |project, cx| project.activate_relative(1, cx));
        assert_eq!(panes(cx), "a b [c] | [d] e | d");
        project.update(cx, |project, cx| project.activate_relative(-1, cx));
        assert_eq!(panes(cx), "a b [c] | d [e] | e");

        // The other pane gets the keyboard for the tab it shows, and this
        // one goes on showing its own.
        project.update(cx, |project, cx| project.focus_other_pane(cx));
        assert_eq!(panes(cx), "a b [c] | d [e] | c");
        project.update(cx, |project, cx| project.activate(0, cx));
        assert_eq!(panes(cx), "[a] b c | d [e] | a");
        project.update(cx, |project, cx| project.activate(3, cx));
        assert_eq!(panes(cx), "[a] b c | [d] e | d");
        project.update(cx, |project, cx| project.focus_other_pane(cx));
        project.update(cx, |project, cx| project.move_to_other_pane(cx));
        assert_eq!(panes(cx), "[b] c | [a] d e | a");

        // Closing a tab shows its neighbour in the pane; closing one that
        // is not on show changes nothing else.
        project.update(cx, |project, cx| project.close(0, cx));
        assert_eq!(panes(cx), "[b] c | [d] e | d");
        project.update(cx, |project, cx| project.close(1, cx));
        assert_eq!(panes(cx), "[b] | [d] e | d");
        project.update(cx, |project, cx| project.close(0, cx));
        assert_eq!(panes(cx), "[d] e |  | d");

        // The last tab of a pane closes the pane with it, whichever it is.
        project.update(cx, |project, cx| project.move_to_other_pane(cx));
        assert_eq!(panes(cx), "[e] | [d] | d");
        project.update(cx, |project, cx| project.close(0, cx));
        assert_eq!(panes(cx), "[e] |  | e");
        // One tab cannot be in two panes.
        project.update(cx, |project, cx| project.move_to_other_pane(cx));
        assert_eq!(panes(cx), "[e] |  | e");

        // The panes can be made one again, and a tab moved back does the same.
        open("f", cx);
        open("g", cx);
        project.update(cx, |project, cx| project.move_to_other_pane(cx));
        assert_eq!(panes(cx), "e [f] | [g] | g");
        project.update(cx, |project, cx| project.move_to_other_pane(cx));
        assert_eq!(panes(cx), "e f [g] |  | g");
        project.update(cx, |project, cx| {
            project.move_to_other_pane(cx);
            project.join_panes(cx);
        });
        assert_eq!(panes(cx), "e f [g] |  | g");
    }

    #[gpui::test]
    fn closing_a_tab_shows_its_neighbour(cx: &mut TestAppContext) {
        let folder = TempProject::new(&[("a", ""), ("b", ""), ("c", "")]);
        let project = cx.new(|_| Project::new());
        project.update(cx, |project, cx| {
            for name in ["a", "b", "c"] {
                project.open(&folder.path(name), cx).unwrap();
            }
            let active = |project: &Project, cx: &App| {
                let editor = project.active_editor()?.read(cx);
                Some(project_file_name(editor.buffer().path()?))
            };
            fn project_file_name(path: &Path) -> String {
                path.file_name().unwrap().to_string_lossy().into_owned()
            }
            assert_eq!(active(project, cx).as_deref(), Some("c"));
            // Closing the last tab moves left; closing one before it keeps it.
            project.close(2, cx);
            assert_eq!(active(project, cx).as_deref(), Some("b"));
            project.close(0, cx);
            assert_eq!(active(project, cx).as_deref(), Some("b"));
            project.activate_relative(1, cx);
            assert_eq!(active(project, cx).as_deref(), Some("b"));
            project.close(0, cx);
            assert_eq!(project.active_index(), None);
            assert!(project.active_editor().is_none());
        });
    }

    #[gpui::test]
    fn paths_from_the_model_stay_inside_the_folder(cx: &mut TestAppContext) {
        let folder = TempProject::new(&[("src/a.rs", "")]);
        let project = cx.new(|_| Project::new());
        project.update(cx, |project, cx| {
            assert!(project.resolve("src/a.rs").is_err());
            project.set_root(&folder.root, cx).unwrap();
            assert_eq!(project.resolve("src/a.rs"), Ok(folder.path("src/a.rs")));
            assert_eq!(project.resolve("./src/new.rs"), Ok(folder.path("src/new.rs")));
            // An absolute path into the folder is taken as meant.
            let absolute = folder.path("src/a.rs").display().to_string();
            assert_eq!(project.resolve(&absolute), Ok(folder.path("src/a.rs")));
            assert!(project.resolve("../secret").is_err());
            assert!(project.resolve("src/../../secret").is_err());
            assert!(project.resolve("/etc/passwd").is_err());
            assert!(project.resolve("").is_err());
            assert_eq!(project.display_path(&folder.path("src/a.rs")), "src/a.rs");
            assert_eq!(project.display_path(Path::new("/etc/hosts")), "/etc/hosts");
        });
    }
}
