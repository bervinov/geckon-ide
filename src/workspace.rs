//! The window's root view: file tree, tabs, the editor on screen, the AI
//! panel, the status bar, and the commands that work on files.

use std::io;
use std::path::{Path, PathBuf};

use gpui::{
    App, ClickEvent, Context, CursorStyle, Entity, FocusHandle, Focusable, KeyBinding, MouseButton,
    MouseDownEvent, MouseMoveEvent, PathPromptOptions, Pixels, PromptLevel, SharedString, Window,
    actions, div, prelude::*, px, rgb, rgba,
};

use crate::ai_completion::AiCompletions;
use crate::ai_panel::{AiPanel, AiPanelEvent};
use crate::buffer::Buffer;
use crate::editor::Editor;
use crate::file_tree::{FileTree, FileTreeEvent};
use crate::find_bar::{FindBar, FindBarEvent};
use crate::inline_edit::{self, InlineEditEvent};
use crate::language_servers::{CodeAction, LanguageServers};
use crate::picker::{Picker, PickerEvent};
use crate::project::{Project, ProjectEvent};
use crate::search_panel::{SearchPanel, SearchPanelEvent};
use crate::session::{Panels, Session};
use crate::settings::{Settings, SettingsFile};
use crate::terminal::{self, Terminal, TerminalEvent};

const BACKGROUND: u32 = 0x1e1f22;
const TAB_BAR: u32 = 0x17181a;
const TAB_TEXT: u32 = 0x7f848e;
const ACTIVE_TAB_TEXT: u32 = 0xd7dae0;
const BORDER: u32 = 0x2c2e33;
const HOVER: u32 = 0x26282d;
const STATUS_BAR: u32 = 0x17181a;
const STATUS_TEXT: u32 = 0x9da5b4;
const STATUS_ERROR: u32 = 0xe06c75;
const RESIZE_HANDLE: u32 = 0x61afef66;

const SIDE_BAR_WIDTH: f32 = 260.;
const AI_PANEL_WIDTH: f32 = 420.;
/// A panel is not dragged narrower than this; dragged well past it, it folds
/// away altogether.
const MIN_PANEL_WIDTH: f32 = 180.;
const FOLD_BELOW_WIDTH: f32 = 90.;
/// What dragging a panel wider always leaves for the editor.
const MIN_EDITOR_WIDTH: f32 = 240.;
const TERMINAL_HEIGHT: f32 = 260.;
const MIN_TERMINAL_HEIGHT: f32 = 100.;
const FOLD_BELOW_HEIGHT: f32 = 50.;
/// What dragging the terminal taller always leaves above it.
const MIN_EDITOR_HEIGHT: f32 = 140.;
const STATUS_BAR_HEIGHT: f32 = 24.;
/// How many folders are remembered as lately opened.
const MAX_RECENT_FOLDERS: usize = 12;

actions!(
    workspace,
    [
        NewFile,
        OpenFile,
        OpenFolder,
        Save,
        SaveAs,
        SaveAll,
        CloseTab,
        NextTab,
        PreviousTab,
        ToggleFileTree,
        ToggleAiPanel,
        QuickOpen,
        GoToLine,
        Find,
        FindAndReplace,
        FindNext,
        FindPrevious,
        FindInFiles,
        InlineEdit,
        GoBack,
        RenameSymbol,
        OpenSettings,
        ToggleTerminal,
        QuickFix,
        FindReferences,
        FixWithAi,
        OpenRecent,
        Quit,
    ]
);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-n", NewFile, None),
        KeyBinding::new("cmd-o", OpenFile, None),
        KeyBinding::new("cmd-shift-o", OpenFolder, None),
        KeyBinding::new("cmd-s", Save, None),
        KeyBinding::new("cmd-shift-s", SaveAs, None),
        KeyBinding::new("cmd-alt-s", SaveAll, None),
        KeyBinding::new("cmd-w", CloseTab, None),
        // Shift turns the bracket keys into braces, and keyboards differ in
        // which of the two they report.
        KeyBinding::new("cmd-shift-]", NextTab, None),
        KeyBinding::new("cmd-}", NextTab, None),
        KeyBinding::new("alt-cmd-right", NextTab, None),
        KeyBinding::new("ctrl-tab", NextTab, None),
        KeyBinding::new("cmd-shift-[", PreviousTab, None),
        KeyBinding::new("cmd-{", PreviousTab, None),
        KeyBinding::new("alt-cmd-left", PreviousTab, None),
        KeyBinding::new("ctrl-shift-tab", PreviousTab, None),
        KeyBinding::new("cmd-b", ToggleFileTree, None),
        KeyBinding::new("cmd-l", ToggleAiPanel, None),
        KeyBinding::new("cmd-p", QuickOpen, None),
        KeyBinding::new("ctrl-g", GoToLine, None),
        KeyBinding::new("cmd-f", Find, None),
        KeyBinding::new("cmd-alt-f", FindAndReplace, None),
        KeyBinding::new("cmd-g", FindNext, None),
        KeyBinding::new("cmd-shift-g", FindPrevious, None),
        KeyBinding::new("cmd-shift-f", FindInFiles, None),
        KeyBinding::new("cmd-k", InlineEdit, None),
        KeyBinding::new("ctrl--", GoBack, None),
        KeyBinding::new("f2", RenameSymbol, None),
        KeyBinding::new("cmd-,", OpenSettings, None),
        KeyBinding::new("ctrl-`", ToggleTerminal, None),
        KeyBinding::new("cmd-.", QuickFix, None),
        KeyBinding::new("shift-f12", FindReferences, None),
        KeyBinding::new("cmd-shift-.", FixWithAi, None),
        KeyBinding::new("ctrl-r", OpenRecent, None),
        KeyBinding::new("cmd-q", Quit, None),
    ]);
}

/// What the side bar on the left shows.
#[derive(PartialEq)]
enum SideBar {
    Files,
    Search,
}

/// What the name being asked for in the pop-up is for.
enum Naming {
    /// The symbol under the cursor, everywhere it is used.
    Symbol,
    /// A new file, or a new folder, in this folder.
    NewFile(PathBuf),
    NewFolder(PathBuf),
    /// This file or folder.
    Path(PathBuf),
}

/// What the list in the pop-up is a choice between.
enum Choosing {
    /// Things the language server offers to do at the cursor.
    CodeActions(Vec<CodeAction>),
    /// A file of the folder, to send along with the next message to the AI.
    ChatFile,
    /// A folder that was open lately, to open again.
    RecentFolder(Vec<PathBuf>),
}

/// One of the panels around the editor.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Panel {
    /// The side bar on the left.
    SideBar,
    /// The AI panel on the right.
    Ai,
    /// The terminal under the editor.
    Terminal,
}

pub struct Workspace {
    /// Holds the keyboard focus while no tab is open, so shortcuts still work.
    focus_handle: FocusHandle,
    project: Entity<Project>,
    file_tree: Entity<FileTree>,
    search_panel: Entity<SearchPanel>,
    side_bar: SideBar,
    side_bar_visible: bool,
    side_bar_width: Pixels,
    ai_panel: Entity<AiPanel>,
    ai_panel_visible: bool,
    ai_panel_width: Pixels,
    /// The shell under the editor, once it has been asked for. It lives on
    /// while its panel is hidden.
    terminal: Option<Entity<Terminal>>,
    terminal_visible: bool,
    terminal_height: Pixels,
    /// The panel whose edge is being dragged.
    resizing: Option<Panel>,
    find_bar: Entity<FindBar>,
    inline_edit: Entity<inline_edit::InlineEdit>,
    language_servers: Entity<LanguageServers>,
    /// Held so that it lives as long as the window; it works by watching
    /// the tabs on its own.
    _ai_completions: Entity<AiCompletions>,
    /// The pop-up over the window, while one is open.
    picker: Option<Entity<Picker>>,
    /// What the name the pop-up is asking for will be given to.
    naming: Option<Naming>,
    /// What the list in the pop-up offers.
    choosing: Option<Choosing>,
    /// Puts a file or folder in the Trash; tests delete outright instead.
    trash: Box<dyn Fn(&Path) -> Result<(), String>>,
    /// Starts the shell for the terminal; tests start a plain one.
    start_shell: Box<dyn Fn(Option<PathBuf>) -> io::Result<terminal::Started>>,
    /// The last file error, shown in the status bar until the next file command.
    error: Option<SharedString>,
    /// Where the open folder and tabs are written down for the next launch.
    session_file: Option<PathBuf>,
    /// The folders opened lately, the latest first.
    recent_folders: Vec<PathBuf>,
}

impl Workspace {
    /// Creates the view on `path`: a folder becomes the project, a file opens
    /// in a tab (empty if it does not exist yet), and nothing gives a blank tab.
    pub fn new(path: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut error = None;
        let project = cx.new(|cx| {
            let mut project = Project::new();
            let opened = match &path {
                None => {
                    project.add(Buffer::new(), cx);
                    Ok(())
                }
                Some(path) if path.is_dir() => project.set_root(path, cx),
                Some(path) => project.open_or_create(path, cx).map(|_| ()),
            };
            if let (Err(cause), Some(path)) = (opened, &path) {
                error = Some(open_error(path, &cause));
                project.add(Buffer::new(), cx);
            }
            project
        });
        cx.observe(&project, |_, _, cx| cx.notify()).detach();
        cx.subscribe_in(&project, window, |this, _, event, window, cx| match event {
            ProjectEvent::ActiveChanged => {
                this.focus_active_tab(window, cx);
                this.update_title(window, cx);
                this.save_session(cx);
            }
            ProjectEvent::Escaped => this.find_bar.update(cx, |bar, cx| bar.close(cx)),
            ProjectEvent::FilesChanged => this.file_tree.update(cx, |tree, cx| tree.refresh(cx)),
        })
        .detach();
        let find_bar = cx.new(|cx| FindBar::new(project.clone(), window, cx));
        cx.subscribe_in(&find_bar, window, |this, _, event, window, cx| match event {
            FindBarEvent::Dismissed => this.focus_tab(window, cx),
        })
        .detach();

        let file_tree = cx.new(|cx| FileTree::new(project.clone(), cx));
        cx.subscribe_in(&file_tree, window, |this, _, event, window, cx| match event {
            FileTreeEvent::Open(path) => this.open_path(path, window, cx),
            FileTreeEvent::NewFile(folder) => {
                let hint = format!("New file in {}", this.shown(folder, cx));
                this.ask_name(Naming::NewFile(folder.clone()), "", hint, window, cx);
            }
            FileTreeEvent::NewFolder(folder) => {
                let hint = format!("New folder in {}", this.shown(folder, cx));
                this.ask_name(Naming::NewFolder(folder.clone()), "", hint, window, cx);
            }
            FileTreeEvent::Rename(path) => {
                let name = path.file_name().map(|name| name.to_string_lossy().into_owned());
                let hint = format!("Rename {}", this.shown(path, cx));
                this.ask_name(Naming::Path(path.clone()), &name.unwrap_or_default(), hint, window, cx);
            }
            FileTreeEvent::Delete(path) => this.delete_path(path.clone(), window, cx),
        })
        .detach();
        let inline_edit = cx.new(|cx| inline_edit::InlineEdit::new(project.clone(), cx));
        cx.subscribe_in(&inline_edit, window, |this, _, event, window, cx| match event {
            InlineEditEvent::Dismissed => this.focus_tab(window, cx),
        })
        .detach();
        let language_servers = cx.new(|cx| LanguageServers::new(project.clone(), cx));
        // A server coming up, or failing to, shows in the status bar.
        cx.observe(&language_servers, |_, _, cx| cx.notify()).detach();
        let ai_completions = cx.new(|cx| AiCompletions::new(project.clone(), cx));
        let search_panel = cx.new(|cx| SearchPanel::new(project.clone(), cx));
        cx.subscribe_in(&search_panel, window, |this, _, event, window, cx| match event {
            SearchPanelEvent::Open { path, line, column, len } => {
                this.open_match(path, *line, *column, *len, window, cx);
            }
            SearchPanelEvent::Dismissed => this.focus_tab(window, cx),
        })
        .detach();
        // Files may have changed while another application was in front.
        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.refresh_files(cx);
            }
        })
        .detach();

        let this = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            this.update(cx, |this, cx| {
                if this.project.read(cx).unsaved_tabs(cx).is_empty() {
                    return true;
                }
                this.confirm_discard_all(window, cx, |_, window, _| window.remove_window());
                false
            })
            .unwrap_or(true)
        });

        let ai_panel = cx.new(|cx| AiPanel::new(project.clone(), cx));
        cx.subscribe_in(&ai_panel, window, |this, _, event, window, cx| match event {
            AiPanelEvent::PickFile => {
                let files = this.project.read(cx).files();
                this.show_picker(cx.new(|cx| Picker::files(files, cx)), window, cx);
                this.choosing = Some(Choosing::ChatFile);
            }
        })
        .detach();
        let workspace = Self {
            focus_handle: cx.focus_handle(),
            project,
            file_tree,
            search_panel,
            side_bar: SideBar::Files,
            side_bar_visible: true,
            side_bar_width: px(SIDE_BAR_WIDTH),
            ai_panel,
            ai_panel_visible: true,
            ai_panel_width: px(AI_PANEL_WIDTH),
            terminal: None,
            terminal_visible: false,
            terminal_height: px(TERMINAL_HEIGHT),
            resizing: None,
            find_bar,
            inline_edit,
            language_servers,
            _ai_completions: ai_completions,
            picker: None,
            naming: None,
            choosing: None,
            trash: Box::new(|path| trash::delete(path).map_err(|cause| cause.to_string())),
            start_shell: Box::new(terminal::start_shell),
            error,
            session_file: None,
            recent_folders: Vec::new(),
        };
        workspace.focus_tab(window, cx);
        workspace.update_title(window, cx);
        workspace
    }

    /// Creates the view on what was open last time, as recorded in
    /// `session_file`, and keeps that record up to date from then on. A path
    /// given on the command line wins over the record.
    pub fn with_session(
        path: Option<PathBuf>,
        session_file: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let session = session_file.as_deref().and_then(Session::load);
        // The arrangement of the panels is kept whatever is being opened;
        // the folder and tabs only when nothing was asked for.
        let panels = session.as_ref().and_then(|session| session.panels);
        let recent = session.as_ref().map(|session| session.recent.clone()).unwrap_or_default();
        let saved = session.filter(|_| path.is_none());
        // A folder or file that has gone since is quietly left out.
        let folder = saved
            .as_ref()
            .and_then(|session| session.folder.clone())
            .filter(|folder| folder.is_dir());
        let mut workspace = Self::new(path.or(folder), window, cx);
        if let Some(panels) = panels {
            let width = |saved: f32| px(saved.clamp(MIN_PANEL_WIDTH, 1200.));
            workspace.side_bar_width = width(panels.side_bar_width);
            workspace.side_bar_visible = panels.side_bar_visible;
            workspace.ai_panel_width = width(panels.ai_panel_width);
            workspace.ai_panel_visible = panels.ai_panel_visible;
        }
        if let Some(session) = saved {
            workspace.project.update(cx, |project, cx| {
                for tab in session.tabs.iter().filter(|tab| tab.is_file()) {
                    project.open(tab, cx).ok();
                }
                if let Some(active) = session.active.filter(|active| active.is_file()) {
                    project.open(&active, cx).ok();
                }
            });
            workspace.focus_tab(window, cx);
            workspace.update_title(window, cx);
        }
        workspace.session_file = session_file;
        workspace.recent_folders = recent;
        workspace.remember_folder(cx);
        workspace.save_session(cx);
        workspace
    }

    /// Writes down what is open. Failing to is not worth interrupting anyone
    /// for: the next launch just starts blank.
    fn save_session(&self, cx: &App) {
        let Some(file) = &self.session_file else {
            return;
        };
        let project = self.project.read(cx);
        let path = |editor: &Entity<Editor>| editor.read(cx).buffer().path().map(Path::to_path_buf);
        let session = Session {
            folder: project.root().map(Path::to_path_buf),
            tabs: project.tabs().iter().filter_map(path).collect(),
            active: project.active_editor().and_then(path),
            recent: self.recent_folders.clone(),
            panels: Some(Panels {
                side_bar_width: self.side_bar_width.into(),
                side_bar_visible: self.side_bar_visible,
                ai_panel_width: self.ai_panel_width.into(),
                ai_panel_visible: self.ai_panel_visible,
            }),
        };
        session.save(file).ok();
    }

    /// Puts the open folder at the head of the folders opened lately.
    fn remember_folder(&mut self, cx: &App) {
        if let Some(folder) = self.project.read(cx).root().map(Path::to_path_buf) {
            self.recent_folders.retain(|recent| *recent != folder);
            self.recent_folders.insert(0, folder);
            self.recent_folders.truncate(MAX_RECENT_FOLDERS);
        }
    }

    /// The folders opened lately that are still there, other than the one
    /// that is open now.
    fn other_recent_folders(&self, cx: &App) -> Vec<PathBuf> {
        let open = self.project.read(cx).root();
        self.recent_folders
            .iter()
            .filter(|folder| Some(folder.as_path()) != open && folder.is_dir())
            .cloned()
            .collect()
    }

    /// Control-R: a list of the folders opened lately, to go back to one.
    fn open_recent(&mut self, _: &OpenRecent, window: &mut Window, cx: &mut Context<Self>) {
        let folders = self.other_recent_folders(cx);
        if folders.is_empty() {
            self.error = Some("No other folder has been opened lately.".into());
            cx.notify();
            return;
        }
        let labels = folders.iter().map(|folder| recent_label(folder)).collect();
        self.show_picker(cx.new(|cx| Picker::choices(labels, "Open a recent folder…", cx)), window, cx);
        self.choosing = Some(Choosing::RecentFolder(folders));
    }

    /// Opens a folder in place of the one that is open, after dealing with
    /// unsaved changes.
    fn switch_folder(&mut self, folder: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm_discard_all(window, cx, move |this, window, cx| {
            this.set_folder(&folder, window, cx);
        });
    }

    /// Shows or hides a panel. The keyboard never stays in a panel that is
    /// no longer on screen.
    fn toggle_panel(&mut self, panel: Panel, window: &mut Window, cx: &mut Context<Self>) {
        match panel {
            Panel::SideBar => self.side_bar_visible = !self.side_bar_visible,
            Panel::Ai => self.ai_panel_visible = !self.ai_panel_visible,
            Panel::Terminal => return self.show_terminal(!self.terminal_visible, window, cx),
        }
        self.leave_hidden_panels(window, cx);
        self.save_session(cx);
        cx.notify();
    }

    /// Shows the terminal and puts the keyboard in it, starting a shell if
    /// none is running; or hides it and gives the keyboard back to the file.
    fn show_terminal(&mut self, show: bool, window: &mut Window, cx: &mut Context<Self>) {
        if show && self.terminal.is_none() {
            let folder = self.project.read(cx).root().map(Path::to_path_buf);
            match (self.start_shell)(folder) {
                Ok(started) => {
                    let terminal = cx.new(|cx| Terminal::new(started, cx));
                    cx.subscribe_in(&terminal, window, |this, terminal, event, window, cx| match event {
                        // The shell has ended; the next time a new one starts.
                        TerminalEvent::Exited => {
                            let had_keyboard = terminal.focus_handle(cx).is_focused(window);
                            this.terminal = None;
                            this.terminal_visible = false;
                            if had_keyboard {
                                this.focus_tab(window, cx);
                            }
                            cx.notify();
                        }
                    })
                    .detach();
                    self.terminal = Some(terminal);
                }
                Err(cause) => {
                    self.error = Some(format!("Could not start a shell: {cause}").into());
                    cx.notify();
                    return;
                }
            }
        }
        self.terminal_visible = show;
        match (&self.terminal, show) {
            (Some(terminal), true) => window.focus(&terminal.focus_handle(cx)),
            _ => self.leave_hidden_panels(window, cx),
        }
        cx.notify();
    }

    /// Control-Backtick: to the terminal, or back from it, hiding it.
    fn toggle_terminal(&mut self, _: &ToggleTerminal, window: &mut Window, cx: &mut Context<Self>) {
        let in_terminal = self
            .terminal
            .as_ref()
            .is_some_and(|terminal| terminal.focus_handle(cx).is_focused(window));
        // From elsewhere the key goes to a terminal that is already showing.
        self.show_terminal(!(self.terminal_visible && in_terminal), window, cx);
    }

    fn leave_hidden_panels(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let in_side_bar = self.search_panel.focus_handle(cx).is_focused(window);
        let in_ai_panel = self.ai_panel.read(cx).is_input_focused(window, cx);
        let in_terminal = self
            .terminal
            .as_ref()
            .is_some_and(|terminal| terminal.focus_handle(cx).is_focused(window));
        if (in_side_bar && !self.side_bar_visible)
            || (in_ai_panel && !self.ai_panel_visible)
            || (in_terminal && !self.terminal_visible)
        {
            self.focus_tab(window, cx);
        }
    }

    /// The edge of a panel was pressed: a drag resizes the panel, and a
    /// double click puts it back to its usual width.
    fn press_panel_edge(&mut self, panel: Panel, event: &MouseDownEvent, cx: &mut Context<Self>) {
        // The press is not also a click in the text under the edge.
        cx.stop_propagation();
        if event.click_count >= 2 {
            match panel {
                Panel::SideBar => self.side_bar_width = px(SIDE_BAR_WIDTH),
                Panel::Ai => self.ai_panel_width = px(AI_PANEL_WIDTH),
                Panel::Terminal => self.terminal_height = px(TERMINAL_HEIGHT),
            }
            self.save_session(cx);
        } else {
            self.resizing = Some(panel);
        }
        cx.notify();
    }

    /// The pointer moved with a panel's edge held: the panel follows it.
    /// Dragged nearly shut, the panel folds away; dragged back out, it
    /// returns.
    fn drag_panel_edge(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = self.resizing else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            // The button was let go outside the window.
            self.release_panel_edge(window, cx);
            return;
        }
        if panel == Panel::Terminal {
            // The terminal is measured up from the status bar.
            let viewport = window.viewport_size().height;
            let wanted = viewport - px(STATUS_BAR_HEIGHT) - event.position.y;
            let tallest = (viewport - px(STATUS_BAR_HEIGHT + MIN_EDITOR_HEIGHT)).max(px(MIN_TERMINAL_HEIGHT));
            self.terminal_visible = wanted >= px(FOLD_BELOW_HEIGHT);
            self.terminal_height = wanted.clamp(px(MIN_TERMINAL_HEIGHT), tallest);
            cx.notify();
            return;
        }
        let viewport = window.viewport_size().width;
        let (wanted, other) = match panel {
            Panel::SideBar => (event.position.x, self.ai_panel_visible.then_some(self.ai_panel_width)),
            _ => (viewport - event.position.x, self.side_bar_visible.then_some(self.side_bar_width)),
        };
        let visible = wanted >= px(FOLD_BELOW_WIDTH);
        let widest = (viewport - other.unwrap_or(px(0.)) - px(MIN_EDITOR_WIDTH)).max(px(MIN_PANEL_WIDTH));
        let width = wanted.clamp(px(MIN_PANEL_WIDTH), widest);
        match panel {
            Panel::SideBar => {
                self.side_bar_visible = visible;
                self.side_bar_width = width;
            }
            _ => {
                self.ai_panel_visible = visible;
                self.ai_panel_width = width;
            }
        }
        cx.notify();
    }

    fn release_panel_edge(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.resizing.take().is_some() {
            self.leave_hidden_panels(window, cx);
            self.save_session(cx);
            cx.notify();
        }
    }

    /// The strip along a panel's inner edge that can be dragged. It lies over
    /// the edge without taking room of its own.
    fn panel_edge(&self, panel: Panel, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let half = px(3.);
        let edge = div()
            .id(match panel {
                Panel::SideBar => "side-bar-edge",
                Panel::Ai => "ai-panel-edge",
                Panel::Terminal => "terminal-edge",
            })
            .absolute()
            .hover(|style| style.bg(rgba(RESIZE_HANDLE)))
            .when(self.resizing == Some(panel), |this| this.bg(rgba(RESIZE_HANDLE)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| this.press_panel_edge(panel, event, cx)),
            );
        let upright = |edge: gpui::Stateful<gpui::Div>| {
            edge.top_0()
                .bottom(px(STATUS_BAR_HEIGHT))
                .w(half * 2.)
                .cursor(CursorStyle::ResizeLeftRight)
        };
        match panel {
            Panel::SideBar => upright(edge).left(self.side_bar_width - half),
            Panel::Ai => upright(edge).right(self.ai_panel_width - half),
            // The terminal's edge is its top, between the side panels.
            Panel::Terminal => {
                let has_side_bar = self.side_bar_visible && self.project.read(cx).root().is_some();
                edge.left(if has_side_bar { self.side_bar_width } else { px(0.) })
                    .right(if self.ai_panel_visible { self.ai_panel_width } else { px(0.) })
                    .bottom(px(STATUS_BAR_HEIGHT) + self.terminal_height - half)
                    .h(half * 2.)
                    .cursor(CursorStyle::ResizeUpDown)
            }
        }
    }

    fn active_editor(&self, cx: &App) -> Option<Entity<Editor>> {
        self.project.read(cx).active_editor().cloned()
    }

    /// Gives the keyboard to the tab on screen.
    fn focus_tab(&self, window: &mut Window, cx: &App) {
        match self.project.read(cx).active_editor() {
            Some(editor) => window.focus(&editor.focus_handle(cx)),
            None => window.focus(&self.focus_handle),
        }
    }

    /// Follows a change of tab with the keyboard focus, unless the user is
    /// typing to the AI: an edit it makes in another file must not pull the
    /// cursor out of the prompt.
    fn focus_active_tab(&self, window: &mut Window, cx: &App) {
        if !self.ai_panel.read(cx).is_input_focused(window, cx) {
            self.focus_tab(window, cx);
        }
    }

    /// Picks up files created, removed, renamed or rewritten on disk.
    fn refresh_files(&mut self, cx: &mut Context<Self>) {
        self.project
            .update(cx, |project, cx| project.files_changed(cx));
    }

    /// Opens a file in a tab and moves the keyboard there.
    pub fn open_path(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let opened = self.project.update(cx, |project, cx| project.open(path, cx));
        self.error = opened.err().map(|cause| open_error(path, &cause));
        self.focus_tab(window, cx);
        cx.notify();
    }

    /// Opens something the user picked outside the editor, in the Finder for
    /// instance: a folder becomes the open folder, a file opens in a tab.
    pub fn open_from_outside(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        if path.is_dir() {
            let path = path.to_path_buf();
            self.confirm_discard_all(window, cx, move |this, window, cx| {
                this.set_folder(&path, window, cx);
            });
        } else {
            self.open_path(path, window, cx);
        }
    }

    /// Runs `then` right away if nothing is unsaved; otherwise asks first, and
    /// runs it once the changes are saved or the user chose to discard them.
    fn confirm_discard_all(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let unsaved = self.project.read(cx).unsaved_tabs(cx).len();
        if unsaved == 0 {
            then(self, window, cx);
            return;
        }
        let message = match unsaved {
            1 => "One file has unsaved changes.".to_string(),
            count => format!("{count} files have unsaved changes."),
        };
        let answer = window.prompt(
            PromptLevel::Warning,
            &message,
            Some("Your changes will be lost if you don't save them."),
            &["Save All", "Discard", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            this.update_in(cx, |this, window, cx| match answer {
                Ok(0) => {
                    if this.save_all_tabs(cx) {
                        then(this, window, cx);
                    }
                }
                Ok(1) => then(this, window, cx),
                _ => {}
            })
            .ok();
        })
        .detach();
    }

    fn new_file(&mut self, _: &NewFile, window: &mut Window, cx: &mut Context<Self>) {
        self.project.update(cx, |project, cx| {
            project.add(Buffer::new(), cx);
        });
        self.focus_tab(window, cx);
    }

    fn open_file(&mut self, _: &OpenFile, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                for path in &paths {
                    this.open_path(path, window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn open_folder(&mut self, _: &OpenFolder, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm_discard_all(window, cx, |_, window, cx| {
            let paths = cx.prompt_for_paths(PathPromptOptions {
                files: false,
                directories: true,
                multiple: false,
                prompt: None,
            });
            cx.spawn_in(window, async move |this, cx| {
                let Ok(Ok(Some(paths))) = paths.await else {
                    return;
                };
                let Some(path) = paths.into_iter().next() else {
                    return;
                };
                this.update_in(cx, |this, window, cx| this.set_folder(&path, window, cx))
                    .ok();
            })
            .detach();
        });
    }

    /// Makes `path` the open folder, closing the tabs of the one before.
    pub fn set_folder(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let opened = self
            .project
            .update(cx, |project, cx| project.set_root(path, cx));
        self.error = opened.err().map(|cause| open_error(path, &cause));
        self.side_bar = SideBar::Files;
        self.side_bar_visible = true;
        self.remember_folder(cx);
        self.save_session(cx);
        self.update_title(window, cx);
        cx.notify();
    }

    fn save(&mut self, _: &Save, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = self.active_editor(cx) {
            self.save_tab(editor, window, cx, |_, _, _| {});
        }
    }

    fn save_as(&mut self, _: &SaveAs, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = self.active_editor(cx) {
            self.save_tab_as(editor, window, cx, |_, _, _| {});
        }
    }

    fn save_all(&mut self, _: &SaveAll, window: &mut Window, cx: &mut Context<Self>) {
        self.save_all_tabs(cx);
        self.update_title(window, cx);
    }

    /// Saves a tab, asking for a name if its file has none, and runs `then`
    /// if the file was written.
    fn save_tab(
        &mut self,
        editor: Entity<Editor>,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if editor.read(cx).buffer().path().is_none() {
            self.save_tab_as(editor, window, cx, then);
            return;
        }
        if !Settings::get(cx).format_on_save {
            self.write_tab(editor, window, cx, then);
            return;
        }
        // Format first, then write. A server that is slow or stuck must not
        // keep the file from being saved.
        let formatted = self
            .language_servers
            .update(cx, |servers, cx| servers.format(&editor, cx));
        cx.spawn_in(window, async move |this, cx| {
            let patience = cx.background_executor().timer(std::time::Duration::from_secs(2));
            futures::future::select(Box::pin(formatted), Box::pin(patience)).await;
            this.update_in(cx, |this, window, cx| this.write_tab(editor, window, cx, then))
                .ok();
        })
        .detach();
    }

    /// Writes a tab that has a name to its file, and runs `then` if that
    /// worked.
    fn write_tab(
        &mut self,
        editor: Entity<Editor>,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let Some(path) = editor.read(cx).buffer().path().map(Path::to_path_buf) else {
            return;
        };
        // A file that did not exist before the save is news to the file tree.
        let is_new = !path.exists();
        let result = editor.update(cx, |editor, cx| editor.save(cx));
        if self.after_save(result, is_new, window, cx) {
            self.settings_saved(&editor, cx);
            then(self, window, cx);
        }
    }

    /// If the file just saved is the settings file, puts it in force.
    fn settings_saved(&mut self, editor: &Entity<Editor>, cx: &mut Context<Self>) {
        let is_settings = cx.try_global::<SettingsFile>().is_some_and(|file| {
            editor.read(cx).buffer().path() == file.0.canonicalize().ok().as_deref()
        });
        if !is_settings {
            return;
        }
        match Settings::parse(&editor.read(cx).text()) {
            Ok(settings) => settings.apply(cx),
            Err(reason) => self.error = Some(format!("The settings were not applied: {reason}").into()),
        }
        cx.notify();
    }

    /// Cmd-Comma: opens the settings file, written out with the settings in
    /// force if it does not exist yet. Saving it applies it.
    fn open_settings(&mut self, _: &OpenSettings, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = cx.try_global::<SettingsFile>().map(|file| file.0.clone()) else {
            return;
        };
        if !file.exists() {
            let written = file
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| std::fs::write(&file, Settings::get(cx).to_json()));
            if let Err(cause) = written {
                self.error = Some(format!("Could not create the settings file: {cause}").into());
                cx.notify();
                return;
            }
        }
        self.open_path(&file, window, cx);
    }

    fn save_tab_as(
        &mut self,
        editor: Entity<Editor>,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let current = editor.read(cx).buffer().path().map(Path::to_path_buf);
        let directory = current
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .or_else(|| self.project.read(cx).root().map(Path::to_path_buf))
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default();
        let name = current
            .as_deref()
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy().into_owned());
        let path = cx.prompt_for_new_path(&directory, name.as_deref());
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(path))) = path.await else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                let result = editor.update(cx, |editor, cx| editor.save_as(&path, cx));
                if this.after_save(result, true, window, cx) {
                    then(this, window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Reports the outcome of a save. Returns whether the file was written.
    fn after_save(
        &mut self,
        result: io::Result<()>,
        is_new: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let saved = result.is_ok();
        self.error = result
            .err()
            .map(|cause| format!("Could not save: {cause}").into());
        if saved && is_new {
            self.refresh_files(cx);
            // A tab that has just been given a name is worth remembering.
            self.save_session(cx);
        }
        self.update_title(window, cx);
        cx.notify();
        saved
    }

    /// Saves every changed file that has a name. Returns whether nothing is
    /// left unsaved.
    fn save_all_tabs(&mut self, cx: &mut Context<Self>) -> bool {
        let tabs = self.project.read(cx).tabs().to_vec();
        let mut failure = None;
        let mut untitled = false;
        let mut created = false;
        for editor in tabs {
            let (is_dirty, path) = {
                let buffer = editor.read(cx).buffer();
                (buffer.is_dirty(), buffer.path().map(Path::to_path_buf))
            };
            match path {
                _ if !is_dirty => {}
                None => untitled = true,
                Some(path) => {
                    created |= !path.exists();
                    if let Err(cause) = editor.update(cx, |editor, cx| editor.save(cx)) {
                        failure = Some(format!("Could not save {}: {cause}", path.display()));
                    }
                }
            }
        }
        if created {
            self.refresh_files(cx);
        }
        self.error = match (failure, untitled) {
            (Some(failure), _) => Some(failure.into()),
            (None, true) => Some("Untitled files have to be saved one at a time.".into()),
            (None, false) => None,
        };
        cx.notify();
        self.error.is_none()
    }

    fn close_active_tab(&mut self, _: &CloseTab, window: &mut Window, cx: &mut Context<Self>) {
        match self.active_editor(cx) {
            Some(editor) => self.close_tab(editor, window, cx),
            // With nothing left to close, Cmd-W closes the window.
            None => window.remove_window(),
        }
    }

    /// Closes a tab, first asking what to do with unsaved changes in it.
    fn close_tab(&mut self, editor: Entity<Editor>, window: &mut Window, cx: &mut Context<Self>) {
        let close = |this: &mut Self, editor: &Entity<Editor>, cx: &mut Context<Self>| {
            this.project.update(cx, |project, cx| {
                // The tab may have moved, or gone, while a dialog was open.
                if let Some(index) = project.tabs().iter().position(|tab| tab == editor) {
                    project.close(index, cx);
                }
            });
        };
        if !editor.read(cx).buffer().is_dirty() {
            close(self, &editor, cx);
            return;
        }
        let name = tab_title(editor.read(cx).buffer());
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Save changes to {name}?"),
            Some("Your changes will be lost if you don't save them."),
            &["Save", "Discard", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            this.update_in(cx, |this, window, cx| match answer {
                Ok(0) => {
                    let saved = editor.clone();
                    this.save_tab(editor, window, cx, move |this, _, cx| close(this, &saved, cx));
                }
                Ok(1) => close(this, &editor, cx),
                _ => {}
            })
            .ok();
        })
        .detach();
    }

    fn next_tab(&mut self, _: &NextTab, _: &mut Window, cx: &mut Context<Self>) {
        self.project
            .update(cx, |project, cx| project.activate_relative(1, cx));
    }

    fn previous_tab(&mut self, _: &PreviousTab, _: &mut Window, cx: &mut Context<Self>) {
        self.project
            .update(cx, |project, cx| project.activate_relative(-1, cx));
    }

    /// Cmd-B: show the file tree, or hide the side bar if the tree is showing.
    fn toggle_file_tree(&mut self, _: &ToggleFileTree, window: &mut Window, cx: &mut Context<Self>) {
        let hide = self.side_bar_visible && self.side_bar == SideBar::Files;
        self.side_bar = SideBar::Files;
        self.side_bar_visible = !hide;
        // The keyboard must not stay in a search box that is no longer shown.
        if self.search_panel.focus_handle(cx).is_focused(window) {
            self.focus_tab(window, cx);
        }
        self.save_session(cx);
        cx.notify();
    }

    /// Cmd-Shift-F: search the open folder. The selection, if it is within
    /// one line, is what to look for.
    fn find_in_files(&mut self, _: &FindInFiles, window: &mut Window, cx: &mut Context<Self>) {
        if self.project.read(cx).root().is_none() {
            self.error = Some("Open a folder first (Cmd-Shift-O) to search its files.".into());
            cx.notify();
            return;
        }
        self.side_bar = SideBar::Search;
        self.side_bar_visible = true;
        // The file list may have changed since it was last read.
        self.project.update(cx, |project, cx| project.reindex(cx));
        let selected = self
            .active_editor(cx)
            .and_then(|editor| editor.read(cx).selected_text())
            .filter(|text| !text.contains('\n'));
        self.search_panel
            .update(cx, |panel, cx| panel.focus(selected.as_deref(), window, cx));
        cx.notify();
    }

    /// Shows a search result: its file, with the match selected.
    fn open_match(
        &mut self,
        path: &Path,
        line: usize,
        column: usize,
        len: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.project.read(cx).root().map(Path::to_path_buf) else {
            return;
        };
        self.open_path(&root.join(path), window, cx);
        if self.error.is_some() {
            return;
        }
        if let Some(editor) = self.active_editor(cx) {
            editor.update(cx, |editor, cx| {
                editor.go_to(line, column, cx);
                let start = editor.selected_range().start;
                editor.select_range(start..start + len, cx);
            });
        }
    }

    /// Cmd-L: jump into the AI prompt, or hide the panel if already typing there.
    fn toggle_ai_panel(&mut self, _: &ToggleAiPanel, window: &mut Window, cx: &mut Context<Self>) {
        let panel = self.ai_panel.read(cx);
        if self.ai_panel_visible && panel.is_input_focused(window, cx) {
            self.ai_panel_visible = false;
            self.focus_tab(window, cx);
        } else {
            self.ai_panel_visible = true;
            panel.focus_input(window, cx);
        }
        cx.notify();
    }

    /// Cmd-P: pick a file of the open folder by typing part of its name.
    fn quick_open(&mut self, _: &QuickOpen, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker.take().is_some() {
            self.focus_tab(window, cx);
            cx.notify();
            return;
        }
        if self.project.read(cx).root().is_none() {
            self.error = Some("Open a folder first (Cmd-Shift-O) to go to its files.".into());
            cx.notify();
            return;
        }
        // The list on screen may be a moment old; a fresh one is on its way
        // for the next time.
        let files = self.project.read(cx).files();
        self.project.update(cx, |project, cx| project.reindex(cx));
        self.show_picker(cx.new(|cx| Picker::files(files, cx)), window, cx);
    }

    fn go_to_line(&mut self, _: &GoToLine, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker.take().is_some() {
            self.focus_tab(window, cx);
            cx.notify();
            return;
        }
        if let Some(editor) = self.active_editor(cx) {
            let line_count = editor.read(cx).buffer().line_count();
            self.show_picker(cx.new(|cx| Picker::line(line_count, cx)), window, cx);
        }
    }

    fn show_picker(&mut self, picker: Entity<Picker>, window: &mut Window, cx: &mut Context<Self>) {
        cx.subscribe_in(&picker, window, |this, _, event, window, cx| {
            this.picker = None;
            match event {
                PickerEvent::Dismissed => {
                    this.naming = None;
                    this.choosing = None;
                }
                PickerEvent::Chosen(index) => this.chosen(*index, window, cx),
                PickerEvent::OpenFile(path) => {
                    let root = this.project.read(cx).root().map(Path::to_path_buf);
                    let for_chat = matches!(this.choosing.take(), Some(Choosing::ChatFile));
                    match root {
                        // The file was picked for the assistant, not to be opened.
                        Some(root) if for_chat => {
                            this.ai_panel.update(cx, |panel, cx| panel.attach(root.join(path), cx));
                            this.ai_panel.read(cx).focus_input(window, cx);
                            cx.notify();
                            return;
                        }
                        Some(root) => this.open_path(&root.join(path), window, cx),
                        None => {}
                    }
                }
                PickerEvent::GoTo { line, column } => {
                    if let Some(editor) = this.active_editor(cx) {
                        editor.update(cx, |editor, cx| editor.go_to(*line, *column, cx));
                    }
                }
                PickerEvent::Named(name) => this.named(name, window, cx),
            }
            this.focus_tab(window, cx);
            cx.notify();
        })
        .detach();
        window.focus(&picker.focus_handle(cx));
        self.picker = Some(picker);
        self.error = None;
        cx.notify();
    }

    /// Cmd-K: rewrite the selection by instruction.
    fn edit_inline(&mut self, _: &InlineEdit, window: &mut Window, cx: &mut Context<Self>) {
        self.inline_edit.update(cx, |bar, cx| bar.open(window, cx));
    }

    /// One of the choices in the pop-up was taken.
    fn chosen(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        match self.choosing.take() {
            Some(Choosing::RecentFolder(folders)) => {
                if let Some(folder) = folders.get(index) {
                    self.switch_folder(folder.clone(), window, cx);
                }
            }
            Some(Choosing::CodeActions(actions)) => {
                if let Some(action) = actions.get(index) {
                    self.language_servers
                        .update(cx, |servers, cx| servers.apply_code_action(action, cx));
                }
            }
            Some(Choosing::ChatFile) | None => {}
        }
    }

    /// Cmd-Period: what the language server can do about the code at the
    /// cursor, as a list to pick from.
    fn quick_fix(&mut self, _: &QuickFix, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.active_editor(cx) else {
            return;
        };
        let actions = self
            .language_servers
            .update(cx, |servers, cx| servers.code_actions(&editor, cx));
        cx.spawn_in(window, async move |this, cx| {
            let actions = actions.await;
            this.update_in(cx, |this, window, cx| {
                if actions.is_empty() {
                    this.error = Some("The language server has nothing to offer here.".into());
                    cx.notify();
                    return;
                }
                let titles = actions.iter().map(|action| action.title.clone()).collect();
                this.show_picker(cx.new(|cx| Picker::choices(titles, "What to do…", cx)), window, cx);
                this.choosing = Some(Choosing::CodeActions(actions));
            })
            .ok();
        })
        .detach();
    }

    /// Shift-F12: everywhere the name at the cursor is used, listed in the
    /// side bar.
    fn find_references(&mut self, _: &FindReferences, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.active_editor(cx) else {
            return;
        };
        let found = self
            .language_servers
            .update(cx, |servers, cx| servers.references(&editor, cx));
        cx.spawn_in(window, async move |this, cx| {
            let found = found.await;
            this.update_in(cx, |this, _, cx| {
                let Some((name, uses)) = found.filter(|(_, uses)| !uses.matches.is_empty()) else {
                    this.error = Some("The language server found no uses of this.".into());
                    cx.notify();
                    return;
                };
                let label = match uses.matches.len() {
                    1 => format!("1 use of {name}"),
                    count => format!("{count} uses of {name}"),
                };
                this.search_panel
                    .update(cx, |panel, cx| panel.show_results(label, uses, cx));
                this.side_bar = SideBar::Search;
                this.side_bar_visible = true;
                this.error = None;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Cmd-Shift-Period: hands the problem under the cursor to the assistant.
    fn fix_with_ai(&mut self, _: &FixWithAi, _: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.active_editor(cx) else {
            return;
        };
        let request = {
            let editor = editor.read(cx);
            let project = self.project.read(cx);
            editor.diagnostic_at_cursor().map(|problem| {
                let file = match editor.buffer().path() {
                    Some(path) => project.display_path(path),
                    None => "this file".to_string(),
                };
                let line = editor.buffer().offset_to_position(problem.range.start).line + 1;
                format!("Fix this problem in {file}, line {line}:\n{}", problem.message)
            })
        };
        let Some(request) = request else {
            self.error = Some("Put the cursor on an underlined problem first (F8 goes to the next one).".into());
            cx.notify();
            return;
        };
        self.ai_panel_visible = true;
        self.ai_panel.update(cx, |panel, cx| panel.ask(&request, cx));
        cx.notify();
    }

    /// F2: rename what the cursor is on, everywhere it is used.
    fn rename_symbol(&mut self, _: &RenameSymbol, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker.take().is_some() {
            self.focus_tab(window, cx);
            cx.notify();
            return;
        }
        let Some(editor) = self.active_editor(cx) else {
            return;
        };
        if !self.language_servers.read(cx).can_rename(&editor) {
            self.error = Some("Renaming needs a language server, and none is running for this file.".into());
            cx.notify();
            return;
        }
        let current = {
            let editor = editor.read(cx);
            let buffer = editor.buffer();
            buffer.slice(buffer.word_range(editor.selected_range().end))
        };
        if current.trim().is_empty() {
            return;
        }
        let hint = format!("Enter renames {current} everywhere it is used");
        self.ask_name(Naming::Symbol, &current, hint, window, cx);
    }

    /// A path as the user knows it: inside the open folder, or "the folder"
    /// for the open folder itself.
    fn shown(&self, path: &Path, cx: &App) -> String {
        let project = self.project.read(cx);
        match project.root() {
            Some(root) if root == path => project.name().unwrap_or_default(),
            _ => project.display_path(path),
        }
    }

    /// Asks for a name in the pop-up; `named` gets the answer.
    fn ask_name(
        &mut self,
        naming: Naming,
        current: &str,
        hint: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_picker(cx.new(|cx| Picker::name(current, hint, cx)), window, cx);
        self.naming = Some(naming);
    }

    /// A name was entered in the pop-up.
    fn named(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let outcome = match self.naming.take() {
            None => Ok(()),
            Some(Naming::Symbol) => {
                self.rename_to(name, window, cx);
                Ok(())
            }
            Some(Naming::NewFile(folder)) => self.create_file(&folder, name, window, cx),
            Some(Naming::NewFolder(folder)) => self.create_folder(&folder, name, cx),
            Some(Naming::Path(path)) => self.rename_path(&path, name, cx),
        };
        self.error = outcome.err().map(SharedString::from);
        cx.notify();
    }

    fn create_file(
        &mut self,
        folder: &Path,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let path = child_path(folder, name)?;
        if path.exists() {
            return Err(format!("{} already exists.", self.shown(&path, cx)));
        }
        // The name may lead through folders that do not exist yet.
        let created = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::File::create_new(&path).map(|_| ()));
        created.map_err(|cause| format!("Could not create {name}: {cause}"))?;
        self.show_in_tree(&path, cx);
        self.open_path(&path, window, cx);
        Ok(())
    }

    fn create_folder(&mut self, folder: &Path, name: &str, cx: &mut Context<Self>) -> Result<(), String> {
        let path = child_path(folder, name)?;
        if path.exists() {
            return Err(format!("{} already exists.", self.shown(&path, cx)));
        }
        std::fs::create_dir_all(&path).map_err(|cause| format!("Could not create {name}: {cause}"))?;
        self.show_in_tree(&path, cx);
        Ok(())
    }

    /// Refreshes the tree with the folders leading to `path` opened.
    fn show_in_tree(&mut self, path: &Path, cx: &mut Context<Self>) {
        let root = self.project.read(cx).root().map(Path::to_path_buf);
        self.file_tree.update(cx, |tree, cx| {
            let within = |folder: &&Path| root.as_deref().is_some_and(|root| folder.starts_with(root) && *folder != root);
            for folder in path.ancestors().skip(1).take_while(within) {
                tree.expand(folder, cx);
            }
        });
        self.refresh_files(cx);
    }

    /// Gives a file or folder another name in the folder it is in. Tabs on
    /// it, or on files inside it, follow.
    fn rename_path(&mut self, path: &Path, name: &str, cx: &mut Context<Self>) -> Result<(), String> {
        let folder = path.parent().ok_or("That cannot be renamed.")?;
        let target = child_path(folder, name)?;
        if target.parent() != Some(folder) {
            return Err("A name cannot contain a slash; to move a file, drag it in the Finder.".into());
        }
        // Renaming onto something that exists would replace it without a trace.
        if target.exists() {
            return Err(format!("{} already exists.", self.shown(&target, cx)));
        }
        std::fs::rename(path, &target).map_err(|cause| format!("Could not rename: {cause}"))?;
        for editor in self.project.read(cx).tabs().to_vec() {
            let moved = editor.read(cx).buffer().path().and_then(|open| {
                let inside = open.strip_prefix(path).ok()?;
                Some(if inside.as_os_str().is_empty() { target.clone() } else { target.join(inside) })
            });
            if let Some(moved) = moved {
                editor.update(cx, |editor, cx| editor.file_moved(&moved, cx));
            }
        }
        self.refresh_files(cx);
        self.save_session(cx);
        Ok(())
    }

    /// Moves a file or folder to the Trash, after asking. Tabs on it close,
    /// unless they hold changes that are not saved anywhere else.
    fn delete_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.shown(&path, cx);
        let detail = if path.is_dir() {
            "The folder and everything in it go to the Trash, where they can be put back from."
        } else {
            "The file goes to the Trash, where it can be put back from."
        };
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Move {shown} to the Trash?"),
            Some(detail),
            &["Move to Trash", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            this.update_in(cx, |this, _, cx| {
                if let Err(reason) = (this.trash)(&path) {
                    this.error = Some(format!("Could not move {shown} to the Trash: {reason}").into());
                    cx.notify();
                    return;
                }
                this.error = None;
                this.project.update(cx, |project, cx| {
                    let gone = |editor: &Entity<Editor>, cx: &App| {
                        let buffer = editor.read(cx).buffer();
                        buffer.path().is_some_and(|open| open.starts_with(&path)) && !buffer.is_dirty()
                    };
                    while let Some(index) = project.tabs().iter().position(|tab| gone(tab, cx)) {
                        project.close(index, cx);
                    }
                });
                this.refresh_files(cx);
            })
            .ok();
        })
        .detach();
    }

    fn rename_to(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.active_editor(cx) else {
            return;
        };
        let renamed = self
            .language_servers
            .update(cx, |servers, cx| servers.rename(&editor, name, cx));
        cx.spawn_in(window, async move |this, cx| {
            let outcome = renamed.await;
            this.update_in(cx, |this, window, cx| {
                this.error = match outcome {
                    Ok(0) => Some("The language server found nothing to rename here.".into()),
                    Ok(_) => None,
                    Err(reason) => Some(format!("Could not rename: {reason}").into()),
                };
                this.focus_tab(window, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Ctrl-Minus: back to where "go to definition" was asked from.
    fn go_back(&mut self, _: &GoBack, window: &mut Window, cx: &mut Context<Self>) {
        self.language_servers
            .update(cx, |servers, cx| servers.go_back(cx));
        self.focus_tab(window, cx);
    }

    fn find(&mut self, _: &Find, window: &mut Window, cx: &mut Context<Self>) {
        self.open_find_bar(false, window, cx);
    }

    fn find_and_replace(&mut self, _: &FindAndReplace, window: &mut Window, cx: &mut Context<Self>) {
        self.open_find_bar(true, window, cx);
    }

    fn open_find_bar(&mut self, with_replace: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_editor(cx).is_some() {
            self.find_bar
                .update(cx, |bar, cx| bar.open(with_replace, window, cx));
        }
    }

    fn find_next(&mut self, _: &FindNext, _: &mut Window, cx: &mut Context<Self>) {
        self.find_bar.update(cx, |bar, cx| bar.step(true, cx));
    }

    fn find_previous(&mut self, _: &FindPrevious, _: &mut Window, cx: &mut Context<Self>) {
        self.find_bar.update(cx, |bar, cx| bar.step(false, cx));
    }

    fn quit(&mut self, _: &Quit, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm_discard_all(window, cx, |_, _, cx| cx.quit());
    }

    fn update_title(&self, window: &mut Window, cx: &App) {
        let project = self.project.read(cx);
        let file = project
            .active_editor()
            .map(|editor| tab_title(editor.read(cx).buffer()));
        let parts = [file, project.name(), Some("geckon".to_string())];
        let title: Vec<String> = parts.into_iter().flatten().collect();
        window.set_window_title(&title.join(" — "));
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let project = self.project.read(cx);
        let active = project.active_index();
        let tabs: Vec<_> = project
            .tabs()
            .iter()
            .enumerate()
            .map(|(index, editor)| {
                let buffer = editor.read(cx).buffer();
                let is_active = active == Some(index);
                let (to_show, to_close) = (editor.clone(), editor.clone());
                div()
                    .id(("tab", index))
                    .h_full()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_2()
                    .pl_3()
                    .pr_2()
                    .border_r_1()
                    .border_color(rgb(BORDER))
                    .cursor_pointer()
                    .text_color(rgb(if is_active { ACTIVE_TAB_TEXT } else { TAB_TEXT }))
                    .when(is_active, |this| this.bg(rgb(BACKGROUND)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.project.update(cx, |project, cx| {
                            if let Some(index) = project.tabs().iter().position(|tab| *tab == to_show) {
                                project.activate(index, cx);
                            }
                        });
                        this.focus_tab(window, cx);
                    }))
                    .child(tab_title(buffer))
                    .child(
                        div()
                            .id(("close-tab", index))
                            .w(px(16.))
                            .flex()
                            .justify_center()
                            .rounded_sm()
                            .hover(|style| style.bg(rgb(HOVER)))
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                // Closing a tab is not also a click on the tab.
                                cx.stop_propagation();
                                this.close_tab(to_close.clone(), window, cx);
                            }))
                            // A changed file shows a dot where the cross would be.
                            .child(if buffer.is_dirty() { "●" } else { "×" }),
                    )
            })
            .collect();
        div()
            .id("tabs")
            .h(px(32.))
            .flex_none()
            .flex()
            .overflow_x_scroll()
            .bg(rgb(TAB_BAR))
            .border_b_1()
            .border_color(rgb(BORDER))
            .text_size(px(12.))
            .children(tabs)
    }
}

/// A folder as it is listed among those opened lately: its name, then
/// where it is, with the home folder written as `~`.
fn recent_label(folder: &Path) -> String {
    let name = folder.file_name().unwrap_or(folder.as_os_str()).to_string_lossy();
    let parent = folder.parent().unwrap_or(folder);
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let shown = match home.as_deref().and_then(|home| parent.strip_prefix(home).ok()) {
        Some(inside) if inside.as_os_str().is_empty() => "~".to_string(),
        Some(inside) => format!("~/{}", inside.display()),
        None => parent.display().to_string(),
    };
    format!("{name}  —  {shown}")
}

/// The path of something named `name` in `folder`. The name may lead through
/// folders, but not out of `folder` or to nowhere.
fn child_path(folder: &Path, name: &str) -> Result<PathBuf, String> {
    let name = name.trim();
    let mut path = folder.to_path_buf();
    let mut parts = 0;
    for part in Path::new(name).components() {
        match part {
            std::path::Component::Normal(part) => {
                path.push(part);
                parts += 1;
            }
            std::path::Component::CurDir => {}
            _ => return Err(format!("{name} is not a name inside this folder.")),
        }
    }
    if parts == 0 {
        return Err("A name is needed.".to_string());
    }
    Ok(path)
}

/// A word in the status bar that shows whether a panel is open and, when
/// clicked, opens or closes it.
fn panel_switch(id: &'static str, label: &'static str, is_open: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex_none()
        .cursor_pointer()
        .text_color(rgb(if is_open { ACTIVE_TAB_TEXT } else { TAB_TEXT }))
        .hover(|style| style.text_color(rgb(0x61afef)))
        .child(label)
}

/// The name a tab goes by.
fn tab_title(buffer: &Buffer) -> String {
    match buffer.path() {
        Some(path) => path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy()
            .into_owned(),
        None => "untitled".to_string(),
    }
}

fn open_error(path: &Path, cause: &io::Error) -> SharedString {
    format!("Could not open {}: {cause}", path.display()).into()
}

impl Focusable for Workspace {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Workspace {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let project = self.project.read(cx);
        let has_folder = project.root().is_some();
        let editor = project.active_editor().cloned();
        let server_status = self.language_servers.read(cx).status(cx);
        let mut problem = None;
        let mut completion = None;
        let mut hover = None;
        let status = match &editor {
            Some(editor) => {
                let editor = editor.read(cx);
                let buffer = editor.buffer();
                let (line, column) = editor.cursor_line_and_column();
                let mut file = match buffer.path() {
                    Some(path) => project.display_path(path),
                    None => "untitled".to_string(),
                };
                if buffer.is_dirty() {
                    file.push_str(" ●");
                }
                // The problem under the cursor, in one line.
                problem = editor.diagnostic_at_cursor().map(|problem| {
                    let message = problem.message.lines().next().unwrap_or_default().to_string();
                    (message, problem.severity.color())
                });
                completion = editor.completion_view();
                // Documentation gives way to the completion menu.
                hover = editor.hover_view().filter(|_| completion.is_none());
                let mut parts = Vec::new();
                match editor.problem_counts() {
                    (0, 0) => {}
                    (errors, warnings) => parts.push(format!("✕ {errors}  ⚠ {warnings}")),
                }
                parts.extend(server_status);
                parts.push(format!("Ln {line}, Col {column}"));
                parts.push(format!("{} lines", buffer.line_count()));
                parts.push(buffer.language_name().unwrap_or("Plain text").to_string());
                (file, parts.join("  ·  "))
            }
            None => (project.name().unwrap_or_default(), String::new()),
        };
        let completion = completion.map(|menu| {
            let rows = menu.rows.into_iter().enumerate().map(|(row, (label, detail))| {
                div()
                    .h(px(22.))
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_2()
                    .when(row == menu.selected, |this| this.bg(rgb(0x2c313a)))
                    .child(div().flex_none().child(label))
                    .child(div().truncate().text_color(rgb(TAB_TEXT)).child(detail))
            });
            div()
                .absolute()
                .left(menu.origin.x)
                .top(menu.origin.y)
                .w(px(420.))
                .flex()
                .flex_col()
                .rounded_md()
                .border_1()
                .border_color(rgb(0x3a3d44))
                .bg(rgb(0x232428))
                .shadow_lg()
                .overflow_hidden()
                .font_family("Menlo")
                .text_size(px(12.))
                .text_color(rgb(ACTIVE_TAB_TEXT))
                .children(rows)
        });
        let branch = project.branch().map(|branch| format!("⎇ {branch}"));

        let recent = if editor.is_none() { self.other_recent_folders(cx) } else { Vec::new() };
        let center = match editor {
            Some(editor) => div()
                .flex_1()
                .overflow_hidden()
                .child(editor)
                .into_any_element(),
            None => div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_1()
                .text_size(px(13.))
                .text_color(rgb(TAB_TEXT))
                .child("No file is open")
                .child("Cmd-O opens a file, Cmd-Shift-O a folder, Cmd-N starts a new file")
                // The folders opened lately, a click away.
                .children((!recent.is_empty()).then(|| {
                    div()
                        .mt_4()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_1()
                        .child("Recent folders")
                        .children(recent.into_iter().take(6).enumerate().map(|(index, folder)| {
                            div()
                                .id(("recent-folder", index))
                                .cursor_pointer()
                                .text_color(rgb(0x61afef))
                                .hover(|style| style.text_color(rgb(ACTIVE_TAB_TEXT)))
                                .child(recent_label(&folder))
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.switch_folder(folder.clone(), window, cx)
                                }))
                        }))
                }))
                .into_any_element(),
        };
        let tabs = self.render_tabs(cx);
        let side_bar_shown = has_folder && self.side_bar_visible;
        let terminal = self.terminal.clone().filter(|_| self.terminal_visible);
        let terminal_shown = terminal.is_some();
        let find_bar = self
            .find_bar
            .read(cx)
            .is_open()
            .then(|| self.find_bar.clone());
        let inline_edit = self
            .inline_edit
            .read(cx)
            .is_open()
            .then(|| self.inline_edit.clone());

        div()
            .key_context("Workspace")
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(BACKGROUND))
            .on_action(cx.listener(Self::new_file))
            .on_action(cx.listener(Self::open_file))
            .on_action(cx.listener(Self::open_folder))
            .on_action(cx.listener(Self::save))
            .on_action(cx.listener(Self::save_as))
            .on_action(cx.listener(Self::save_all))
            .on_action(cx.listener(Self::close_active_tab))
            .on_action(cx.listener(Self::next_tab))
            .on_action(cx.listener(Self::previous_tab))
            .on_action(cx.listener(Self::toggle_file_tree))
            .on_action(cx.listener(Self::toggle_ai_panel))
            .on_action(cx.listener(Self::quick_open))
            .on_action(cx.listener(Self::go_to_line))
            .on_action(cx.listener(Self::find))
            .on_action(cx.listener(Self::find_and_replace))
            .on_action(cx.listener(Self::find_next))
            .on_action(cx.listener(Self::find_previous))
            .on_action(cx.listener(Self::find_in_files))
            .on_action(cx.listener(Self::edit_inline))
            .on_action(cx.listener(Self::go_back))
            .on_action(cx.listener(Self::rename_symbol))
            .on_action(cx.listener(Self::open_settings))
            .on_action(cx.listener(Self::toggle_terminal))
            .on_action(cx.listener(Self::quick_fix))
            .on_action(cx.listener(Self::find_references))
            .on_action(cx.listener(Self::fix_with_ai))
            .on_action(cx.listener(Self::open_recent))
            .on_action(cx.listener(Self::quit))
            .on_mouse_move(cx.listener(Self::drag_panel_edge))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.release_panel_edge(window, cx)),
            )
            .child(
                div()
                    .flex_1()
                    .overflow_hidden()
                    .flex()
                    .flex_row()
                    .when(side_bar_shown, |this| {
                        let side_bar = div().w(self.side_bar_width).h_full().flex_none();
                        this.child(match self.side_bar {
                            SideBar::Files => side_bar.child(self.file_tree.clone()),
                            SideBar::Search => side_bar.child(self.search_panel.clone()),
                        })
                    })
                    .child(
                        div()
                            .flex_1()
                            .h_full()
                            .overflow_hidden()
                            .flex()
                            .flex_col()
                            .child(tabs)
                            .children(find_bar)
                            .children(inline_edit)
                            .child(center)
                            .children(terminal.map(|terminal| {
                                div()
                                    .h(self.terminal_height)
                                    .flex_none()
                                    .border_t_1()
                                    .border_color(rgb(BORDER))
                                    .child(terminal)
                            })),
                    )
                    .when(self.ai_panel_visible, |this| {
                        this.child(
                            div()
                                .w(self.ai_panel_width)
                                .h_full()
                                .flex_none()
                                .child(self.ai_panel.clone()),
                        )
                    }),
            )
            .child(
                div()
                    .h(px(STATUS_BAR_HEIGHT))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .px_3()
                    .bg(rgb(STATUS_BAR))
                    .text_size(px(12.))
                    .text_color(rgb(STATUS_TEXT))
                    .child(
                        div()
                            .flex()
                            .gap_4()
                            .overflow_hidden()
                            .children(has_folder.then(|| {
                                panel_switch("toggle-side-bar", "Files", self.side_bar_visible).on_click(
                                    cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.toggle_panel(Panel::SideBar, window, cx)
                                    }),
                                )
                            }))
                            .children(branch.map(|branch| div().flex_none().child(branch)))
                            .child(match (self.error.clone(), problem) {
                                (Some(error), _) => div().text_color(rgb(STATUS_ERROR)).child(error),
                                // A problem comes with a way to hand it to the assistant.
                                (None, Some((message, color))) => div()
                                    .flex()
                                    .gap_3()
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .id("fix-with-ai")
                                            .flex_none()
                                            .cursor_pointer()
                                            .text_color(rgb(0x61afef))
                                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                                this.fix_with_ai(&FixWithAi, window, cx)
                                            }))
                                            .child("Fix with AI"),
                                    )
                                    .child(div().truncate().text_color(rgb(color)).child(message)),
                                (None, None) => div().truncate().child(status.0),
                            }),
                    )
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .gap_4()
                            .child(status.1)
                            .child(panel_switch("toggle-terminal", "Terminal", terminal_shown).on_click(
                                cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.toggle_panel(Panel::Terminal, window, cx)
                                }),
                            ))
                            .child(panel_switch("toggle-ai-panel", "AI", self.ai_panel_visible).on_click(
                                cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.toggle_panel(Panel::Ai, window, cx)
                                }),
                            )),
                    ),
            )
            .children(side_bar_shown.then(|| self.panel_edge(Panel::SideBar, cx)))
            .children(self.ai_panel_visible.then(|| self.panel_edge(Panel::Ai, cx)))
            .children(terminal_shown.then(|| self.panel_edge(Panel::Terminal, cx)))
            .children(completion)
            .children(hover.map(|(origin, text)| {
                div()
                    .absolute()
                    .left(origin.x)
                    .top(origin.y)
                    .max_w(px(640.))
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(0x3a3d44))
                    .bg(rgb(0x232428))
                    .shadow_lg()
                    .font_family("Menlo")
                    .text_size(px(12.))
                    .text_color(rgb(ACTIVE_TAB_TEXT))
                    .child(text)
            }))
            .children(self.picker.clone())
    }
}

#[cfg(test)]
mod tests {
    use gpui::{TestAppContext, VisualTestContext, WindowHandle, point};

    use super::*;
    use crate::project::testing::TempProject;

    fn open(path: &Path, cx: &mut TestAppContext) -> WindowHandle<Workspace> {
        cx.update(|cx| {
            crate::editor::bind_keys(cx);
            bind_keys(cx);
        });
        let path = path.to_path_buf();
        let window = cx.add_window(|window, cx| Workspace::new(Some(path), window, cx));
        cx.run_until_parked();
        window
    }

    /// The titles of the tabs, with the one on screen in brackets and a star
    /// on those with unsaved changes.
    fn tabs(window: WindowHandle<Workspace>, cx: &mut TestAppContext) -> Vec<String> {
        window
            .update(cx, |workspace, _, cx| {
                let project = workspace.project.read(cx);
                let active = project.active_index();
                let tabs = project.tabs().iter().enumerate();
                tabs.map(|(index, editor)| {
                    let buffer = editor.read(cx).buffer();
                    let star = if buffer.is_dirty() { "*" } else { "" };
                    let title = format!("{}{star}", tab_title(buffer));
                    if active == Some(index) { format!("[{title}]") } else { title }
                })
                .collect()
            })
            .unwrap()
    }

    #[gpui::test]
    fn files_open_in_tabs_that_can_be_switched_and_closed(cx: &mut TestAppContext) {
        let folder = TempProject::new(&[("a.rs", "fn a() {}"), ("b.rs", "fn b() {}")]);
        let window = open(&folder.root, cx);
        assert_eq!(tabs(window, cx), Vec::<String>::new());

        window
            .update(cx, |workspace, window, cx| {
                workspace.open_path(&folder.path("a.rs"), window, cx);
                workspace.open_path(&folder.path("b.rs"), window, cx);
            })
            .unwrap();
        assert_eq!(tabs(window, cx), ["a.rs", "[b.rs]"]);

        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.simulate_keystrokes("ctrl-tab");
        assert_eq!(tabs(window, &mut cx), ["[a.rs]", "b.rs"]);
        // Typing lands in the tab on screen.
        cx.simulate_input("x");
        assert_eq!(tabs(window, &mut cx), ["[a.rs*]", "b.rs"]);
        cx.simulate_keystrokes("cmd-s");
        assert_eq!(tabs(window, &mut cx), ["[a.rs]", "b.rs"]);
        assert_eq!(folder.read("a.rs"), "xfn a() {}");

        cx.simulate_keystrokes("cmd-w");
        assert_eq!(tabs(window, &mut cx), ["[b.rs]"]);
        cx.simulate_keystrokes("cmd-w");
        assert_eq!(tabs(window, &mut cx), Vec::<String>::new());
        // With no tab the shortcuts still reach the workspace.
        cx.simulate_keystrokes("cmd-n");
        assert_eq!(tabs(window, &mut cx), ["[untitled]"]);
    }

    #[gpui::test]
    fn a_file_is_reached_by_typing_part_of_its_name(cx: &mut TestAppContext) {
        let lines = "line\n".repeat(50);
        let folder = TempProject::new(&[("src/main.rs", &lines), ("src/lib.rs", ""), ("README.md", "")]);
        let window = open(&folder.root, cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);

        cx.simulate_keystrokes("cmd-p");
        cx.simulate_input("mai");
        cx.simulate_keystrokes("enter");
        assert_eq!(tabs(window, &mut cx), ["[main.rs]"]);
        // The pop-up is gone and the keyboard is in the file.
        cx.simulate_input("x");
        assert_eq!(tabs(window, &mut cx), ["[main.rs*]"]);

        // Down moves through the matches and wraps; Escape leaves things as
        // they were.
        cx.simulate_keystrokes("cmd-p");
        cx.simulate_input("rs");
        cx.simulate_keystrokes("down down enter");
        assert_eq!(tabs(window, &mut cx), ["main.rs*", "[lib.rs]"]);
        cx.simulate_keystrokes("cmd-p escape");
        assert_eq!(tabs(window, &mut cx).len(), 2);
        assert!(window.update(&mut cx, |workspace, _, _| workspace.picker.is_none()).unwrap());

        cx.simulate_keystrokes("ctrl-shift-tab ctrl-g");
        cx.simulate_input("12:3");
        cx.simulate_keystrokes("enter");
        let position = window
            .update(&mut cx, |workspace, _, cx| {
                workspace.active_editor(cx).unwrap().read(cx).cursor_line_and_column()
            })
            .unwrap();
        assert_eq!(position, (12, 3));
    }

    fn file_text(window: WindowHandle<Workspace>, cx: &mut TestAppContext) -> String {
        window
            .update(cx, |workspace, _, cx| workspace.active_editor(cx).unwrap().read(cx).text())
            .unwrap()
    }

    fn selection(window: WindowHandle<Workspace>, cx: &mut TestAppContext) -> std::ops::Range<usize> {
        window
            .update(cx, |workspace, _, cx| {
                workspace.active_editor(cx).unwrap().read(cx).selected_range()
            })
            .unwrap()
    }

    #[gpui::test]
    fn text_is_found_as_it_is_typed_and_replaced(cx: &mut TestAppContext) {
        let folder = TempProject::new(&[("a.txt", "one two\nTwo three two\n")]);
        let window = open(&folder.path("a.txt"), cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let count = |cx: &mut VisualTestContext| {
            window
                .update(cx, |workspace, _, cx| workspace.find_bar.read(cx).count_label())
                .unwrap()
        };

        cx.simulate_keystrokes("cmd-f");
        cx.simulate_input("two");
        assert_eq!(count(&mut cx), "1 of 3");
        assert_eq!(selection(window, &mut cx), 4..7);
        // Enter goes on, Shift-Enter back, and both wrap around.
        cx.simulate_keystrokes("enter enter enter");
        assert_eq!(selection(window, &mut cx), 4..7);
        cx.simulate_keystrokes("shift-enter");
        assert_eq!(selection(window, &mut cx), 18..21);
        // A capital letter makes the search exact.
        cx.simulate_keystrokes("cmd-a");
        cx.simulate_input("Two");
        assert_eq!(count(&mut cx), "1 of 1");

        // Replace the match the search stands on, which is the one after the
        // cursor rather than the first in the file. Then replace the rest.
        cx.simulate_keystrokes("cmd-alt-f");
        cx.simulate_input("two");
        cx.simulate_keystrokes("tab");
        cx.simulate_input("2");
        cx.simulate_keystrokes("enter");
        assert_eq!(file_text(window, &mut cx), "one two\n2 three two\n");
        assert_eq!(count(&mut cx), "2 of 2");
        window
            .update(&mut cx, |workspace, _, cx| {
                workspace.find_bar.update(cx, |bar, cx| bar.replace_all(cx))
            })
            .unwrap();
        assert_eq!(file_text(window, &mut cx), "one 2\n2 three 2\n");
        assert_eq!(count(&mut cx), "No results");
        // Replacing everything is one step to undo.
        cx.simulate_keystrokes("escape cmd-z");
        assert_eq!(file_text(window, &mut cx), "one two\n2 three two\n");

        // Escape has closed the bar and typing is back in the file.
        assert!(!window.update(&mut cx, |workspace, _, cx| workspace.find_bar.read(cx).is_open()).unwrap());
        cx.simulate_keystrokes("cmd-up");
        cx.simulate_input("x");
        assert!(file_text(window, &mut cx).starts_with("xone"));
    }

    #[gpui::test]
    fn a_search_result_opens_its_file_at_the_match(cx: &mut TestAppContext) {
        let folder = TempProject::new(&[
            ("src/a.rs", "fn first() {}\n"),
            ("src/b.rs", "// one\n    let wanted_name = 1;\n"),
        ]);
        let window = open(&folder.root, cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);

        cx.simulate_keystrokes("cmd-shift-f");
        cx.simulate_input("wanted");
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        assert_eq!(tabs(window, &mut cx), ["[b.rs]"]);
        assert_eq!(selection(window, &mut cx), 15..21);
        // The keyboard is in the file, on the match.
        cx.simulate_input("x");
        assert!(file_text(window, &mut cx).contains("let x_name"));
    }

    #[gpui::test]
    fn the_next_launch_reopens_the_folder_and_its_tabs(cx: &mut TestAppContext) {
        let folder = TempProject::new(&[("a.rs", ""), ("b.rs", ""), ("c.rs", "")]);
        let state = TempProject::new(&[]);
        let session_file = state.path("session.json");
        let launch = |path: Option<PathBuf>, cx: &mut TestAppContext| {
            let session_file = Some(session_file.clone());
            let window = cx.add_window(|window, cx| {
                Workspace::with_session(path, session_file, window, cx)
            });
            cx.run_until_parked();
            window
        };

        let first = launch(Some(folder.root.clone()), cx);
        first
            .update(cx, |workspace, window, cx| {
                for name in ["a.rs", "b.rs", "c.rs"] {
                    workspace.open_path(&folder.path(name), window, cx);
                }
                workspace.project.update(cx, |project, cx| {
                    project.close(2, cx);
                    project.activate(0, cx);
                    // An untitled tab has nothing to come back to.
                    project.add(Buffer::new(), cx);
                    project.activate(0, cx);
                });
            })
            .unwrap();
        cx.run_until_parked();
        std::fs::remove_file(folder.path("b.rs")).unwrap();

        // A launch without a path picks up where the last one left off,
        // minus the file that has been deleted since.
        let second = launch(None, cx);
        assert_eq!(tabs(second, cx), ["[a.rs]"]);
        let root = second
            .update(cx, |workspace, _, cx| workspace.project.read(cx).root().map(Path::to_path_buf))
            .unwrap();
        assert_eq!(root, Some(folder.root.clone()));
    }

    /// Lets the app run until `done` holds. Requests to the model go through
    /// a real socket, so the test executor alone cannot wait for them.
    fn wait_until(cx: &mut VisualTestContext, mut done: impl FnMut(&mut VisualTestContext) -> bool) {
        for _ in 0..500 {
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("timed out");
    }

    #[gpui::test]
    fn the_selection_is_rewritten_in_place_by_instruction(cx: &mut TestAppContext) {
        use crate::ai::testing::{serve, test_client, text_response};
        let folder = TempProject::new(&[("a.rs", "fn a() {\n    old();\n}\n")]);
        let (url, server) = serve(vec![
            text_response("    first();"),
            text_response("```rust\n    second();\n```"),
        ]);
        let window = open(&folder.path("a.rs"), cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let reviewing = |cx: &mut VisualTestContext| {
            window
                .update(cx, |workspace, _, cx| workspace.inline_edit.read(cx).is_reviewing())
                .unwrap()
        };
        window
            .update(&mut cx, |workspace, _, cx| {
                workspace
                    .inline_edit
                    .update(cx, |bar, _| bar.connect_with(move || Some(test_client(url.clone()))));
            })
            .unwrap();

        // With nothing selected the cursor's line is what gets rewritten.
        cx.simulate_keystrokes("down cmd-k");
        cx.simulate_input("rename");
        cx.simulate_keystrokes("enter");
        wait_until(&mut cx, reviewing);
        assert_eq!(file_text(window, &mut cx), "fn a() {\n    first();\n}\n");
        // Escape takes the change back and returns to the file.
        cx.simulate_keystrokes("escape");
        assert_eq!(file_text(window, &mut cx), "fn a() {\n    old();\n}\n");
        cx.simulate_input("x");
        assert!(file_text(window, &mut cx).contains("x"));
        cx.simulate_keystrokes("backspace");

        cx.simulate_keystrokes("cmd-k");
        cx.simulate_input("again");
        cx.simulate_keystrokes("enter");
        wait_until(&mut cx, reviewing);
        cx.simulate_keystrokes("enter");
        assert_eq!(file_text(window, &mut cx), "fn a() {\n    second();\n}\n");
        assert!(!window.update(&mut cx, |workspace, _, cx| workspace.inline_edit.read(cx).is_open()).unwrap());

        // The model was shown the file, the passage and the instruction.
        let requests = server.join().unwrap();
        let body: serde_json::Value =
            serde_json::from_str(requests[0].split_once("\r\n\r\n").unwrap().1).unwrap();
        let blocks = body["messages"][0]["content"].as_array().unwrap();
        // No folder is open here, so the file goes by its full path.
        let file = blocks[0]["text"].as_str().unwrap();
        assert!(file.starts_with("<file path=\"/") && file.contains("a.rs\">\nfn a() {"), "{file}");
        assert_eq!(blocks[1]["text"], "<passage lines=\"2-2\">\n    old();\n</passage>");
        assert_eq!(blocks[2]["text"], "rename");
        assert!(body.get("tools").is_none());
    }

    #[gpui::test]
    fn the_completion_menu_is_drawn_over_the_file_and_tab_accepts(cx: &mut TestAppContext) {
        use crate::editor::{Completion, Diagnostic, Severity};
        let folder = TempProject::new(&[("a.rs", "fn main() {\n    pri\n}\n")]);
        let window = open(&folder.path("a.rs"), cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let editor = window
            .update(&mut cx, |workspace, _, cx| workspace.active_editor(cx).unwrap())
            .unwrap();
        editor.update(&mut cx, |editor, cx| {
            editor.go_to(2, 8, cx);
            let offer = |label: &str| Completion {
                label: label.to_string(),
                detail: "macro".to_string(),
                insert_text: label.to_string(),
                filter_text: label.to_lowercase(),
                sort_text: label.to_string(),
                source: serde_json::Value::Null,
            };
            editor.show_completions(16, vec![offer("println!"), offer("print!")], cx);
            editor.set_diagnostics(
                vec![Diagnostic {
                    range: 16..19,
                    severity: Severity::Error,
                    message: "cannot find value `pri`".to_string(),
                }],
                cx,
            );
        });
        // A frame with the menu and the underline in it.
        cx.run_until_parked();
        cx.simulate_keystrokes("down tab");
        assert_eq!(file_text(window, &mut cx), "fn main() {\n    println!\n}\n");
        cx.run_until_parked();
    }

    #[gpui::test]
    fn saving_the_settings_file_applies_it(cx: &mut TestAppContext) {
        let state = TempProject::new(&[]);
        let folder = TempProject::new(&[("a.rs", "fn a() {}\n")]);
        cx.update(|cx| cx.set_global(SettingsFile(state.path("settings.json"))));
        let window = open(&folder.path("a.rs"), cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);

        // The file is written out with the defaults the first time it is opened.
        cx.simulate_keystrokes("cmd-,");
        assert_eq!(tabs(window, &mut cx), ["a.rs", "[settings.json]"]);
        assert_eq!(Settings::parse(&state.read("settings.json")), Ok(Settings::default()));

        let edit = |from: &str, to: &str, cx: &mut VisualTestContext| {
            window
                .update(cx, |workspace, _, cx| {
                    workspace.active_editor(cx).unwrap().update(cx, |editor, cx| {
                        let at = editor.text().find(from).unwrap();
                        editor.replace(at..at + from.len(), to, cx);
                    });
                })
                .unwrap();
        };
        edit("\"font_size\": 13.0", "\"font_size\": 16", &mut cx);
        edit("\"format_on_save\": false", "\"format_on_save\": true", &mut cx);
        cx.simulate_keystrokes("cmd-s");
        cx.run_until_parked();
        let applied = cx.update(|_, cx| Settings::get(cx));
        assert_eq!((applied.font_size, applied.format_on_save), (16., true));

        // A mistake leaves the settings as they were and says what is wrong.
        edit("\"font_size\": 16", "\"font_size\": \"huge\"", &mut cx);
        cx.simulate_keystrokes("cmd-s");
        // With format on save a save waits for the formatter, of which there is none.
        cx.executor().advance_clock(std::time::Duration::from_secs(3));
        cx.run_until_parked();
        assert_eq!(cx.update(|_, cx| Settings::get(cx)).font_size, 16.);
        let error = window.update(&mut cx, |workspace, _, _| workspace.error.clone()).unwrap();
        assert!(error.unwrap().contains("\"font_size\" must be a number"));
        assert_eq!(tabs(window, &mut cx), ["a.rs", "[settings.json]"]);
    }

    #[gpui::test]
    fn a_pause_in_typing_brings_a_suggestion_that_tab_takes(cx: &mut TestAppContext) {
        use crate::ai::testing::{serve, test_client, text_response};
        let folder = TempProject::new(&[("a.rs", "fn main() {\n    let total = 1;\n    \n}\n")]);
        let (url, server) = serve(vec![text_response("println!(\"{total}\");"), text_response("NONE")]);
        let window = open(&folder.path("a.rs"), cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let editor = window
            .update(&mut cx, |workspace, _, cx| {
                workspace
                    ._ai_completions
                    .update(cx, |completions, _| completions.enable_with(move || Some(test_client(url.clone()))));
                workspace.active_editor(cx).unwrap()
            })
            .unwrap();
        let suggested = |cx: &mut VisualTestContext| editor.read_with(cx, |editor, _| editor.suggestion_text());
        let wait_for_suggestion = |cx: &mut VisualTestContext| {
            for _ in 0..500 {
                cx.executor().advance_clock(std::time::Duration::from_millis(400));
                cx.run_until_parked();
                if suggested(cx).is_some() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("no suggestion came");
        };

        // Typing at the end of a line, then a pause.
        editor.update(&mut cx, |editor, cx| editor.go_to(3, 5, cx));
        cx.simulate_input("pr");
        assert_eq!(suggested(&mut cx), None);
        wait_for_suggestion(&mut cx);
        // The model started the word over; only what is missing is offered.
        assert_eq!(suggested(&mut cx).as_deref(), Some("intln!(\"{total}\");"));
        // Typing what is suggested keeps the rest of it on offer.
        cx.simulate_input("i");
        assert_eq!(suggested(&mut cx).as_deref(), Some("ntln!(\"{total}\");"));
        cx.simulate_keystrokes("tab");
        assert_eq!(
            file_text(window, &mut cx),
            "fn main() {\n    let total = 1;\n    println!(\"{total}\");\n}\n"
        );
        assert_eq!(suggested(&mut cx), None);
        // The whole suggestion is one step to undo.
        cx.simulate_keystrokes("cmd-z");
        assert!(file_text(window, &mut cx).contains("    pri\n"));

        // The model was shown the text on both sides of the cursor.
        cx.executor().advance_clock(std::time::Duration::from_millis(400));
        cx.run_until_parked();
        let requests = server.join().unwrap();
        let body: serde_json::Value =
            serde_json::from_str(requests[0].split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(body["model"], "claude-haiku-5-5");
        assert_eq!(body["thinking"]["type"], "disabled");
        let prompt = body["messages"][0]["content"].as_str().unwrap();
        assert!(prompt.contains("let total = 1;\n    pr</before>"), "{prompt}");
        assert!(prompt.contains("<after>\n\n}\n"), "{prompt}");
    }

    #[gpui::test]
    fn the_panels_are_dragged_wider_narrower_and_shut(cx: &mut TestAppContext) {
        let folder = TempProject::new(&[("a.rs", "fn a() {}\n")]);
        let state = TempProject::new(&[]);
        let session_file = state.path("session.json");
        cx.update(|cx| {
            crate::editor::bind_keys(cx);
            bind_keys(cx);
        });
        let launch = |cx: &mut TestAppContext| {
            let (path, session_file) = (folder.root.clone(), Some(session_file.clone()));
            let window = cx.add_window(|window, cx| Workspace::with_session(Some(path), session_file, window, cx));
            cx.run_until_parked();
            window
        };
        let window = launch(cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let none = gpui::Modifiers::default();
        let panels = |cx: &mut VisualTestContext| {
            window
                .update(cx, |workspace, _, _| {
                    let side = workspace.side_bar_visible.then_some(f32::from(workspace.side_bar_width));
                    let ai = workspace.ai_panel_visible.then_some(f32::from(workspace.ai_panel_width));
                    (side, ai)
                })
                .unwrap()
        };
        let width = f32::from(window.update(&mut cx, |_, window, _| window.viewport_size().width).unwrap());
        assert_eq!(panels(&mut cx), (Some(SIDE_BAR_WIDTH), Some(AI_PANEL_WIDTH)));

        // The edge of the side bar follows the pointer.
        cx.simulate_mouse_down(point(px(SIDE_BAR_WIDTH), px(200.)), MouseButton::Left, none);
        cx.simulate_mouse_move(point(px(340.), px(210.)), MouseButton::Left, none);
        assert_eq!(panels(&mut cx).0, Some(340.));
        // It stops at a width that is still of use, then folds away, and
        // comes back if the pointer does.
        cx.simulate_mouse_move(point(px(120.), px(210.)), MouseButton::Left, none);
        assert_eq!(panels(&mut cx).0, Some(MIN_PANEL_WIDTH));
        cx.simulate_mouse_move(point(px(30.), px(210.)), MouseButton::Left, none);
        assert_eq!(panels(&mut cx).0, None);
        cx.simulate_mouse_move(point(px(300.), px(210.)), MouseButton::Left, none);
        cx.simulate_mouse_up(point(px(300.), px(210.)), MouseButton::Left, none);
        assert_eq!(panels(&mut cx).0, Some(300.));
        // Letting go ends it: the pointer moves freely again.
        cx.simulate_mouse_move(point(px(500.), px(210.)), None, none);
        assert_eq!(panels(&mut cx).0, Some(300.));

        // The AI panel is measured from the right, and leaves the editor room.
        cx.simulate_mouse_down(point(px(width - AI_PANEL_WIDTH), px(200.)), MouseButton::Left, none);
        cx.simulate_mouse_move(point(px(width - 500.), px(200.)), MouseButton::Left, none);
        assert_eq!(panels(&mut cx).1, Some(500.));
        cx.simulate_mouse_move(point(px(10.), px(200.)), MouseButton::Left, none);
        assert_eq!(panels(&mut cx).1, Some(width - 300. - MIN_EDITOR_WIDTH));
        cx.simulate_mouse_move(point(px(width - 20.), px(200.)), MouseButton::Left, none);
        cx.simulate_mouse_up(point(px(width - 20.), px(200.)), MouseButton::Left, none);
        assert_eq!(panels(&mut cx), (Some(300.), None));

        // The switches in the status bar bring a panel back; the next launch
        // finds the panels as they were left.
        window
            .update(&mut cx, |workspace, window, cx| {
                workspace.toggle_panel(Panel::Ai, window, cx);
                workspace.toggle_panel(Panel::SideBar, window, cx);
            })
            .unwrap();
        let folded = panels(&mut cx);
        assert_eq!(folded.0, None);
        assert!(folded.1.is_some());
        let again = launch(&mut cx);
        let restored = again
            .update(&mut cx, |workspace, _, _| {
                (workspace.side_bar_visible, f32::from(workspace.side_bar_width), workspace.ai_panel_visible)
            })
            .unwrap();
        assert_eq!(restored, (false, 300., true));
    }

    #[gpui::test]
    fn files_are_made_renamed_and_removed_from_the_tree(cx: &mut TestAppContext) {
        let folder = TempProject::new(&[("src/main.rs", "fn main() {}\n"), ("notes.txt", "notes\n")]);
        let window = open(&folder.root, cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        // Tests remove for good instead of filling the Trash.
        window
            .update(&mut cx, |workspace, _, _| {
                workspace.trash = Box::new(|path| {
                    let removed = if path.is_dir() { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) };
                    removed.map_err(|cause| cause.to_string())
                });
            })
            .unwrap();
        let tree_asks = |event: FileTreeEvent, cx: &mut VisualTestContext| {
            window
                .update(cx, |workspace, _, cx| workspace.file_tree.update(cx, |_, cx| cx.emit(event)))
                .unwrap();
            cx.run_until_parked();
        };
        let error = |cx: &mut VisualTestContext| {
            window.update(cx, |workspace, _, _| workspace.error.clone()).unwrap().map(|error| error.to_string())
        };

        // A new file, through folders that are made on the way, opens in a tab.
        tree_asks(FileTreeEvent::NewFile(folder.path("src")), &mut cx);
        cx.simulate_input("ui/panel.rs");
        cx.simulate_keystrokes("enter");
        assert!(folder.path("src/ui/panel.rs").is_file());
        assert_eq!(tabs(window, &mut cx), ["[panel.rs]"]);
        // A name that is taken, or that leads out of the folder, is refused.
        tree_asks(FileTreeEvent::NewFile(folder.path("src")), &mut cx);
        cx.simulate_input("main.rs");
        cx.simulate_keystrokes("enter");
        assert_eq!(error(&mut cx).as_deref(), Some("src/main.rs already exists."));
        tree_asks(FileTreeEvent::NewFolder(folder.root.clone()), &mut cx);
        cx.simulate_input("../outside");
        cx.simulate_keystrokes("enter");
        assert!(error(&mut cx).unwrap().contains("not a name inside this folder"));
        assert!(!folder.root.parent().unwrap().join("outside").exists());
        tree_asks(FileTreeEvent::NewFolder(folder.root.clone()), &mut cx);
        cx.simulate_input("docs");
        cx.simulate_keystrokes("enter");
        assert!(folder.path("docs").is_dir());

        // Renaming a folder takes the open file inside it along, text and all.
        cx.simulate_input("x");
        tree_asks(FileTreeEvent::Rename(folder.path("src/ui")), &mut cx);
        cx.simulate_keystrokes("cmd-a");
        cx.simulate_input("views");
        cx.simulate_keystrokes("enter");
        assert_eq!(error(&mut cx), None);
        assert!(folder.path("src/views/panel.rs").is_file() && !folder.path("src/ui").exists());
        let open_path = window
            .update(&mut cx, |workspace, _, cx| {
                workspace.active_editor(cx).unwrap().read(cx).buffer().path().map(Path::to_path_buf)
            })
            .unwrap();
        assert_eq!(open_path, Some(folder.path("src/views/panel.rs")));
        assert_eq!(tabs(window, &mut cx), ["[panel.rs*]"]);
        // Nothing is ever renamed onto something that exists.
        tree_asks(FileTreeEvent::Rename(folder.path("notes.txt")), &mut cx);
        cx.simulate_keystrokes("cmd-a");
        cx.simulate_input("docs");
        cx.simulate_keystrokes("enter");
        assert_eq!(error(&mut cx).as_deref(), Some("docs already exists."));
        assert_eq!(folder.read("notes.txt"), "notes\n");

        // Deleting asks first, and leaves a tab with unsaved work open.
        tree_asks(FileTreeEvent::Delete(folder.path("notes.txt")), &mut cx);
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        assert!(folder.path("notes.txt").exists());
        window
            .update(&mut cx, |workspace, window, cx| workspace.open_path(&folder.path("src/main.rs"), window, cx))
            .unwrap();
        tree_asks(FileTreeEvent::Delete(folder.path("src")), &mut cx);
        cx.simulate_prompt_answer("Move to Trash");
        cx.run_until_parked();
        assert!(!folder.path("src").exists());
        assert_eq!(tabs(window, &mut cx), ["[panel.rs*]"]);
    }

    #[gpui::test]
    fn the_terminal_opens_under_the_editor_and_takes_the_keyboard(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        cx.update(crate::terminal::bind_keys);
        let folder = TempProject::new(&[("a.rs", "fn a() {}\n")]);
        let window = open(&folder.root, cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        window
            .update(&mut cx, |workspace, window, cx| {
                // A plain shell, without whatever the user's own prints at login.
                workspace.start_shell = Box::new(|folder| crate::terminal::start("/bin/sh", &[], folder));
                workspace.open_path(&folder.path("a.rs"), window, cx);
            })
            .unwrap();
        let screen = |cx: &mut VisualTestContext| {
            window
                .update(cx, |workspace, _, cx| workspace.terminal.as_ref().map(|terminal| terminal.read(cx).text()))
                .unwrap()
        };
        let shown = |cx: &mut VisualTestContext| window.update(cx, |workspace, _, _| workspace.terminal_visible).unwrap();

        cx.simulate_keystrokes("ctrl-`");
        assert!(shown(&mut cx));
        // What is typed now goes to the shell, which runs in the open folder.
        cx.simulate_input("pwd");
        cx.simulate_keystrokes("enter");
        let name = folder.root.file_name().unwrap().to_string_lossy().into_owned();
        wait_until(&mut cx, |cx| screen(cx).is_some_and(|text| text.contains(&name)));
        assert_eq!(file_text(window, &mut cx), "fn a() {}\n");

        // The same key hides it again and typing is back in the file; the
        // shell lives on behind the scenes.
        cx.simulate_keystrokes("ctrl-`");
        assert!(!shown(&mut cx));
        cx.simulate_input("x");
        assert_eq!(file_text(window, &mut cx), "xfn a() {}\n");
        cx.simulate_keystrokes("ctrl-`");
        assert!(screen(&mut cx).unwrap().contains(&name));

        // Dragging its top edge changes its height, and far enough folds it.
        let (height, viewport) = window
            .update(&mut cx, |workspace, window, _| (f32::from(workspace.terminal_height), f32::from(window.viewport_size().height)))
            .unwrap();
        let edge = viewport - STATUS_BAR_HEIGHT - height;
        let none = gpui::Modifiers::default();
        cx.simulate_mouse_down(point(px(500.), px(edge)), MouseButton::Left, none);
        cx.simulate_mouse_move(point(px(500.), px(edge - 60.)), MouseButton::Left, none);
        cx.simulate_mouse_up(point(px(500.), px(edge - 60.)), MouseButton::Left, none);
        let taller = window.update(&mut cx, |workspace, _, _| f32::from(workspace.terminal_height)).unwrap();
        assert_eq!(taller, height + 60.);

        // When the shell ends the panel goes, and the next time starts afresh.
        cx.simulate_input("exit");
        cx.simulate_keystrokes("enter");
        wait_until(&mut cx, |cx| !shown(cx));
        assert!(window.update(&mut cx, |workspace, _, _| workspace.terminal.is_none()).unwrap());
        cx.simulate_input("y");
        assert_eq!(file_text(window, &mut cx), "xyfn a() {}\n");
    }

    #[gpui::test]
    fn a_problem_is_handed_to_the_assistant_in_one_step(cx: &mut TestAppContext) {
        use crate::ai::testing::{serve, test_client, text_response};
        use crate::editor::{Diagnostic, Severity};
        let folder = TempProject::new(&[("src/a.rs", "fn main() {\n    wrong();\n}\n")]);
        let (url, server) = serve(vec![text_response("Renamed it.")]);
        let window = open(&folder.root, cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        window
            .update(&mut cx, |workspace, window, cx| {
                workspace
                    .ai_panel
                    .update(cx, |panel, _| panel.connect_with(move || Some(test_client(url.clone()))));
                workspace.ai_panel_visible = false;
                workspace.open_path(&folder.path("src/a.rs"), window, cx);
            })
            .unwrap();

        // Away from any problem there is nothing to hand over.
        cx.simulate_keystrokes("cmd-shift-.");
        let error = window.update(&mut cx, |workspace, _, _| workspace.error.clone()).unwrap();
        assert!(error.unwrap().contains("Put the cursor on an underlined problem"));

        window
            .update(&mut cx, |workspace, _, cx| {
                workspace.active_editor(cx).unwrap().update(cx, |editor, cx| {
                    editor.set_diagnostics(
                        vec![Diagnostic {
                            range: 16..21,
                            severity: Severity::Error,
                            message: "cannot find function `wrong`\nhelp: did you mean `right`?".into(),
                        }],
                        cx,
                    );
                    editor.go_to(2, 7, cx);
                });
            })
            .unwrap();
        cx.simulate_keystrokes("cmd-shift-.");
        assert!(window.update(&mut cx, |workspace, _, _| workspace.ai_panel_visible).unwrap());
        let requests = server.join().unwrap();
        let body: serde_json::Value =
            serde_json::from_str(requests[0].split_once("\r\n\r\n").unwrap().1).unwrap();
        let blocks = body["messages"][0]["content"].as_array().unwrap();
        // The file goes along, and the question names the place and the problem.
        assert!(blocks.iter().any(|block| block["text"].as_str().unwrap().starts_with("<file path=\"src/a.rs\">")));
        assert_eq!(
            blocks.last().unwrap()["text"],
            "Fix this problem in src/a.rs, line 2:\ncannot find function `wrong`\nhelp: did you mean `right`?"
        );
    }

    #[gpui::test]
    fn folders_opened_lately_are_a_keystroke_away(cx: &mut TestAppContext) {
        let first = TempProject::new(&[("a.rs", "")]);
        let second = TempProject::new(&[("b.rs", "")]);
        let state = TempProject::new(&[]);
        let session_file = state.path("session.json");
        cx.update(|cx| {
            crate::editor::bind_keys(cx);
            bind_keys(cx);
        });
        let launch = |path: PathBuf, cx: &mut TestAppContext| {
            let session_file = Some(session_file.clone());
            let window = cx.add_window(|window, cx| Workspace::with_session(Some(path), session_file, window, cx));
            cx.run_until_parked();
            window
        };
        launch(first.root.clone(), cx);
        let window = launch(second.root.clone(), cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let root = |cx: &mut VisualTestContext| {
            window
                .update(cx, |workspace, _, cx| workspace.project.read(cx).root().map(Path::to_path_buf))
                .unwrap()
        };
        let recent = |cx: &mut VisualTestContext| window.update(cx, |workspace, _, _| workspace.recent_folders.clone()).unwrap();
        // The folder that is open leads the list; the one before follows.
        assert_eq!(recent(&mut cx), [second.root.clone(), first.root.clone()]);

        // The list offers the other folder, and choosing it opens it.
        cx.simulate_keystrokes("ctrl-r enter");
        assert_eq!(root(&mut cx), Some(first.root.clone()));
        assert_eq!(recent(&mut cx), [first.root.clone(), second.root.clone()]);
        // A folder that is gone is no longer offered.
        drop(second);
        cx.simulate_keystrokes("ctrl-r");
        let error = window.update(&mut cx, |workspace, _, _| workspace.error.clone()).unwrap();
        assert_eq!(error.map(|error| error.to_string()).as_deref(), Some("No other folder has been opened lately."));

        assert!(recent_label(Path::new("/tmp/projects/app")).starts_with("app  —  /tmp/projects"));
    }

    #[gpui::test]
    fn closing_a_changed_tab_asks_first(cx: &mut TestAppContext) {
        let folder = TempProject::new(&[("a.rs", "one")]);
        let window = open(&folder.path("a.rs"), cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.simulate_input("x");
        assert_eq!(tabs(window, &mut cx), ["[a.rs*]"]);

        cx.simulate_keystrokes("cmd-w");
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        assert_eq!(tabs(window, &mut cx), ["[a.rs*]"]);

        cx.simulate_keystrokes("cmd-w");
        cx.simulate_prompt_answer("Save");
        cx.run_until_parked();
        assert_eq!(tabs(window, &mut cx), Vec::<String>::new());
        assert_eq!(folder.read("a.rs"), "xone");
    }

    #[gpui::test]
    fn save_all_writes_every_changed_file(cx: &mut TestAppContext) {
        let folder = TempProject::new(&[("a.rs", "a"), ("b.rs", "b")]);
        let window = open(&folder.root, cx);
        window
            .update(cx, |workspace, window, cx| {
                workspace.open_path(&folder.path("a.rs"), window, cx);
                workspace.open_path(&folder.path("b.rs"), window, cx);
            })
            .unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.simulate_input("1");
        cx.simulate_keystrokes("ctrl-tab");
        cx.simulate_input("2");
        assert_eq!(tabs(window, &mut cx), ["[a.rs*]", "b.rs*"]);
        cx.simulate_keystrokes("cmd-alt-s");
        assert_eq!(tabs(window, &mut cx), ["[a.rs]", "b.rs"]);
        assert_eq!((folder.read("a.rs"), folder.read("b.rs")), ("2a".into(), "1b".into()));
    }
}
