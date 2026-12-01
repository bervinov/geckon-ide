//! The open folder and the files open in tabs.
//!
//! `Project` is a model with no view of its own. The workspace draws it, and
//! the file tree, the pickers and the AI panel all go through it to open and
//! find files, so there is one answer to "which files are open".

use std::collections::HashSet;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use gpui::{App, Context, Entity, EventEmitter, Task, prelude::*};

use crate::buffer::Buffer;
use crate::editor::{Editor, EditorEvent};
use crate::git::{self, FileStatus};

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
}

pub struct Project {
    /// The open folder, as an absolute path with symlinks resolved.
    root: Option<PathBuf>,
    tabs: Vec<Entity<Editor>>,
    /// Index of the tab on screen; meaningless while there are no tabs.
    active: usize,
    /// The files under `root`, relative to it and sorted, minus what
    /// `.gitignore` excludes. Empty until the first indexing run ends.
    files: Arc<Vec<PathBuf>>,
    indexing: Option<Task<()>>,
    /// What git says about the folder, as of the last indexing run.
    git: git::Snapshot,
    /// The folders that have changed files somewhere inside them.
    changed_folders: HashSet<PathBuf>,
}

impl Project {
    pub fn new() -> Self {
        Self {
            root: None,
            tabs: Vec::new(),
            active: 0,
            files: Arc::default(),
            indexing: None,
            git: git::Snapshot::default(),
            changed_folders: HashSet::new(),
        }
    }

    /// The git branch the folder is on, if it is a repository.
    pub fn branch(&self) -> Option<&str> {
        self.git.branch.as_deref()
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

    pub fn files(&self) -> Arc<Vec<PathBuf>> {
        self.files.clone()
    }

    /// Makes `root` the open folder. Tabs are closed: the caller has already
    /// dealt with unsaved changes.
    pub fn set_root(&mut self, root: &Path, cx: &mut Context<Self>) -> io::Result<()> {
        let root = root.canonicalize()?;
        self.root = Some(root);
        self.tabs.clear();
        self.active = 0;
        self.files = Arc::default();
        self.git = git::Snapshot::default();
        self.changed_folders.clear();
        self.reindex(cx);
        cx.emit(ProjectEvent::ActiveChanged);
        cx.notify();
        Ok(())
    }

    /// Catches up with the disk after something outside the editor may have
    /// changed files: open files without unsaved changes are read again, and
    /// the folder is listed again.
    pub fn files_changed(&mut self, cx: &mut Context<Self>) {
        for editor in &self.tabs {
            let buffer = editor.read(cx).buffer();
            let Some(path) = buffer.path().map(Path::to_path_buf) else {
                continue;
            };
            // Unsaved work is never overwritten by what is on disk.
            if buffer.is_dirty() {
                continue;
            }
            let Ok(on_disk) = std::fs::read_to_string(&path) else {
                continue;
            };
            if on_disk != buffer.text() {
                if let Ok(fresh) = Buffer::open(&path) {
                    editor.update(cx, |editor, cx| editor.reload(fresh, cx));
                }
            }
        }
        // A commit or a checkout moves what the files are compared against.
        for editor in &self.tabs {
            self.load_git_base(editor, cx);
        }
        self.reindex(cx);
        cx.emit(ProjectEvent::FilesChanged);
        cx.notify();
    }

    /// Lists the folder's files again, off the main thread.
    pub fn reindex(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        let read = cx.background_spawn(async move { (walk(&root), git::snapshot(&root)) });
        self.indexing = Some(cx.spawn(async move |this, cx| {
            let (files, git) = read.await;
            this.update(cx, |this, cx| {
                this.files = Arc::new(files);
                this.changed_folders = git
                    .files
                    .keys()
                    .flat_map(|path| path.ancestors().skip(1))
                    .map(Path::to_path_buf)
                    .collect();
                this.git = git;
                this.indexing = None;
                cx.notify();
            })
            .ok();
        }));
    }

    /// Looks up what a tab's file was at the last commit, for its change marks.
    fn load_git_base(&self, editor: &Entity<Editor>, cx: &mut Context<Self>) {
        let Some(path) = editor.read(cx).buffer().path().map(Path::to_path_buf) else {
            return;
        };
        let base = cx.background_spawn(async move { git::head_text(&path) });
        let editor = editor.downgrade();
        cx.spawn(async move |_, cx| {
            let base = base.await;
            editor
                .update(cx, |editor, cx| editor.set_git_base(base, cx))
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
        // Whoever draws the project also shows the tab's cursor and dirty state.
        cx.observe(&editor, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&editor, |_, _, event, cx| {
            if matches!(event, EditorEvent::Escaped) {
                cx.emit(ProjectEvent::Escaped);
            }
        })
        .detach();
        self.load_git_base(&editor, cx);
        let is_blank = |editor: &Entity<Editor>| {
            let buffer = editor.read(cx).buffer();
            buffer.path().is_none() && buffer.len() == 0 && !buffer.is_dirty()
        };
        if self.tabs.len() == 1 && is_blank(&self.tabs[0]) {
            self.tabs[0] = editor.clone();
            self.active = 0;
        } else {
            self.tabs.push(editor.clone());
            self.active = self.tabs.len() - 1;
        }
        cx.emit(ProjectEvent::ActiveChanged);
        cx.notify();
        editor
    }

    pub fn activate(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.tabs.len() && index != self.active {
            self.active = index;
            cx.emit(ProjectEvent::ActiveChanged);
            cx.notify();
        }
    }

    /// Shows the tab `step` places to the right, wrapping around.
    pub fn activate_relative(&mut self, step: isize, cx: &mut Context<Self>) {
        let count = self.tabs.len() as isize;
        if count > 1 {
            let index = (self.active as isize + step).rem_euclid(count);
            self.activate(index as usize, cx);
        }
    }

    /// Closes a tab, discarding whatever is unsaved in it.
    pub fn close(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        self.tabs.remove(index);
        if index < self.active || self.active == self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
        cx.emit(ProjectEvent::ActiveChanged);
        cx.notify();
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

/// The files under `root`, relative to it. Honors `.gitignore` and skips the
/// `.git` folder itself.
fn walk(root: &Path) -> Vec<PathBuf> {
    let walker = ignore::WalkBuilder::new(root)
        .hidden(false)
        .require_git(false)
        .filter_entry(|entry| entry.file_name() != ".git")
        .build();
    let mut files = Vec::new();
    for entry in walker.flatten() {
        if !entry.file_type().is_some_and(|kind| kind.is_file()) {
            continue;
        }
        if let Ok(relative) = entry.path().strip_prefix(root) {
            files.push(relative.to_path_buf());
        }
        if files.len() == MAX_INDEXED_FILES {
            break;
        }
    }
    files.sort();
    files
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
}

#[cfg(test)]
mod tests {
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
        crate::git::testing::commit_all(&folder);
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
        });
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
