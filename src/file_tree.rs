//! The file tree: the open folder's files and folders in a side bar.
//!
//! Folders are read only when they are expanded, and only the rows on screen
//! are drawn, so a folder with a huge `node_modules` costs nothing until it
//! is opened.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use gpui::{
    ClickEvent, Context, Entity, EventEmitter, SharedString, Window, div, prelude::*, px, rgb,
    uniform_list,
};

use crate::git::FileStatus;
use crate::project::Project;

const BACKGROUND: u32 = 0x1a1b1e;
const BORDER: u32 = 0x2c2e33;
const TEXT: u32 = 0xabb2bf;
const DIM: u32 = 0x7f848e;
const HOVER: u32 = 0x26282d;
const ACTIVE: u32 = 0x2c313a;
const MODIFIED: u32 = 0xe5c07b;
const ADDED: u32 = 0x98c379;

const WIDTH: f32 = 240.;
const ROW_HEIGHT: f32 = 22.;
const INDENT: f32 = 12.;

/// Names that are never shown: they are not something to open and edit.
const HIDDEN: &[&str] = &[".git", ".DS_Store"];

pub enum FileTreeEvent {
    /// A file was clicked.
    Open(PathBuf),
}

#[derive(Clone, Debug, PartialEq)]
struct Row {
    path: PathBuf,
    name: SharedString,
    depth: usize,
    is_dir: bool,
    is_expanded: bool,
}

pub struct FileTree {
    project: Entity<Project>,
    /// The folder the rows were read from.
    root: Option<PathBuf>,
    expanded: HashSet<PathBuf>,
    /// The visible rows, top to bottom.
    rows: Vec<Row>,
}

impl FileTree {
    pub fn new(project: Entity<Project>, cx: &mut Context<Self>) -> Self {
        // The project changes on every keystroke in a tab; only another
        // folder means the tree has to be read again.
        cx.observe(&project, |this, project, cx| {
            if project.read(cx).root() != this.root.as_deref() {
                this.expanded.clear();
                this.refresh(cx);
            }
            cx.notify();
        })
        .detach();
        let mut tree = Self {
            project,
            root: None,
            expanded: HashSet::new(),
            rows: Vec::new(),
        };
        tree.refresh(cx);
        tree
    }

    /// Reads the expanded folders again, picking up files created or removed
    /// since.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.root = self.project.read(cx).root().map(Path::to_path_buf);
        self.rows = match &self.root {
            Some(root) => rows(root, &self.expanded),
            None => Vec::new(),
        };
        cx.notify();
    }

    fn click(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(index) else {
            return;
        };
        if row.is_dir {
            if !self.expanded.remove(&row.path) {
                self.expanded.insert(row.path.clone());
            }
            self.refresh(cx);
        } else {
            cx.emit(FileTreeEvent::Open(row.path.clone()));
        }
    }
}

impl EventEmitter<FileTreeEvent> for FileTree {}

/// The rows of the tree under `root`, with the folders in `expanded` opened.
fn rows(root: &Path, expanded: &HashSet<PathBuf>) -> Vec<Row> {
    fn add(folder: &Path, depth: usize, expanded: &HashSet<PathBuf>, rows: &mut Vec<Row>) {
        // A folder that cannot be read, or has vanished, shows as empty.
        let Ok(entries) = fs::read_dir(folder) else {
            return;
        };
        let mut children: Vec<(bool, String, PathBuf)> = entries
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                if HIDDEN.contains(&name.as_str()) {
                    return None;
                }
                // Follow symlinks, so a linked folder can be expanded.
                let is_dir = entry.path().is_dir();
                Some((is_dir, name, entry.path()))
            })
            .collect();
        // Folders first, then by name without regard to case.
        children.sort_by_cached_key(|(is_dir, name, _)| (!is_dir, name.to_lowercase()));
        for (is_dir, name, path) in children {
            let is_expanded = is_dir && expanded.contains(&path);
            rows.push(Row {
                path: path.clone(),
                name: name.into(),
                depth,
                is_dir,
                is_expanded,
            });
            if is_expanded {
                add(&path, depth + 1, expanded, rows);
            }
        }
    }
    let mut rows = Vec::new();
    add(root, 0, expanded, &mut rows);
    rows
}

impl Render for FileTree {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let project = self.project.read(cx);
        let name = project.name().unwrap_or_default();
        let active = project
            .active_editor()
            .and_then(|editor| editor.read(cx).buffer().path().map(Path::to_path_buf));

        div()
            .w(px(WIDTH))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .border_r_1()
            .border_color(rgb(BORDER))
            .bg(rgb(BACKGROUND))
            .text_size(px(12.))
            .text_color(rgb(TEXT))
            .child(
                div()
                    .h(px(32.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .px_3()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .text_color(rgb(DIM))
                    .child(div().truncate().child(name)),
            )
            .child(
                uniform_list(
                    "file-tree",
                    self.rows.len(),
                    cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                        let mut items = Vec::with_capacity(range.len());
                        for index in range {
                            let row = &this.rows[index];
                            let marker = match (row.is_dir, row.is_expanded) {
                                (true, true) => "▾",
                                (true, false) => "▸",
                                (false, _) => "",
                            };
                            let is_active = active.as_deref() == Some(row.path.as_path());
                            let color = match this.project.read(cx).git_status(&row.path) {
                                Some(FileStatus::Modified) => MODIFIED,
                                Some(FileStatus::Added) => ADDED,
                                None => TEXT,
                            };
                            items.push(
                                div()
                                    .id(index)
                                    .h(px(ROW_HEIGHT))
                                    .flex()
                                    .items_center()
                                    .pl(px(8. + INDENT * row.depth as f32))
                                    .pr_2()
                                    .cursor_pointer()
                                    .when(is_active, |this| this.bg(rgb(ACTIVE)))
                                    .hover(|style| style.bg(rgb(HOVER)))
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.click(index, cx)
                                    }))
                                    .child(div().w(px(14.)).flex_none().text_color(rgb(DIM)).child(marker))
                                    .child(div().truncate().text_color(rgb(color)).child(row.name.clone())),
                            );
                        }
                        items
                    }),
                )
                .flex_1(),
            )
    }
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::*;
    use crate::project::testing::TempProject;

    fn shown(rows: &[Row]) -> Vec<String> {
        rows.iter()
            .map(|row| format!("{}{}", "  ".repeat(row.depth), row.name))
            .collect()
    }

    #[test]
    fn folders_come_first_and_open_on_demand() {
        let folder = TempProject::new(&[
            ("src/main.rs", ""),
            ("src/ui/panel.rs", ""),
            ("Cargo.toml", ""),
            ("build.rs", ""),
            (".git/config", ""),
            ("docs/guide.md", ""),
        ]);
        let mut expanded = HashSet::new();
        assert_eq!(shown(&rows(&folder.root, &expanded)), ["docs", "src", "build.rs", "Cargo.toml"]);

        expanded.insert(folder.path("src"));
        let opened = rows(&folder.root, &expanded);
        assert_eq!(shown(&opened), ["docs", "src", "  ui", "  main.rs", "build.rs", "Cargo.toml"]);
        assert!(opened[1].is_expanded && !opened[2].is_expanded);

        // A folder that was removed while expanded just shows nothing under it.
        expanded.insert(folder.path("gone"));
        assert_eq!(rows(&folder.root, &expanded).len(), 6);
    }

    #[gpui::test]
    fn clicking_a_folder_opens_it_and_a_file_asks_to_be_opened(cx: &mut TestAppContext) {
        let folder = TempProject::new(&[("src/main.rs", ""), ("notes.txt", "")]);
        let project = cx.new(|_| Project::new());
        let tree = cx.new(|cx| FileTree::new(project.clone(), cx));
        let opened = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        cx.update(|cx| {
            let opened = opened.clone();
            cx.subscribe(&tree, move |_, event, _| {
                let FileTreeEvent::Open(path) = event;
                opened.borrow_mut().push(path.clone());
            })
            .detach();
        });
        tree.read_with(cx, |tree, _| assert!(tree.rows.is_empty()));

        project.update(cx, |project, cx| project.set_root(&folder.root, cx).unwrap());
        cx.run_until_parked();
        tree.update(cx, |tree, cx| {
            assert_eq!(shown(&tree.rows), ["src", "notes.txt"]);
            tree.click(0, cx);
            assert_eq!(shown(&tree.rows), ["src", "  main.rs", "notes.txt"]);
            tree.click(1, cx);
            tree.click(0, cx);
            assert_eq!(shown(&tree.rows), ["src", "notes.txt"]);
        });
        cx.run_until_parked();
        assert_eq!(*opened.borrow(), [folder.path("src/main.rs")]);

        // A file created outside the editor shows up on the next refresh.
        folder.write("later.txt", "");
        tree.update(cx, |tree, cx| {
            tree.refresh(cx);
            assert_eq!(shown(&tree.rows), ["src", "later.txt", "notes.txt"]);
        });
    }
}
