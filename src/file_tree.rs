//! The file tree: the open folder's files and folders in a side bar.
//!
//! Folders are read only when they are expanded, and only the rows on screen
//! are drawn, so a folder with a huge `node_modules` costs nothing until it
//! is opened.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use gpui::{
    ClickEvent, ClipboardItem, Context, Entity, EventEmitter, MouseButton, MouseDownEvent, Pixels,
    Point, SharedString, Window, anchored, deferred, div, prelude::*, px, uniform_list,
};
use crate::theme::{Role, rgb};

use crate::git::FileStatus;
use crate::project::Project;

const BACKGROUND: Role = Role::Panel;
const BORDER: Role = Role::Border;
const TEXT: Role = Role::SoftText;
const DIM: Role = Role::Dim;
const HOVER: Role = Role::Hover;
const ACTIVE: Role = Role::Selected;
const MODIFIED: Role = Role::Modified;
const ADDED: Role = Role::Added;

const ROW_HEIGHT: f32 = 22.;
const INDENT: f32 = 12.;

/// Names that are never shown: they are not something to open and edit.
const HIDDEN: &[&str] = &[".git", ".DS_Store"];

pub enum FileTreeEvent {
    /// A file was clicked.
    Open(PathBuf),
    /// A new file is wanted in this folder.
    NewFile(PathBuf),
    /// A new folder is wanted in this folder.
    NewFolder(PathBuf),
    /// This file or folder is to be given another name.
    Rename(PathBuf),
    /// This file or folder is to be moved to the Trash.
    Delete(PathBuf),
}

/// What the menu under the pointer can do.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Command {
    NewFile,
    NewFolder,
    Rename,
    Delete,
    CopyPath,
    CopyRelativePath,
    Reveal,
}

impl Command {
    fn label(self) -> &'static str {
        match self {
            Command::NewFile => "New File…",
            Command::NewFolder => "New Folder…",
            Command::Rename => "Rename…",
            Command::Delete => "Move to Trash",
            Command::CopyPath => "Copy Path",
            Command::CopyRelativePath => "Copy Relative Path",
            Command::Reveal => "Reveal in Finder",
        }
    }
}

/// The menu opened by a right click.
struct Menu {
    /// Where the pointer was, in the window.
    position: Point<Pixels>,
    /// What was clicked; the open folder itself for a click on empty space.
    path: PathBuf,
    is_dir: bool,
    is_root: bool,
}

impl Menu {
    fn commands(&self) -> Vec<Command> {
        let mut commands = Vec::new();
        if self.is_dir {
            commands.extend([Command::NewFile, Command::NewFolder]);
        }
        // The open folder itself is not renamed or deleted from inside it.
        if !self.is_root {
            commands.extend([Command::Rename, Command::Delete]);
        }
        commands.extend([Command::CopyPath, Command::CopyRelativePath, Command::Reveal]);
        commands
    }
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
    menu: Option<Menu>,
}

impl FileTree {
    pub fn new(project: Entity<Project>, cx: &mut Context<Self>) -> Self {
        // The project changes on every keystroke in a tab. Only another
        // folder means the tree has to be read again, and only a change to
        // the files, or another file in front, that it has to be drawn again.
        let mut seen = None;
        cx.observe(&project, move |this, project, cx| {
            let project = project.read(cx);
            let in_front = project.active_editor().and_then(|editor| editor.read(cx).buffer().path());
            let revision = project.revision();
            if seen.as_ref().is_some_and(|(seen, path): &(u64, Option<PathBuf>)| {
                *seen == revision && path.as_deref() == in_front
            }) {
                return;
            }
            seen = Some((revision, in_front.map(Path::to_path_buf)));
            if project.root() != this.root.as_deref() {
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
            menu: None,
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

    /// Opens a folder in the tree, so that what is in it shows.
    pub fn expand(&mut self, folder: &Path, cx: &mut Context<Self>) {
        self.expanded.insert(folder.to_path_buf());
        self.refresh(cx);
    }

    /// A right click: on a row, or with `index` none on the empty space
    /// below the rows, which stands for the open folder.
    fn open_menu(&mut self, index: Option<usize>, position: Point<Pixels>, cx: &mut Context<Self>) {
        let menu = match index.and_then(|index| self.rows.get(index)) {
            Some(row) => Menu {
                position,
                path: row.path.clone(),
                is_dir: row.is_dir,
                is_root: false,
            },
            None => match &self.root {
                Some(root) => Menu {
                    position,
                    path: root.clone(),
                    is_dir: true,
                    is_root: true,
                },
                None => return,
            },
        };
        self.menu = Some(menu);
        cx.notify();
    }

    fn run(&mut self, command: Command, cx: &mut Context<Self>) {
        let Some(menu) = self.menu.take() else {
            return;
        };
        let path = menu.path;
        match command {
            Command::NewFile => cx.emit(FileTreeEvent::NewFile(path)),
            Command::NewFolder => cx.emit(FileTreeEvent::NewFolder(path)),
            Command::Rename => cx.emit(FileTreeEvent::Rename(path)),
            Command::Delete => cx.emit(FileTreeEvent::Delete(path)),
            Command::CopyPath => {
                cx.write_to_clipboard(ClipboardItem::new_string(path.display().to_string()));
            }
            Command::CopyRelativePath => {
                let shown = self.project.read(cx).display_path(&path);
                cx.write_to_clipboard(ClipboardItem::new_string(shown));
            }
            Command::Reveal => cx.reveal_path(&path),
        }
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

        // The menu is drawn over everything, at the pointer, and kept inside
        // the window.
        let menu = self.menu.as_ref().map(|menu| {
            let items = menu.commands().into_iter().map(|command| {
                div()
                    .id(command.label())
                    .px_3()
                    .py_1()
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(ACTIVE)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.run(command, cx)))
                    .child(command.label())
            });
            deferred(
                anchored().position(menu.position).snap_to_window().child(
                    div()
                        .occlude()
                        .min_w(px(180.))
                        .py_1()
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(Role::PopupBorder))
                        .bg(rgb(Role::Popup))
                        .shadow_lg()
                        .text_size(px(12.))
                        .text_color(rgb(Role::Text))
                        .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                            this.menu = None;
                            cx.notify();
                        }))
                        .children(items),
                ),
            )
        });

        div()
            .size_full()
            .flex()
            .flex_col()
            .border_r_1()
            .border_color(rgb(BORDER))
            .bg(rgb(BACKGROUND))
            .text_size(px(12.))
            .text_color(rgb(TEXT))
            // A right click that no row took is on the folder as a whole.
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, _, cx| this.open_menu(None, event.position, cx)),
            )
            .children(menu)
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
                                Some(FileStatus::Modified | FileStatus::Deleted) => MODIFIED,
                                Some(FileStatus::Added) => ADDED,
                                Some(FileStatus::Conflicted) => Role::Error,
                                None => TEXT,
                            };
                            items.push(
                                div()
                                    .id(index)
                                    .w_full()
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
                                    .on_mouse_down(
                                        MouseButton::Right,
                                        cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                                            cx.stop_propagation();
                                            this.open_menu(Some(index), event.position, cx);
                                        }),
                                    )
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
    fn a_right_click_offers_what_fits_what_was_clicked(cx: &mut TestAppContext) {
        let folder = TempProject::new(&[("src/main.rs", ""), ("notes.txt", "")]);
        let project = cx.new(|_| Project::new());
        project.update(cx, |project, cx| project.set_root(&folder.root, cx).unwrap());
        let tree = cx.new(|cx| FileTree::new(project.clone(), cx));
        let asked = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        cx.update(|cx| {
            let asked = asked.clone();
            cx.subscribe(&tree, move |_, event, _| {
                asked.borrow_mut().push(match event {
                    FileTreeEvent::Open(path) => format!("open {}", path.display()),
                    FileTreeEvent::NewFile(path) => format!("new file in {}", path.display()),
                    FileTreeEvent::NewFolder(path) => format!("new folder in {}", path.display()),
                    FileTreeEvent::Rename(path) => format!("rename {}", path.display()),
                    FileTreeEvent::Delete(path) => format!("delete {}", path.display()),
                });
            })
            .detach();
        });
        let at = gpui::point(px(10.), px(10.));
        tree.update(cx, |tree, cx| {
            use Command::*;
            // A folder can have things made in it; a file cannot.
            tree.open_menu(Some(0), at, cx);
            assert_eq!(
                tree.menu.as_ref().unwrap().commands(),
                [NewFile, NewFolder, Rename, Delete, CopyPath, CopyRelativePath, Reveal]
            );
            tree.run(NewFile, cx);
            assert!(tree.menu.is_none());
            tree.open_menu(Some(1), at, cx);
            assert_eq!(
                tree.menu.as_ref().unwrap().commands(),
                [Rename, Delete, CopyPath, CopyRelativePath, Reveal]
            );
            tree.run(Delete, cx);
            // Empty space stands for the open folder, which stays where it is.
            tree.open_menu(None, at, cx);
            assert_eq!(
                tree.menu.as_ref().unwrap().commands(),
                [NewFile, NewFolder, CopyPath, CopyRelativePath, Reveal]
            );
            tree.run(NewFolder, cx);
            tree.open_menu(Some(1), at, cx);
            tree.run(CopyRelativePath, cx);
        });
        cx.run_until_parked();
        assert_eq!(
            *asked.borrow(),
            [
                format!("new file in {}", folder.path("src").display()),
                format!("delete {}", folder.path("notes.txt").display()),
                format!("new folder in {}", folder.root.display()),
            ]
        );
        assert_eq!(cx.read_from_clipboard().and_then(|item| item.text()).as_deref(), Some("notes.txt"));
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
                if let FileTreeEvent::Open(path) = event {
                    opened.borrow_mut().push(path.clone());
                }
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
