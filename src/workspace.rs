//! The window's root view: file tree, tabs, the editor on screen, the AI
//! panel, the status bar, and the commands that work on files.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};

use gpui::{
    AnyView, App, ClickEvent, ClipboardItem, Context, CursorStyle, Entity, EntityId, FocusHandle, Focusable, KeyBinding,
    MouseButton, MouseDownEvent, MouseMoveEvent, PathPromptOptions, Pixels, Point, PromptLevel,
    SharedString, Size, StyleRefinement, StyledText, Window, actions, anchored, deferred, div, point, prelude::*, px, size,
};
use crate::theme::{Role, rgb, rgba};

use crate::ai_completion::AiCompletions;
use crate::ai_panel::{AiPanel, AiPanelEvent, ChangedFile};
use crate::buffer::Buffer;
use crate::changes_panel::{ChangesEvent, ChangesPanel};
use crate::debug_panel::{DebugPanel, DebugPanelEvent};
use crate::debugger::{self, Debugger, DebuggerEvent};
use crate::diff_view::{Against, DiffEvent, DiffView};
use crate::git::{self, FileStatus};
use crate::graph_view::{GraphEvent, GraphView};
use crate::rebase_view::{PlanEvent, RebasePlanView};
use crate::editor::{Editor, Terms};
use crate::file_tree::{FileTree, FileTreeEvent};
use crate::find_bar::{FindBar, FindBarEvent};
use crate::frame_log;
use crate::inline_edit::{self, InlineEditEvent};
use crate::language_servers::{CodeAction, LanguageServers, Problem, Symbol};
use crate::problems_panel::{ProblemsEvent, ProblemsPanel};
use crate::tests_panel::{TestsEvent, TestsPanel};
use crate::palette::{self, Command};
use crate::picker::{Picker, PickerEvent};
use crate::project::{Pane, Project, ProjectEvent};
use crate::recovery::Recovery;
use crate::search_panel::{SearchPanel, SearchPanelEvent};
use crate::session::{Panels, Session};
use crate::settings::{Settings, SettingsFile};
use crate::settings_view::{self, SettingsEvent, SettingsView};
use crate::terminal::{self, Terminal, TerminalEvent};

const BACKGROUND: Role = Role::Background;
const TAB_BAR: Role = Role::Bar;
const TAB_TEXT: Role = Role::Dim;
const ACTIVE_TAB_TEXT: Role = Role::Text;
const BORDER: Role = Role::Border;
const HOVER: Role = Role::Hover;
const STATUS_BAR: Role = Role::Bar;
const STATUS_TEXT: Role = Role::StatusText;
const STATUS_ERROR: Role = Role::Error;
const RESIZE_HANDLE: Role = Role::ResizeHandle;
/// Where a dragged tab would land: the edge it goes in front of, and the
/// tint over the pane it would be put in.
const DROP_MARK: Role = Role::Accent;
const DROP_TINT: Role = Role::DropTint;

const SIDE_BAR_WIDTH: f32 = 260.;
const AI_PANEL_WIDTH: f32 = 420.;
/// A panel is not dragged narrower than this; dragged well past it, it folds
/// away altogether.
const MIN_PANEL_WIDTH: f32 = 180.;
const FOLD_BELOW_WIDTH: f32 = 90.;
/// What dragging a panel wider always leaves for the editor.
const MIN_EDITOR_WIDTH: f32 = 240.;
/// Neither of two panes of tabs is dragged narrower than this.
/// The menu of completions: its width and the height of a row.
const MENU_WIDTH: f32 = 420.;
const MENU_ROW_HEIGHT: f32 = 22.;
const MIN_PANE_WIDTH: f32 = 160.;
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
        MoveTabToOtherPane,
        FocusOtherPane,
        JoinPanes,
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
        OpenSettingsFile,
        OpenKeys,
        OpenSnippets,
        OpenMcpServers,
        OpenCrashLog,
        ToggleTerminal,
        QuickFix,
        FindReferences,
        FixWithAi,
        OpenRecent,
        ShowChanges,
        ShowProblems,
        ShowTests,
        RunTests,
        RunTestAtCursor,
        StopTests,
        ShowFileChanges,
        SwitchBranch,
        NewBranch,
        GitPull,
        GitPush,
        GitFetch,
        ShowDebug,
        StartDebugging,
        StopDebugging,
        RestartDebugging,
        PauseDebugging,
        StepOver,
        StepInto,
        StepOut,
        ToggleBreakpoint,
        EditBreakpointCondition,
        EditBreakpointHits,
        RunToCursor,
        ToggleStopOnErrors,
        ChooseDebugTarget,
        OpenDebugConfigurations,
        GoToSymbol,
        FindSymbol,
        ReviewChanges,
        TakeOurs,
        TakeTheirs,
        TakeBoth,
        NextConflict,
        AbortMerge,
        ShowGraph,
        RebaseOntoBranch,
        InteractiveRebase,
        ContinueRebase,
        AbortRebase,
        ShowHistory,
        ShowFileHistory,
        StashChanges,
        Unstash,
        ZoomIn,
        ZoomOut,
        ZoomReset,
        ToggleSoftWrap,
        ToggleInlayHints,
        SwitchTheme,
        Tab1,
        Tab2,
        Tab3,
        Tab4,
        Tab5,
        Tab6,
        Tab7,
        Tab8,
        LastTab,
        CommandPalette,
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
        KeyBinding::new("cmd-\\", MoveTabToOtherPane, None),
        KeyBinding::new("cmd-alt-\\", FocusOtherPane, None),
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
        KeyBinding::new("ctrl-shift-g", ShowChanges, None),
        KeyBinding::new("ctrl-alt-g", ShowGraph, None),
        KeyBinding::new("cmd-shift-d", ShowDebug, None),
        KeyBinding::new("cmd-shift-m", ShowProblems, None),
        KeyBinding::new("cmd-shift-t", RunTests, None),
        KeyBinding::new("cmd-alt-t", RunTestAtCursor, None),
        KeyBinding::new("f5", StartDebugging, None),
        KeyBinding::new("shift-f5", StopDebugging, None),
        KeyBinding::new("cmd-shift-f5", RestartDebugging, None),
        KeyBinding::new("f6", PauseDebugging, None),
        KeyBinding::new("f9", ToggleBreakpoint, None),
        KeyBinding::new("f10", StepOver, None),
        KeyBinding::new("ctrl-f10", RunToCursor, None),
        KeyBinding::new("shift-f9", EditBreakpointCondition, None),
        KeyBinding::new("f11", StepInto, None),
        KeyBinding::new("shift-f11", StepOut, None),
        KeyBinding::new("cmd-r", GoToSymbol, None),
        KeyBinding::new("cmd-shift-r", ReviewChanges, None),
        KeyBinding::new("cmd-t", FindSymbol, None),
        KeyBinding::new("cmd-=", ZoomIn, None),
        KeyBinding::new("cmd-+", ZoomIn, None),
        KeyBinding::new("cmd--", ZoomOut, None),
        KeyBinding::new("cmd-0", ZoomReset, None),
        KeyBinding::new("alt-z", ToggleSoftWrap, None),
        KeyBinding::new("cmd-1", Tab1, None),
        KeyBinding::new("cmd-2", Tab2, None),
        KeyBinding::new("cmd-3", Tab3, None),
        KeyBinding::new("cmd-4", Tab4, None),
        KeyBinding::new("cmd-5", Tab5, None),
        KeyBinding::new("cmd-6", Tab6, None),
        KeyBinding::new("cmd-7", Tab7, None),
        KeyBinding::new("cmd-8", Tab8, None),
        // As in browsers, nine is the last tab however many there are.
        KeyBinding::new("cmd-9", LastTab, None),
        KeyBinding::new("cmd-shift-p", CommandPalette, None),
        KeyBinding::new("cmd-q", Quit, None),
    ]);
}

/// What the side bar on the left shows.
#[derive(PartialEq)]
enum SideBar {
    Files,
    Search,
    /// What has changed since the last commit.
    Changes,
    /// The program being debugged.
    Debug,
    /// What the language servers have found wrong, in every file.
    Problems,
    /// The last run of the tests.
    Tests,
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
    /// What must be true for the breakpoint on a line of a file, counted
    /// from nought, to stop the program; or how often the line must have
    /// been reached.
    BreakpointCondition(PathBuf, usize),
    BreakpointHits(PathBuf, usize),
    /// A new branch, to start where the folder is now.
    Branch,
    /// What to call the changes put aside.
    Stash,
    /// A setting that is typed in, by its key in the settings file.
    Setting(&'static str),
}

/// What the list in the pop-up is a choice between.
enum Choosing {
    /// Things the language server offers to do at the cursor.
    CodeActions(Vec<CodeAction>),
    /// The themes, "auto" first, each shown as the keys reach it.
    Theme(Vec<crate::theme::Choice>),
    /// A file of the folder, to send along with the next message to the AI.
    ChatFile,
    /// A folder that was open lately, to open again.
    RecentFolder(Vec<PathBuf>),
    /// Named things in the code, to go to one.
    Symbols(Vec<Symbol>),
    /// Everything geckon can be told to do, to do one.
    Command(Vec<Command>),
    /// The ways there are to debug the folder, to start one.
    DebugTarget(Vec<String>),
    /// The branches there are to switch to, after the offer to start one.
    Branch(Vec<git::Branch>),
    /// The branches the one the folder is on can be rebased onto.
    RebaseOnto(Vec<git::Branch>),
    /// Commits of the history, of the branch or of one file, to see one.
    Commit(Vec<git::Logged>, Option<PathBuf>),
    /// The files a commit changed, to see what it did to one.
    CommitFile(git::Logged, Vec<PathBuf>),
    /// Changes put aside, to bring some back.
    Stash(Vec<git::Stashed>),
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
    /// The first of two panes of tabs: its edge is the line between them.
    Split,
}

pub struct Workspace {
    /// Holds the keyboard focus while no tab is open, so shortcuts still work.
    focus_handle: FocusHandle,
    project: Entity<Project>,
    file_tree: Entity<FileTree>,
    search_panel: Entity<SearchPanel>,
    changes_panel: Entity<ChangesPanel>,
    /// What changed in a file, shown over the tabs until it is closed.
    diff: Option<Entity<DiffView>>,
    /// The going through of what the assistant changed, while there is
    /// something of it left.
    review: Option<Review>,
    /// The settings, shown over the tabs until closed.
    settings_view: Option<Entity<SettingsView>>,
    /// The branch graph, over the tabs until it is closed.
    graph_view: Option<Entity<GraphView>>,
    /// The plan of an interactive rebase, over the graph it was made from.
    rebase_plan: Option<Entity<RebasePlanView>>,
    /// The branches being asked for, to offer.
    listing_branches: Option<gpui::Task<()>>,
    debugger: Entity<Debugger>,
    debug_panel: Entity<DebugPanel>,
    problems_panel: Entity<ProblemsPanel>,
    tests_panel: Entity<TestsPanel>,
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
    /// The share of the width the first of two panes of tabs takes.
    split: f32,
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
    /// The search for symbols under way; a newer one replaces it.
    symbol_search: Option<gpui::Task<()>>,
    /// The menu of a tab that was right-clicked, and where the pointer was.
    tab_menu: Option<(Entity<Editor>, Point<Pixels>)>,
    /// The tabs whose requests to be drawn again the frame log already counts.
    logged_tabs: HashSet<EntityId>,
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
    /// Where unsaved text is kept between saves, for a run that ends badly.
    recovery: Option<Recovery>,
    /// The version each tab's text was at when it was last looked over.
    looked_over: HashMap<EntityId, u64>,
    /// The tabs with unsaved changes whose file something else has written
    /// to, which the user has been told of.
    overtaken: HashSet<EntityId>,
    /// The folders of the open folder as they were last seen on disk.
    watched: Option<Watched>,
    /// How many looks at the folders are skipped, after one found a change.
    resting_looks: u8,
    /// Looks after unsaved text and the disk every little while.
    _housekeeping: gpui::Task<()>,
    /// Asks git's other side what is new every few minutes.
    _fetching: gpui::Task<()>,
}

/// The files of a turn of the assistant's, being gone through change by
/// change.
struct Review {
    /// The turn, as the panel knows it.
    turn: usize,
    /// Each file with what it is compared with: as it was before the turn,
    /// with the changes kept so far.
    files: Vec<ChangedFile>,
    /// The file on show.
    at: usize,
    kept: usize,
    undone: usize,
    /// Everything has been gone through, and the chat was told so.
    finished: bool,
}

/// How often it is seen whether git is to ask the other side what is new.
const FETCH_LOOK: std::time::Duration = std::time::Duration::from_secs(60);

/// How many commits a history offers.
const HISTORY_LIMIT: usize = 500;
/// The most commits the branch graph shows.
const GRAPH_LIMIT: usize = 3000;

/// How often unsaved text is kept aside and the disk is looked at. Where
/// the open folder is watched, only files outside it are looked at.
const HOUSEKEEPING: std::time::Duration = std::time::Duration::from_secs(2);
/// A text past this size is kept aside only once it has stopped changing,
/// so that typing in it is not held up every time.
const KEPT_AT_ONCE_BYTES: usize = 1024 * 1024;
/// No more folders than this are looked at for changes.
const MAX_WATCHED_FOLDERS: usize = 4000;

/// The places on disk whose changing means the open folder has to be read
/// again, and when each was last written to.
struct Watched {
    /// The list of files the places were worked out from.
    files: std::sync::Arc<Vec<PathBuf>>,
    places: std::sync::Arc<Vec<PathBuf>>,
    marks: Vec<Option<std::time::SystemTime>>,
}

/// The places to watch for a folder with these files, which are given
/// relative to it: the folder, every folder on the way to one of the files,
/// and what git writes to on a commit or a checkout. A folder changes when
/// something in it is made, removed or renamed, which is what the list of
/// files has to follow; a file written in place changes nothing here, and
/// is looked at only while it is open. Nor does a folder that had no file
/// in it: what is made there shows the next time the files are read.
pub(crate) fn places_to_watch(root: &Path, files: &[PathBuf]) -> Vec<PathBuf> {
    let mut places = vec![root.to_path_buf(), root.join(".git/HEAD"), root.join(".git/logs/HEAD")];
    let mut seen: HashSet<&Path> = HashSet::new();
    for file in files {
        // From the folder of the file up; the walk stops at a folder that
        // has been seen, since those above it then have been too.
        for folder in file.ancestors().skip(1) {
            if folder.as_os_str().is_empty() || !seen.insert(folder) {
                break;
            }
            places.push(root.join(folder));
        }
        if places.len() >= MAX_WATCHED_FOLDERS {
            break;
        }
    }
    places
}

pub(crate) fn marks_of(places: &[PathBuf]) -> Vec<Option<std::time::SystemTime>> {
    places.iter().map(|place| std::fs::metadata(place).and_then(|place| place.modified()).ok()).collect()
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
            ProjectEvent::ChangedOnDisk(changes) => {
                let project = this.project.read(cx);
                let touched = |tab: &Entity<Editor>| tab.read(cx).buffer().path().is_some_and(|path| changes.paths.iter().any(|changed| path.starts_with(changed)));
                if changes.everything || project.tabs().iter().any(touched) {
                    this.notice_tabs_overtaken(None, cx);
                }
            }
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
        let problems_panel = cx.new(|cx| ProblemsPanel::new(language_servers.clone(), project.clone(), cx));
        cx.subscribe_in(&problems_panel, window, |this, _, event, window, cx| match event {
            ProblemsEvent::Open(problem) => this.open_problem(problem, window, cx),
            ProblemsEvent::Dismissed => this.focus_tab(window, cx),
        })
        .detach();
        let tests_panel = cx.new(|cx| TestsPanel::new(project.clone(), cx));
        cx.subscribe_in(&tests_panel, window, |this, _, event, window, cx| match event {
            TestsEvent::Open(path, line) => this.open_test_place(path, *line, window, cx),
            TestsEvent::Dismissed => this.focus_tab(window, cx),
            TestsEvent::RunAgain => this.run_tests_with(window, cx, |panel, cx| panel.run_again(cx)),
        })
        .detach();
        // The status bar says how the last run went.
        cx.observe(&tests_panel, |_, _, cx| cx.notify()).detach();
        let changes_panel = cx.new(|cx| ChangesPanel::new(project.clone(), cx));
        cx.subscribe_in(&changes_panel, window, |this, _, event, window, cx| match event {
            ChangesEvent::Diff(path) => this.show_diff(path, window, cx),
            ChangesEvent::Discard(path, status) => this.discard_change(path.clone(), *status, window, cx),
            ChangesEvent::Branches => this.switch_branch(&SwitchBranch, window, cx),
            // A comparison on show is with a commit that is no longer the
            // last one: it is made afresh, the keyboard staying where it is.
            ChangesEvent::Committed => {
                if let Some(diff) = this.diff.take() {
                    let (path, focused) = (diff.read(cx).path().to_path_buf(), diff.focus_handle(cx).is_focused(window));
                    let before = window.focused(cx);
                    this.show_diff(&path, window, cx);
                    if let Some(before) = before.filter(|_| !focused) {
                        window.focus(&before);
                    }
                }
            }
            ChangesEvent::Dismissed => this.focus_tab(window, cx),
        })
        .detach();
        let debugger = cx.new(|cx| Debugger::new(project.clone(), cx));
        cx.subscribe_in(&debugger, window, |this, _, event, window, cx| match event {
            DebuggerEvent::Choose(names) => {
                this.show_picker(cx.new(|cx| Picker::choices(names.clone(), "Debug what?", cx)), window, cx);
                this.choosing = Some(Choosing::DebugTarget(names.clone()));
            }
            // The program has stopped: what there is to see of it is shown,
            // and the keyboard stays in the code.
            DebuggerEvent::Stopped => {
                if this.side_bar != SideBar::Debug || !this.side_bar_visible {
                    this.side_bar = SideBar::Debug;
                    this.side_bar_visible = true;
                    cx.notify();
                }
            }
            DebuggerEvent::BreakpointsChanged => this.save_session(cx),
        })
        .detach();
        let debug_panel = cx.new(|cx| DebugPanel::new(project.clone(), debugger.clone(), cx));
        cx.subscribe_in(&debug_panel, window, |this, _, event, window, cx| match event {
            DebugPanelEvent::Open(path, line) => {
                this.open_path(path, window, cx);
                if let (None, Some(editor)) = (&this.error, this.active_editor(cx)) {
                    editor.update(cx, |editor, cx| editor.go_to(*line, 1, cx));
                }
            }
            DebugPanelEvent::Configure => this.open_debug_configurations(&OpenDebugConfigurations, window, cx),
            DebugPanelEvent::EditCondition(path, line) => this.ask_breakpoint_condition(path.clone(), *line, window, cx),
            DebugPanelEvent::Dismissed => this.focus_tab(window, cx),
        })
        .detach();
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
        // A theme that follows the system changes when the system does.
        cx.observe_window_appearance(window, |_, _, cx| Settings::get(cx).apply(cx)).detach();
        cx.observe_window_activation(window, |this, window, cx| {
            frame_log::count("on.activation");
            if window.is_window_active() {
                this.came_to_front(cx);
            } else {
                // Whatever is turned to next, a build in a terminal for
                // one, finds the files as they are in the editor.
                this.save_on_its_own(false, window, cx);
            }
        })
        .detach();

        let this = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            this.update(cx, |this, cx| {
                if this.project.read(cx).unsaved_tabs(cx).is_empty() {
                    this.keep_unsaved(cx).ok();
                    return true;
                }
                this.confirm_discard_all(window, cx, |_, window, _| window.remove_window());
                false
            })
            .unwrap_or(true)
        });

        let ai_panel = cx.new(|cx| AiPanel::new(project.clone(), cx));
        // The assistant is told what the language servers know.
        let saving_for = cx.entity().downgrade();
        ai_panel.update(cx, |panel, _| {
            panel.set_language_servers(language_servers.clone());
            panel.set_debugger(debugger.clone());
            panel.set_saver(std::rc::Rc::new(move |tabs: &[Entity<Editor>], cx: &mut App| {
                saving_for
                    .update(cx, |workspace, cx| workspace.save_for_assistant(tabs, cx))
                    .unwrap_or_else(|_| Err("the window is gone".to_string()))
            }));
        });
        // The servers of more tools the user has set up are started now,
        // so that they are up by the time the assistant is asked something.
        if let Some(file) = cx.try_global::<SettingsFile>().map(SettingsFile::mcp_servers) {
            ai_panel.update(cx, |panel, cx| panel.load_mcp_servers(&file, cx));
        }
        if frame_log::is_on() {
            cx.observe_self(|_, _| frame_log::count("by.workspace")).detach();
            log_redraws_of(&project, "by.project", cx);
            log_redraws_of(&file_tree, "by.file-tree", cx);
            log_redraws_of(&search_panel, "by.search-panel", cx);
            log_redraws_of(&changes_panel, "by.changes-panel", cx);
            log_redraws_of(&debug_panel, "by.debug-panel", cx);
            log_redraws_of(&problems_panel, "by.problems-panel", cx);
            log_redraws_of(&tests_panel, "by.tests-panel", cx);
            log_redraws_of(&find_bar, "by.find-bar", cx);
            log_redraws_of(&inline_edit, "by.inline-edit", cx);
            log_redraws_of(&language_servers, "by.language-servers", cx);
            log_redraws_of(&ai_panel, "by.ai-panel", cx);
        }
        // The commands of the menu bar and the keys reach the window
        // through whatever has the keyboard. With the keyboard nowhere (what
        // had it is gone) every one of them was dead and the menus grey. With
        // it on the window itself (a click on the status bar, under the file
        // list, on the assistant's messages) the commands of the text were:
        // Undo, Copy, Paste and twenty more, with a file open in plain view.
        // So the keyboard is left in neither place: it goes to what is in
        // front, which is the text unless a screen lies over it. Both are
        // heard of at the end of a frame, where a change of the keyboard's
        // place asks for no frame of its own, and the next such click would
        // look like no change at all; so it is done once the frame is over.
        cx.on_focus_lost(window, |_, window, cx| {
            cx.defer_in(window, |this, window, cx| this.focus_what_is_in_front(window, cx));
        })
        .detach();
        let own = cx.focus_handle();
        cx.on_focus(&own, window, |_, window, cx| {
            cx.defer_in(window, |this, window, cx| this.focus_what_is_in_front(window, cx));
        })
        .detach();
        cx.subscribe_in(&ai_panel, window, |this, _, event, window, cx| match event {
            AiPanelEvent::PickFile => {
                let files = this.project.read(cx).files();
                this.show_picker(cx.new(|cx| Picker::files(files, cx)), window, cx);
                this.choosing = Some(Choosing::ChatFile);
            }
            AiPanelEvent::Review => this.review_changes(&ReviewChanges, window, cx),
            AiPanelEvent::TestsBegan(command) => this.tests_panel.update(cx, |panel, cx| panel.began(command.clone(), true, cx)),
            AiPanelEvent::TestsRan(ran) => this.tests_panel.update(cx, |panel, cx| panel.show(ran.clone(), cx)),
        })
        .detach();
        let housekeeping = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(HOUSEKEEPING).await;
                let Ok(look) = this.update_in(cx, |this, window, cx| this.keep_house(window, cx)) else {
                    break;
                };
                // The folders are looked at off the main thread: there may
                // be thousands.
                if let Some((root, files, places)) = look {
                    let seen = cx
                        .background_spawn(async move {
                            let places = places.unwrap_or_else(|| std::sync::Arc::new(places_to_watch(&root, &files)));
                            let marks = marks_of(&places);
                            Watched { files, places, marks }
                        })
                        .await;
                    if this.update(cx, |this, cx| this.folders_seen(seen, cx)).is_err() {
                        break;
                    }
                }
            }
        });
        // The settings are read each time round, so a change of them holds
        // from the next look on.
        let fetching = cx.spawn(async move |this, cx| {
            let mut waited = 0;
            loop {
                cx.background_executor().timer(FETCH_LOOK).await;
                waited += 1;
                let Ok(minutes) = this.update(cx, |_, cx| Settings::get(cx).git_fetch_minutes) else {
                    break;
                };
                // A benchmark run is not to be disturbed by the network.
                if minutes == 0 || waited < minutes || crate::bench::is_on() {
                    continue;
                }
                waited = 0;
                if this.update(cx, |this, cx| this.changes_panel.update(cx, |panel, cx| panel.fetch_quietly(cx))).is_err() {
                    break;
                }
            }
        });
        let workspace = Self {
            focus_handle: own,
            project,
            file_tree,
            search_panel,
            changes_panel,
            diff: None,
            review: None,
            settings_view: None,
            graph_view: None,
            rebase_plan: None,
            listing_branches: None,
            debugger,
            debug_panel,
            problems_panel,
            tests_panel,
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
            split: 0.5,
            find_bar,
            inline_edit,
            language_servers,
            _ai_completions: ai_completions,
            picker: None,
            naming: None,
            choosing: None,
            symbol_search: None,
            tab_menu: None,
            logged_tabs: HashSet::new(),
            trash: Box::new(|path| trash::delete(path).map_err(|cause| cause.to_string())),
            start_shell: Box::new(terminal::start_shell),
            error,
            session_file: None,
            recent_folders: Vec::new(),
            recovery: None,
            looked_over: HashMap::new(),
            overtaken: HashSet::new(),
            watched: None,
            resting_looks: 0,
            _housekeeping: housekeeping,
            _fetching: fetching,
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
        let breakpoints = session.as_ref().map(|session| session.breakpoints.clone()).unwrap_or_default();
        let conditions = session.as_ref().map(|session| session.conditions.clone()).unwrap_or_default();
        let pass_errors = session.as_ref().is_some_and(|session| session.pass_errors);
        let saved = session.filter(|_| path.is_none());
        // A folder or file that has gone since is quietly left out.
        let folder = saved
            .as_ref()
            .and_then(|session| session.folder.clone())
            .filter(|folder| folder.is_dir());
        crate::startup_log::mark("session read");
        let mut workspace = Self::new(path.or(folder), window, cx);
        crate::startup_log::mark("workspace parts made");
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
                    if let (Ok(editor), true) = (project.open(tab, cx), session.beside.contains(tab)) {
                        project.put_beside(&editor, cx);
                    }
                }
                // The pane without the keyboard shows what it did, too.
                for shown in [session.resting, session.active].into_iter().flatten().filter(|shown| shown.is_file()) {
                    project.open(&shown, cx).ok();
                }
            });
            if let Some(share) = session.split {
                workspace.split = share.clamp(0.1, 0.9);
            }
            workspace.focus_tab(window, cx);
            workspace.update_title(window, cx);
        }
        workspace.debugger.update(cx, |debugger, cx| {
            debugger.set_stop_on_errors(!pass_errors, cx);
            if !breakpoints.is_empty() {
                debugger.restore_breakpoints(breakpoints, cx);
                debugger.restore_terms(conditions, cx);
            }
        });
        // A run that is being measured types and is killed, over and over:
        // it is to start from the same state every time.
        let recovery = session_file.as_deref().filter(|_| !crate::bench::is_on());
        workspace.recovery = recovery.map(|file| Recovery::new(file.with_file_name("unsaved")));
        workspace.session_file = session_file;
        workspace.recent_folders = recent;
        workspace.remember_folder(cx);
        workspace.bring_back_unsaved(window, cx);
        workspace.save_session(cx);
        crate::startup_log::mark("session restored");
        workspace
    }

    /// Brings back the unsaved text a run that did not end as it should
    /// have left behind: each text in a tab of its own, as unsaved as it
    /// was. It is brought back whatever was asked to be opened, since
    /// nothing else knows of it.
    fn bring_back_unsaved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(recovery) = &self.recovery else {
            return;
        };
        let left = recovery.left_behind();
        if left.is_empty() {
            return;
        }
        let mut brought_back = 0;
        let mut tabs = Vec::new();
        for (_, record) in &left {
            let editor = self.project.update(cx, |project, cx| {
                let tab = match &record.path {
                    // A file that is gone, or that can no longer be read as
                    // text, still gets its text back under its name.
                    Some(path) => project.open(path, cx).unwrap_or_else(|_| project.add(Buffer::new_file(path), cx)),
                    None => project.add(Buffer::new(), cx),
                };
                // Shown, so that the last one brought back is in front.
                if let Some(index) = project.tabs().iter().position(|open| *open == tab) {
                    project.activate(index, cx);
                }
                tab
            });
            // One step, so that undoing it gives the file as it is on disk.
            let changed = editor.update(cx, |editor, cx| {
                let current = editor.text();
                let differs = current != record.text;
                if differs {
                    editor.replace(0..current.len(), &record.text, cx);
                }
                differs
            });
            brought_back += usize::from(changed);
            tabs.push(editor);
        }
        // The text is written down anew before an old record goes, so that
        // at no moment it is only in memory.
        for (editor, (file, _)) in tabs.iter().zip(&left) {
            self.keep_before_writing(editor, cx);
            let buffer = editor.read(cx).buffer();
            let kept = self.recovery.as_ref().is_some_and(|recovery| recovery.has(editor.entity_id().as_u64(), buffer.version()));
            if kept || !buffer.is_dirty() {
                std::fs::remove_file(file).ok();
            }
        }
        if brought_back > 0 {
            let tabs = if brought_back == 1 { "one tab".to_string() } else { format!("{brought_back} tabs") };
            self.error = Some(format!("geckon did not close as it should have last time. The unsaved text of {tabs} has been brought back.").into());
        }
        self.focus_tab(window, cx);
        self.update_title(window, cx);
        cx.notify();
    }

    /// Keeps the text of every tab with unsaved changes aside, and drops
    /// the records of the tabs that have none or are gone.
    fn keep_unsaved(&mut self, cx: &mut Context<Self>) -> io::Result<()> {
        let Some(recovery) = &mut self.recovery else {
            return Ok(());
        };
        let project = self.project.read(cx);
        let mut outcome = Ok(());
        let mut open = HashSet::new();
        for tab in project.tabs() {
            let id = tab.entity_id();
            open.insert(id.as_u64());
            let buffer = tab.read(cx).buffer();
            if !buffer.is_dirty() {
                recovery.forget(id.as_u64());
                continue;
            }
            // A large text waits until it has been left alone for a moment.
            let version = buffer.version();
            if buffer.len() > KEPT_AT_ONCE_BYTES && self.looked_over.get(&id) != Some(&version) && !recovery.has(id.as_u64(), version) {
                continue;
            }
            if let Err(cause) = recovery.keep(id.as_u64(), version, buffer.path(), || buffer.text()) {
                outcome = Err(cause);
            }
        }
        recovery.retain(|tab| open.contains(&tab));
        outcome
    }

    /// Keeps the text of one tab aside now, whatever its size: its file is
    /// about to be written over.
    fn keep_before_writing(&mut self, editor: &Entity<Editor>, cx: &App) {
        let Some(recovery) = &mut self.recovery else {
            return;
        };
        let buffer = editor.read(cx).buffer();
        if buffer.is_dirty() {
            recovery.keep(editor.entity_id().as_u64(), buffer.version(), buffer.path(), || buffer.text()).ok();
        }
    }

    /// What is done every little while: unsaved text is kept aside, and
    /// while the window is the one in front, the disk is looked at for
    /// what something else has changed. Returns what to look at off the
    /// main thread: the folder, its files, and the places worked out from
    /// those files if they still are the ones to look at.
    #[allow(clippy::type_complexity)]
    fn keep_house(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<(PathBuf, std::sync::Arc<Vec<PathBuf>>, Option<std::sync::Arc<Vec<PathBuf>>>)> {
        frame_log::count("on.housekeeping");
        if let Err(cause) = self.keep_unsaved(cx)
            && self.error.is_none()
        {
            self.error = Some(format!("Unsaved text could not be kept aside: {cause}").into());
            cx.notify();
        }
        // Nobody is changing files under a window that is not being worked
        // in, as far as its user can tell; it catches up when it comes to
        // the front. (A watcher, where there is one, keeps it current all
        // the same: what it tells of costs nothing to wait for.)
        let look = if window.is_window_active() { self.look_at_disk(cx) } else { None };
        self.save_on_its_own(true, window, cx);
        let project = self.project.read(cx);
        self.looked_over = project.tabs().iter().map(|tab| (tab.entity_id(), tab.read(cx).buffer().version())).collect();
        look
    }

    /// Looks at the open files for what something else has written to
    /// them, and says which folders are to be looked at.
    ///
    /// Where the open folder is watched, the system tells of what changes
    /// in it, and only the tabs of files outside it are looked at here.
    /// Looking at the folders every little while is what is done where no
    /// watcher could be started, or it was turned off.
    #[allow(clippy::type_complexity)]
    fn look_at_disk(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<(PathBuf, std::sync::Arc<Vec<PathBuf>>, Option<std::sync::Arc<Vec<PathBuf>>>)> {
        let project = self.project.read(cx);
        if project.is_watched() {
            let watched = project.root().map(Path::to_path_buf);
            if self.notice_tabs_overtaken(watched.as_deref(), cx) {
                self.project.update(cx, |project, cx| project.read_tabs_again(cx));
            }
            return None;
        }
        if self.notice_tabs_overtaken(None, cx) {
            self.refresh_files(cx);
        }

        let project = self.project.read(cx);
        let root = project.root()?.to_path_buf();
        if self.resting_looks > 0 {
            self.resting_looks -= 1;
            return None;
        }
        let files = project.files();
        let places = self.watched.as_ref().filter(|watched| std::sync::Arc::ptr_eq(&watched.files, &files)).map(|watched| watched.places.clone());
        Some((root, files, places))
    }

    /// Catches up with what may have changed while another application
    /// was in front.
    fn came_to_front(&mut self, cx: &mut Context<Self>) {
        let project = self.project.read(cx);
        if !project.is_watched() {
            self.refresh_files(cx);
            return;
        }
        // The watcher has kept the folder current. Tabs of files outside
        // it may not be, and a language server that was missing may have
        // been installed meanwhile.
        let watched = project.root().map(Path::to_path_buf);
        if self.notice_tabs_overtaken(watched.as_deref(), cx) {
            self.project.update(cx, |project, cx| project.read_tabs_again(cx));
        }
        self.language_servers.update(cx, |servers, cx| servers.retry_failed(cx));
    }

    /// Goes over the tabs whose files something else has written to, other
    /// than those of files inside `left_to_watcher`. The user is told once
    /// of each that has unsaved changes. Says whether one without unsaved
    /// changes is to be read again.
    fn notice_tabs_overtaken(&mut self, left_to_watcher: Option<&Path>, cx: &mut Context<Self>) -> bool {
        let tabs = self.project.read(cx).tabs().to_vec();
        let mut read_again = false;
        let mut open = HashSet::new();
        for tab in &tabs {
            let id = tab.entity_id();
            open.insert(id);
            let buffer = tab.read(cx).buffer();
            if left_to_watcher.is_some_and(|folder| buffer.path().is_some_and(|path| path.starts_with(folder))) {
                continue;
            }
            if !buffer.changed_on_disk() {
                self.overtaken.remove(&id);
            } else if !buffer.is_dirty() {
                read_again = true;
            } else if self.overtaken.insert(id) {
                // Unsaved work is never replaced by what is on disk; the
                // user is told once, and asked when the file is saved.
                let name = tab_title(buffer);
                self.error = Some(format!("{name} has changed on disk while it has unsaved changes here. Saving it will ask which to keep.").into());
                cx.notify();
            }
        }
        self.overtaken.retain(|tab| open.contains(tab));
        read_again
    }

    /// Takes in how the folders were just seen on disk. If they are the
    /// folders seen before and one of them has been written to since,
    /// the open folder is read again.
    fn folders_seen(&mut self, seen: Watched, cx: &mut Context<Self>) {
        let changed = self.watched.as_ref().is_some_and(|watched| std::sync::Arc::ptr_eq(&watched.places, &seen.places) && watched.marks != seen.marks);
        self.watched = Some(seen);
        if changed {
            // Something that keeps writing, a build for one, is not
            // followed step for step.
            self.resting_looks = 2;
            self.refresh_files(cx);
        }
    }

    /// Saves the files with unsaved changes, if the settings ask for files
    /// to be saved on their own: all of them, or with `settled_only` those
    /// that have been left alone for a moment. The text is written as it
    /// is. A file that settles something when saved, such as the settings,
    /// waits for a save that is asked for, and so does a file that
    /// something else has written to.
    fn save_on_its_own(&mut self, settled_only: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !Settings::get(cx).auto_save {
            return;
        }
        let tabs = self.project.read(cx).tabs().to_vec();
        let special: Vec<PathBuf> = cx
            .try_global::<SettingsFile>()
            .map(|file| vec![file.0.clone(), file.keys(), file.mcp_servers()])
            .unwrap_or_default()
            .iter()
            .filter_map(|file| file.canonicalize().ok())
            .collect();
        let mut saved = false;
        for tab in &tabs {
            let buffer = tab.read(cx).buffer();
            let Some(path) = buffer.path().map(Path::to_path_buf) else {
                continue;
            };
            let settled = !settled_only || self.looked_over.get(&tab.entity_id()) == Some(&buffer.version());
            if !buffer.is_dirty() || !settled || buffer.changed_on_disk() || special.contains(&path) {
                continue;
            }
            self.keep_before_writing(tab, cx);
            match tab.update(cx, |editor, cx| editor.save_as_it_is(cx)) {
                Ok(()) => saved = true,
                Err(cause) => self.error = Some(format!("Could not save {}: {cause}", path.display()).into()),
            }
        }
        if saved {
            // What git says of the files has changed, and the title may
            // have been saying one of them is unsaved.
            self.keep_unsaved(cx).ok();
            self.project.update(cx, |project, cx| project.reindex(cx));
            self.update_title(window, cx);
            cx.notify();
        }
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
            beside: project.pane_tabs(Pane::Second).into_iter().filter_map(|tab| path(&project.tabs()[tab])).collect(),
            resting: project.shown_in(project.active_pane().other()).and_then(path),
            split: project.is_split().then_some(self.split),
            recent: self.recent_folders.clone(),
            breakpoints: self.debugger.read(cx).saved_breakpoints(),
            conditions: self.debugger.read(cx).saved_terms(),
            pass_errors: !self.debugger.read(cx).stops_on_errors(),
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

    /// Control-Shift-G: what has changed since the last commit, with the
    /// keyboard in the commit message.
    fn show_changes(&mut self, _: &ShowChanges, window: &mut Window, cx: &mut Context<Self>) {
        if self.project.read(cx).root().is_none() {
            self.error = Some("Open a folder first (Cmd-Shift-O) to see its changes.".into());
            cx.notify();
            return;
        }
        self.side_bar = SideBar::Changes;
        self.side_bar_visible = true;
        // Git is asked afresh, in case something outside the editor changed.
        self.refresh_files(cx);
        window.focus(&self.changes_panel.focus_handle(cx));
        cx.notify();
    }

    /// Shows what has changed in a file since the last commit, the two
    /// texts side by side, over the tabs.
    fn show_diff(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        self.show_diff_at(path, 0, window, cx);
    }

    /// Like [`Self::show_diff`], opening on the change numbered `start_at`.
    fn show_diff_at(&mut self, path: &Path, start_at: usize, window: &mut Window, cx: &mut Context<Self>) {
        // Of a file open in a tab it is the text in the tab that counts,
        // saved or not.
        let tab = self.project.read(cx).tabs().iter().find(|tab| tab.read(cx).buffer().path() == Some(path)).cloned();
        let current = tab.as_ref().map(|tab| tab.read(cx).text());
        // Which of the changes go into the next commit can be chosen
        // where what is compared is what a commit would take: the file as
        // it is saved.
        let saved = tab.is_none_or(|tab| !tab.read(cx).buffer().is_dirty());
        let share = saved.then(|| self.changes_panel.read(cx).share_of(path));
        let name = self.shown(path, cx);
        let diff = cx.new(|cx| DiffView::against(path, name, Against::Commit, current, share, start_at, cx));
        self.put_up_diff(diff, window, cx);
    }

    /// Shows a comparison over the tabs and listens to it.
    fn put_up_diff(&mut self, diff: Entity<DiffView>, window: &mut Window, cx: &mut Context<Self>) {
        cx.subscribe_in(&diff, window, |this, diff, event, window, cx| {
            let (at, is_review) = (diff.read(cx).at(), diff.read(cx).is_review());
            match event {
                DiffEvent::Chosen(path, share) => {
                    this.changes_panel.update(cx, |panel, cx| panel.set_share(path, share.clone(), cx));
                }
                DiffEvent::Closed => {
                    this.diff = None;
                    match &this.graph_view {
                        Some(graph) => window.focus(&graph.focus_handle(cx)),
                        None => this.focus_tab(window, cx),
                    }
                    cx.notify();
                }
                DiffEvent::Open(path, line) => {
                    let reviewed = this.review.as_ref().filter(|_| is_review).and_then(|review| this.review_editor(&review.files[review.at], cx));
                    match reviewed.and_then(|editor| this.project.read(cx).tabs().iter().position(|tab| *tab == editor)) {
                        Some(tab) => {
                            this.diff = None;
                            this.project.update(cx, |project, cx| project.activate(tab, cx));
                            this.focus_tab(window, cx);
                        }
                        None => this.open_path(path, window, cx),
                    }
                    if let (None, Some(editor)) = (&this.error, this.active_editor(cx)) {
                        editor.update(cx, |editor, cx| editor.go_to(*line, 1, cx));
                    }
                    cx.notify();
                }
                DiffEvent::Reverted(path, text, count) => match this.review.as_mut().filter(|_| is_review) {
                    Some(review) => {
                        review.undone += count;
                        let review_at = review.at;
                        this.undo_reviewed(review_at, text, cx);
                        this.show_review(review_at, true, at, window, cx);
                    }
                    None => this.revert_own_change(path, text, at, window, cx),
                },
                DiffEvent::Kept(text, count) => {
                    if let Some(review) = this.review.as_mut().filter(|_| is_review) {
                        review.kept += count;
                        review.files[review.at].before = text.clone();
                        let review_at = review.at;
                        this.show_review(review_at, true, at, window, cx);
                    }
                }
                DiffEvent::OtherFile(next) => {
                    if let Some(review) = this.review.as_ref().filter(|_| is_review) {
                        let count = review.files.len();
                        let other = if *next { (review.at + 1) % count } else { (review.at + count - 1) % count };
                        this.show_review(other, *next, 0, window, cx);
                    }
                }
            }
        })
        .detach();
        window.focus(&diff.focus_handle(cx));
        self.diff = Some(diff);
        self.error = None;
        cx.notify();
    }

    /// Goes through what the assistant changed in its last turn that changed
    /// files, file by file and change by change, each to be kept or undone.
    /// A going through that was left is taken up where it was.
    fn review_changes(&mut self, _: &ReviewChanges, window: &mut Window, cx: &mut Context<Self>) {
        let Some((turn, files)) = self.ai_panel.update(cx, |panel, cx| panel.changes_to_review(cx)) else {
            self.error = Some("The assistant has changed nothing to go through, or is still at work.".into());
            cx.notify();
            return;
        };
        let at = match &self.review {
            Some(review) if review.turn == turn => review.at,
            _ => {
                self.review = Some(Review { turn, files, at: 0, kept: 0, undone: 0, finished: false });
                0
            }
        };
        self.show_review(at, true, 0, window, cx);
    }

    /// The tab a file of the going through is in, if it is open.
    fn review_editor(&self, file: &ChangedFile, cx: &App) -> Option<Entity<Editor>> {
        let project = self.project.read(cx);
        file.editor
            .upgrade()
            .filter(|editor| project.tabs().contains(editor))
            .or_else(|| file.path.as_ref().and_then(|path| project.tab_for_path(path, cx)).map(|tab| project.tabs()[tab].clone()))
    }

    /// Shows the file numbered `at` of the going through, or the first
    /// after it, or before it, that has something left to go through,
    /// opening on the change numbered `start_at`. Once nothing is left, the
    /// going through ends, and the chat says how it went.
    fn show_review(&mut self, at: usize, forward: bool, start_at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(review) = &self.review else {
            return;
        };
        let count = review.files.len();
        for step in 0..count {
            let index = if forward { (at + step) % count } else { (at + count - step) % count };
            let file = &review.files[index];
            // A file that is in no tab is as it is on disk; a file the
            // assistant made that is in neither has been let go of.
            let current = match (self.review_editor(file, cx), &file.path) {
                (Some(editor), _) => editor.read(cx).text(),
                (None, Some(path)) => std::fs::read_to_string(path).unwrap_or_default(),
                // An untitled tab that was closed took its text with it.
                (None, None) => continue,
            };
            if current == file.before {
                continue;
            }
            let path = file.path.clone().unwrap_or_else(|| PathBuf::from(&file.name));
            let against = Against::Before { text: file.before.clone(), file: index + 1, of: count };
            let (name, start_at) = (file.name.clone(), if step == 0 { start_at } else { 0 });
            let diff = cx.new(|cx| DiffView::against(&path, name, against, Some(current), None, start_at, cx));
            if let Some(review) = self.review.as_mut() {
                review.at = index;
            }
            self.put_up_diff(diff, window, cx);
            return;
        }
        // What is left of it is what was kept, which a later going through
        // of the same turn is not to show again.
        let (kept, undone, finished) = (review.kept, review.undone, review.finished);
        if let Some(review) = self.review.as_mut() {
            review.finished = true;
        }
        self.diff = None;
        if finished {
            self.error = Some("Nothing the assistant changed is left to go through.".into());
        } else {
            let changes = |count: usize| if count == 1 { "1 change".to_string() } else { format!("{count} changes") };
            let said = format!("Review done: {} kept, {} undone. Nothing is saved yet.", changes(kept), changes(undone));
            self.ai_panel.update(cx, |panel, cx| panel.tell(&said, cx));
        }
        self.focus_tab(window, cx);
        cx.notify();
    }

    /// Gives the file numbered `at` of the going through the text it has
    /// once changes are undone: in its tab, unsaved, as one step that
    /// Cmd-Z takes back. A file the assistant made, undone to nothing and
    /// never saved, is closed.
    fn undo_reviewed(&mut self, at: usize, text: &str, cx: &mut Context<Self>) {
        let Some(review) = &self.review else {
            return;
        };
        let file = &review.files[at];
        let editor = match (self.review_editor(file, cx), &file.path) {
            (Some(editor), _) => editor,
            (None, Some(path)) => match self.project.update(cx, |project, cx| project.open_or_create(path, cx)) {
                Ok(editor) => editor,
                Err(cause) => {
                    self.error = Some(format!("{} could not be opened to undo the change: {cause}.", file.name).into());
                    return;
                }
            },
            (None, None) => return,
        };
        let never_saved = file.path.as_ref().is_none_or(|path| !path.exists());
        if file.created && text.is_empty() && never_saved {
            let tab = self.project.read(cx).tabs().iter().position(|tab| *tab == editor);
            if let Some(tab) = tab {
                editor.update(cx, |editor, cx| set_text(editor, "", cx));
                self.project.update(cx, |project, cx| project.close(tab, cx));
            }
            return;
        }
        editor.update(cx, |editor, cx| set_text(editor, text, cx));
    }

    /// Takes one change of one's own back to what the last commit has, in
    /// the file's tab, unsaved, and shows the comparison again.
    fn revert_own_change(&mut self, path: &Path, text: &str, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        match self.project.update(cx, |project, cx| project.open_or_create(path, cx)) {
            Ok(editor) => editor.update(cx, |editor, cx| set_text(editor, text, cx)),
            Err(cause) => {
                self.error = Some(format!("{} could not be opened to revert the change: {cause}.", self.shown(path, cx)).into());
                cx.notify();
                return;
            }
        }
        self.show_diff_at(path, at, window, cx);
    }

    /// What has changed since the last commit in the file on screen.
    fn show_file_changes(&mut self, _: &ShowFileChanges, window: &mut Window, cx: &mut Context<Self>) {
        if self.diff.take().is_some() {
            self.focus_tab(window, cx);
            cx.notify();
            return;
        }
        let path = self.active_editor(cx).and_then(|editor| editor.read(cx).buffer().path().map(Path::to_path_buf));
        match path {
            Some(path) => self.show_diff(&path, window, cx),
            None => {
                self.error = Some("Only a saved file has a last commit to be compared with.".into());
                cx.notify();
            }
        }
    }

    /// Throws away what has changed in a file since the last commit, after
    /// asking. A file git has nothing of goes to the Trash instead.
    fn discard_change(&mut self, path: PathBuf, status: FileStatus, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.shown(&path, cx);
        let is_new = status == FileStatus::Added;
        let (question, detail, yes) = match is_new {
            true => (
                format!("Move {shown} to the Trash?"),
                "The file is new: git has nothing of it to go back to. It goes to the Trash, where it can be put back from.",
                "Move to Trash",
            ),
            false => (
                format!("Discard the changes to {shown}?"),
                "The file goes back to what the last commit has. What has changed in it since cannot be brought back.",
                "Discard Changes",
            ),
        };
        let answer = window.prompt(PromptLevel::Warning, &question, Some(detail), &[yes, "Cancel"], cx);
        cx.spawn_in(window, async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            let trashed = this.update_in(cx, |this, _, _| if is_new { (this.trash)(&path) } else { Ok(()) });
            let Ok(trashed) = trashed else {
                return;
            };
            let file = path.clone();
            let done = cx
                .background_spawn(async move {
                    trashed?;
                    if is_new { git::forget(&file) } else { git::restore(&file) }
                })
                .await;
            this.update_in(cx, |this, _, cx| {
                let outcome = done.map(|()| if is_new { format!("Moved {shown} to the Trash.") } else { format!("Discarded the changes to {shown}.") });
                if outcome.is_ok() {
                    this.project.update(cx, |project, cx| {
                        let on_file = |editor: &Entity<Editor>, cx: &App| editor.read(cx).buffer().path() == Some(path.as_path());
                        if is_new {
                            while let Some(index) = project.tabs().iter().position(|tab| on_file(tab, cx)) {
                                project.close(index, cx);
                            }
                        } else if let (Some(tab), Ok(fresh)) = (project.tabs().iter().find(|tab| on_file(tab, cx)).cloned(), Buffer::open(&path)) {
                            // What was typed and not saved was part of
                            // the changes, and goes with them.
                            tab.update(cx, |tab, cx| tab.reload(fresh, cx));
                        }
                    });
                    if this.diff.as_ref().is_some_and(|diff| diff.read(cx).path() == path) {
                        this.diff = None;
                    }
                }
                this.changes_panel.update(cx, |panel, cx| panel.report(outcome.map_err(|reason| format!("Could not discard the changes to {shown}: {reason}")), cx));
                this.refresh_files(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The source control panel, shown for something done from elsewhere
    /// to say in how it went. `false` if there is no folder to have one.
    fn changes_on_show(&mut self, cx: &mut Context<Self>) -> bool {
        if self.project.read(cx).branch().is_none() {
            self.error = Some("The open folder is not a git repository.".into());
            cx.notify();
            return false;
        }
        self.side_bar = SideBar::Changes;
        self.side_bar_visible = true;
        cx.notify();
        true
    }

    /// Offers the branches there are, to switch to one or start another.
    fn switch_branch(&mut self, _: &SwitchBranch, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.project.read(cx).root().map(Path::to_path_buf).filter(|_| self.changes_on_show(cx)) else {
            return;
        };
        let listing = cx.background_spawn(async move { git::branches(&root) });
        self.listing_branches = Some(cx.spawn_in(window, async move |this, cx| {
            let branches = listing.await;
            this.update_in(cx, |this, window, cx| {
                this.listing_branches = None;
                let mut names = vec!["New branch…".to_string()];
                names.extend(branches.iter().map(|branch| match (branch.current, branch.remote) {
                    (true, _) => format!("{}  (here now)", branch.name),
                    (false, true) => format!("{}  (not here yet)", branch.name),
                    (false, false) => branch.name.clone(),
                }));
                this.show_picker(cx.new(|cx| Picker::choices(names, "Switch to which branch?", cx)), window, cx);
                this.choosing = Some(Choosing::Branch(branches));
            })
            .ok();
        }));
    }

    /// Asks for the name of a branch to start where the folder is now.
    fn new_branch(&mut self, _: &NewBranch, window: &mut Window, cx: &mut Context<Self>) {
        if self.changes_on_show(cx) {
            self.ask_name(Naming::Branch, "", "Enter starts a branch from where the folder is now, and switches to it".to_string(), window, cx);
        }
    }

    /// Cmd-Shift-D: the debugger in the side bar, or the file again if the
    /// keyboard is already there.
    fn show_debug(&mut self, _: &ShowDebug, window: &mut Window, cx: &mut Context<Self>) {
        if self.project.read(cx).root().is_none() {
            self.error = Some("Open a folder first (Cmd-Shift-O): it is the folder's program that is debugged.".into());
            cx.notify();
            return;
        }
        let panel = self.debug_panel.focus_handle(cx);
        if self.side_bar == SideBar::Debug && self.side_bar_visible && panel.is_focused(window) {
            self.focus_tab(window, cx);
            return;
        }
        self.side_bar = SideBar::Debug;
        self.side_bar_visible = true;
        window.focus(&panel);
        cx.notify();
    }

    /// Cmd-Shift-M: every problem the language servers have found, in the
    /// side bar, or the file again if the keyboard is already there.
    fn show_problems(&mut self, _: &ShowProblems, window: &mut Window, cx: &mut Context<Self>) {
        if self.project.read(cx).root().is_none() {
            self.error = Some("Open a folder first (Cmd-Shift-O): the problems listed are those of its files.".into());
            cx.notify();
            return;
        }
        let panel = self.problems_panel.focus_handle(cx);
        if self.side_bar == SideBar::Problems && self.side_bar_visible && panel.is_focused(window) {
            self.focus_tab(window, cx);
            return;
        }
        self.side_bar = SideBar::Problems;
        self.side_bar_visible = true;
        window.focus(&panel);
        cx.notify();
    }

    /// Shows the file a problem is in, with the cursor where it starts.
    /// Shows the last run of the tests in the side bar, or goes back to
    /// the file from there.
    fn show_tests(&mut self, _: &ShowTests, window: &mut Window, cx: &mut Context<Self>) {
        let panel = self.tests_panel.focus_handle(cx);
        if self.side_bar == SideBar::Tests && self.side_bar_visible && panel.is_focused(window) {
            self.focus_tab(window, cx);
            return;
        }
        self.side_bar = SideBar::Tests;
        self.side_bar_visible = true;
        window.focus(&panel);
        cx.notify();
    }

    /// Cmd-Shift-T: runs the folder's tests, with everything saved first so
    /// that what is tested is what is on screen, and shows the panel.
    fn run_tests(&mut self, _: &RunTests, window: &mut Window, cx: &mut Context<Self>) {
        self.run_tests_with(window, cx, |panel, cx| panel.run(cx));
    }

    /// Cmd-Alt-T: runs the test around the cursor, or the module or class
    /// of tests it is in, saved first like the rest.
    fn run_test_at_cursor(&mut self, _: &RunTestAtCursor, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.active_editor(cx) else {
            self.error = Some("Open a test file first: the test at the cursor is run.".into());
            cx.notify();
            return;
        };
        let editor = editor.read(cx);
        let Some(file) = editor.buffer().path().map(Path::to_path_buf) else {
            self.error = Some("This tab has no file yet, so it has no tests to run.".into());
            cx.notify();
            return;
        };
        let scopes = editor.buffer().scopes_at(editor.cursor());
        self.run_tests_with(window, cx, move |panel, cx| panel.run_at(&file, &scopes, cx));
    }

    /// Saves everything, so that what is tested is what is on screen, then
    /// starts a run of the tests with `start` and shows the panel.
    fn run_tests_with(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        start: impl FnOnce(&mut TestsPanel, &mut Context<TestsPanel>) -> Result<(), String>,
    ) {
        self.save_all_tabs(cx);
        match self.tests_panel.update(cx, start) {
            Ok(()) => {
                self.side_bar = SideBar::Tests;
                self.side_bar_visible = true;
                let panel = self.tests_panel.focus_handle(cx);
                // Typing goes on in the file while the tests run.
                if self.active_editor(cx).is_none() {
                    window.focus(&panel);
                }
            }
            Err(said) => self.error = Some(said.into()),
        }
        cx.notify();
    }

    fn stop_tests(&mut self, _: &StopTests, _: &mut Window, cx: &mut Context<Self>) {
        self.tests_panel.update(cx, |panel, cx| panel.stop(cx));
    }

    /// Shows where a test failed: its file, at the line if known.
    fn open_test_place(&mut self, path: &Path, line: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.project.read(cx).root().map(Path::to_path_buf) else {
            return;
        };
        self.open_path(&root.join(path), window, cx);
        if self.error.is_some() {
            return;
        }
        if let (Some(line), Some(editor)) = (line, self.active_editor(cx)) {
            editor.update(cx, |editor, cx| editor.go_to(line, 1, cx));
        }
    }

    fn open_problem(&mut self, problem: &Problem, window: &mut Window, cx: &mut Context<Self>) {
        self.open_path(&problem.path, window, cx);
        let on_file = |editor: &Entity<Editor>, cx: &App| editor.read(cx).buffer().path() == Some(problem.path.as_path());
        if let Some(editor) = self.active_editor(cx).filter(|editor| on_file(editor, cx)) {
            editor.update(cx, |editor, cx| {
                let offset = problem.offset(editor.buffer());
                editor.select_range(offset..offset, cx);
            });
        }
    }

    /// F5: starts debugging, with everything saved first so that what is
    /// built is what is on screen; or lets a stopped program go on.
    fn start_debugging(&mut self, _: &StartDebugging, _: &mut Window, cx: &mut Context<Self>) {
        if self.debugger.read(cx).state() == debugger::State::Idle {
            if self.project.read(cx).root().is_none() {
                self.error = Some("Open a folder first (Cmd-Shift-O): it is the folder's program that is debugged.".into());
                cx.notify();
                return;
            }
            self.save_all_tabs(cx);
            self.side_bar = SideBar::Debug;
            self.side_bar_visible = true;
        }
        self.debugger.update(cx, |debugger, cx| debugger.start_or_continue(cx));
        cx.notify();
    }

    /// Asks which of the ways to debug the folder to use, even if one was
    /// chosen before.
    fn choose_debug_target(&mut self, _: &ChooseDebugTarget, _: &mut Window, cx: &mut Context<Self>) {
        self.save_all_tabs(cx);
        self.side_bar = SideBar::Debug;
        self.side_bar_visible = true;
        self.debugger.update(cx, |debugger, cx| debugger.choose(cx));
        cx.notify();
    }

    fn restart_debugging(&mut self, _: &RestartDebugging, _: &mut Window, cx: &mut Context<Self>) {
        self.save_all_tabs(cx);
        self.debugger.update(cx, |debugger, cx| debugger.restart(cx));
    }

    /// F9: a breakpoint on the line of the cursor, or none any more.
    fn toggle_breakpoint(&mut self, _: &ToggleBreakpoint, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = self.active_editor(cx) {
            editor.update(cx, |editor, cx| editor.toggle_breakpoint_at_cursor(cx));
        }
    }

    /// The file and line of the cursor, counted from nought, if the file
    /// is one a program could be stopped in.
    fn place_of_cursor(&self, cx: &App) -> Option<(PathBuf, usize)> {
        let editor = self.active_editor(cx)?;
        let editor = editor.read(cx);
        let line = editor.buffer().offset_to_position(editor.selected_range().end).line;
        Some((editor.buffer().path()?.to_path_buf(), line))
    }

    /// Shift-F9: asks what must be true for the breakpoint on the line of
    /// the cursor to stop the program. A line without one gets one.
    fn edit_breakpoint_condition(&mut self, _: &EditBreakpointCondition, window: &mut Window, cx: &mut Context<Self>) {
        match self.place_of_cursor(cx) {
            Some((path, line)) => self.ask_breakpoint_condition(path, line, window, cx),
            None => {
                self.error = Some("A breakpoint needs a line of a saved file to be on.".into());
                cx.notify();
            }
        }
    }

    fn ask_breakpoint_condition(&mut self, path: PathBuf, line: usize, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.debugger.read(cx).terms_of(&path, line).condition.unwrap_or_default();
        let hint = format!("Stop at line {} only when this is true there, such as count > 3", line + 1);
        self.show_picker(cx.new(|cx| Picker::text(&current, hint, cx)), window, cx);
        self.naming = Some(Naming::BreakpointCondition(path, line));
    }

    /// Asks how many times the line of the cursor must be reached before
    /// its breakpoint stops the program.
    fn edit_breakpoint_hits(&mut self, _: &EditBreakpointHits, window: &mut Window, cx: &mut Context<Self>) {
        let Some((path, line)) = self.place_of_cursor(cx) else {
            self.error = Some("A breakpoint needs a line of a saved file to be on.".into());
            cx.notify();
            return;
        };
        let current = self.debugger.read(cx).terms_of(&path, line).hits.unwrap_or_default();
        let hint = format!("Stop at line {} only once it has been reached this many times, such as 5", line + 1);
        self.show_picker(cx.new(|cx| Picker::text(&current, hint, cx)), window, cx);
        self.naming = Some(Naming::BreakpointHits(path, line));
    }

    /// Ctrl-F10: runs the program to the line of the cursor and stops it
    /// there. A program not running yet is started, as F5 would.
    fn run_to_cursor(&mut self, _: &RunToCursor, _: &mut Window, cx: &mut Context<Self>) {
        let Some((path, line)) = self.place_of_cursor(cx) else {
            self.error = Some("The program can only be run to a line of a saved file.".into());
            cx.notify();
            return;
        };
        if self.debugger.read(cx).state() == debugger::State::Idle {
            if self.project.read(cx).root().is_none() {
                self.error = Some("Open a folder first (Cmd-Shift-O): it is the folder's program that is debugged.".into());
                cx.notify();
                return;
            }
            self.save_all_tabs(cx);
            self.side_bar = SideBar::Debug;
            self.side_bar_visible = true;
        }
        self.debugger.update(cx, |debugger, cx| debugger.run_to(&path, line, cx));
        cx.notify();
    }

    /// Opens the file that says what to debug in this folder, with an
    /// example in it if it is new.
    fn open_debug_configurations(&mut self, _: &OpenDebugConfigurations, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.project.read(cx).root().map(Path::to_path_buf) else {
            self.error = Some("Open a folder first (Cmd-Shift-O): the file belongs to a folder.".into());
            cx.notify();
            return;
        };
        let file = debugger::config_file(&root);
        if !file.exists() {
            let written = file
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| std::fs::write(&file, debugger::TEMPLATE));
            if let Err(cause) = written {
                self.error = Some(format!("Could not create the file of debug configurations: {cause}").into());
                cx.notify();
                return;
            }
            self.refresh_files(cx);
        }
        self.open_path(&file, window, cx);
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
            // The second pane is there while it has tabs.
            Panel::Split => return,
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
                    log_redraws_of(&terminal, "by.terminal", cx);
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
        let in_side_bar = self.search_panel.focus_handle(cx).is_focused(window)
            || self.changes_panel.focus_handle(cx).is_focused(window)
            || self.debug_panel.focus_handle(cx).is_focused(window)
            || self.problems_panel.focus_handle(cx).is_focused(window)
            || self.tests_panel.focus_handle(cx).is_focused(window);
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
                Panel::Split => self.split = 0.5,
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
        if panel == Panel::Split {
            // Neither pane gets too narrow to read in.
            let (left, width) = self.tabs_span(window, cx);
            let least = (px(MIN_PANE_WIDTH) / width.max(px(1.))).min(0.5);
            self.split = ((event.position.x - left) / width.max(px(1.))).clamp(least, 1. - least);
            cx.notify();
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
                Panel::Split => "split-edge",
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
            // Drawn where the panes are, by whoever knows their width.
            Panel::Split => upright(edge),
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

    /// Where the tabs are, between the panels beside them: the left edge
    /// and the width.
    fn tabs_span(&self, window: &Window, cx: &App) -> (Pixels, Pixels) {
        let has_side_bar = self.side_bar_visible && self.project.read(cx).root().is_some();
        let left = if has_side_bar { self.side_bar_width } else { px(0.) };
        let right = if self.ai_panel_visible { self.ai_panel_width } else { px(0.) };
        (left, (window.viewport_size().width - left - right).max(px(0.)))
    }

    fn active_editor(&self, cx: &App) -> Option<Entity<Editor>> {
        self.project.read(cx).active_editor().cloned()
    }

    /// Cmd-Backslash: the tab goes to the other pane, which opens it if
    /// there was one pane only.
    fn move_tab_to_other_pane(&mut self, _: &MoveTabToOtherPane, window: &mut Window, cx: &mut Context<Self>) {
        self.project.update(cx, |project, cx| project.move_to_other_pane(cx));
        self.focus_tab(window, cx);
    }

    fn focus_other_pane(&mut self, _: &FocusOtherPane, window: &mut Window, cx: &mut Context<Self>) {
        self.project.update(cx, |project, cx| project.focus_other_pane(cx));
        self.focus_tab(window, cx);
    }

    fn join_panes(&mut self, _: &JoinPanes, window: &mut Window, cx: &mut Context<Self>) {
        self.project.update(cx, |project, cx| project.join_panes(cx));
        self.focus_tab(window, cx);
    }

    /// Gives the keyboard to the tab on screen.
    fn focus_tab(&self, window: &mut Window, cx: &App) {
        match self.project.read(cx).active_editor() {
            Some(editor) => window.focus(&editor.focus_handle(cx)),
            None => window.focus(&self.focus_handle),
        }
    }

    /// Gives the keyboard to what the user is looking at: the settings, a
    /// comparison, a rebase plan or the graph if one lies over the text,
    /// or else the text.
    fn focus_what_is_in_front(&self, window: &mut Window, cx: &App) {
        match (&self.settings_view, &self.diff, &self.rebase_plan, &self.graph_view) {
            (Some(settings), ..) => window.focus(&settings.focus_handle(cx)),
            (None, Some(diff), ..) => window.focus(&diff.focus_handle(cx)),
            (None, None, Some(plan), _) => window.focus(&plan.focus_handle(cx)),
            (None, None, None, Some(graph)) => window.focus(&graph.focus_handle(cx)),
            (None, None, None, None) => self.focus_tab(window, cx),
        }
    }

    /// Follows a change of tab with the keyboard focus, unless the user is
    /// typing to the AI: an edit it makes in another file must not pull the
    /// cursor out of the prompt. Nor does a tab that changes under a
    /// comparison on show take the keys from it.
    fn focus_active_tab(&self, window: &mut Window, cx: &App) {
        if self.ai_panel.read(cx).is_input_focused(window, cx) {
            return;
        }
        match (&self.diff, &self.rebase_plan, &self.graph_view) {
            (Some(diff), _, _) => window.focus(&diff.focus_handle(cx)),
            (None, Some(plan), _) => window.focus(&plan.focus_handle(cx)),
            (None, None, Some(graph)) => window.focus(&graph.focus_handle(cx)),
            (None, None, None) => self.focus_tab(window, cx),
        }
    }

    /// Picks up files created, removed, renamed or rewritten on disk.
    fn refresh_files(&mut self, cx: &mut Context<Self>) {
        self.project
            .update(cx, |project, cx| project.files_changed(cx));
    }

    /// Opens a file in a tab and moves the keyboard there.
    pub fn open_path(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        // A file is opened to be worked in: what was being compared goes,
        // and so do the settings.
        self.diff = None;
        self.settings_view = None;
        self.graph_view = None;
        self.rebase_plan = None;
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

    /// Opens what was dropped on the window: a folder dropped alone becomes
    /// the open folder, and files open in tabs.
    fn open_dropped(&mut self, paths: &[PathBuf], window: &mut Window, cx: &mut Context<Self>) {
        if let [folder] = paths
            && folder.is_dir()
        {
            return self.open_from_outside(folder, window, cx);
        }
        let files: Vec<&PathBuf> = paths.iter().filter(|path| !path.is_dir()).collect();
        if files.len() < paths.len() {
            self.error = Some("A folder is opened by dropping it alone.".into());
        }
        for file in files {
            self.open_path(file, window, cx);
        }
        cx.activate(true);
        cx.notify();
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
            // What may follow is the end of the run: no record of a tab
            // closed a moment ago is to be taken for text left behind.
            self.keep_unsaved(cx).ok();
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
                Ok(1) => {
                    // The unsaved text was given up, the records with it.
                    if let Some(recovery) = &mut this.recovery {
                        recovery.clear();
                    }
                    then(this, window, cx);
                }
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

    /// File ▸ Open…: files to open in tabs, or a folder to work in. One
    /// asks to open what one has, without first sorting it into a file or
    /// a folder: with files alone to pick, a folder picked left the
    /// panel's Open button grey, and nothing said why.
    fn open_file(&mut self, _: &OpenFile, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: true,
            multiple: true,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            this.update_in(cx, |this, window, cx| this.open_chosen(paths, window, cx)).ok();
        })
        .detach();
    }

    /// Opens what was picked in the panel: a folder among it becomes the
    /// open folder, once what is unsaved has been asked about, and the
    /// files picked are opened in tabs, after it if there is one.
    pub fn open_chosen(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let (folders, files): (Vec<PathBuf>, Vec<PathBuf>) = paths.into_iter().partition(|path| path.is_dir());
        let open_files = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            for path in &files {
                this.open_path(path, window, cx);
            }
        };
        match folders.into_iter().next() {
            Some(folder) => self.confirm_discard_all(window, cx, move |this, window, cx| {
                this.set_folder(&folder, window, cx);
                open_files(this, window, cx);
            }),
            None => open_files(self, window, cx),
        }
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
        // What was being debugged belonged to the folder that was open.
        self.debugger.update(cx, |debugger, cx| debugger.stop(cx));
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
        if !editor.read(cx).buffer().changed_on_disk() {
            self.save_named_tab(editor, window, cx, then);
            return;
        }
        // Something else has written to the file since it was read or
        // saved here: which of the two is kept is for the user to say.
        let name = tab_title(editor.read(cx).buffer());
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("{name} has changed on disk."),
            Some("Something else has written to the file since it was opened or last saved here. Overwriting replaces that with the text in the tab; reloading replaces the text in the tab with the file."),
            &["Overwrite", "Reload from Disk", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            this.update_in(cx, |this, window, cx| match answer {
                Ok(0) => this.save_named_tab(editor, window, cx, then),
                Ok(1) => this.reload_tab(&editor, window, cx),
                _ => {}
            })
            .ok();
        })
        .detach();
    }

    /// Gives up the text of a tab for its file as it is on disk.
    fn reload_tab(&mut self, editor: &Entity<Editor>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = editor.read(cx).buffer().path().map(Path::to_path_buf) else {
            return;
        };
        match Buffer::open(&path) {
            Ok(fresh) => {
                editor.update(cx, |editor, cx| editor.reload(fresh, cx));
                self.error = None;
                self.overtaken.remove(&editor.entity_id());
                self.keep_unsaved(cx).ok();
                self.refresh_files(cx);
            }
            Err(cause) => self.error = Some(open_error(&path, &cause)),
        }
        self.update_title(window, cx);
        cx.notify();
    }

    /// Saves a tab that has a name, formatting it first if that is asked
    /// for, and runs `then` if the file was written.
    fn save_named_tab(
        &mut self,
        editor: Entity<Editor>,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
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
        self.keep_before_writing(&editor, cx);
        let result = editor.update(cx, |editor, cx| editor.save(cx));
        if self.after_save(result, is_new, window, cx) {
            self.settings_saved(&editor, cx);
            self.keys_saved(&editor, cx);
            self.snippets_saved(&editor, cx);
            self.mcp_servers_saved(&editor, cx);
            then(self, window, cx);
        }
    }

    /// Opens the log of the times geckon went down, if it ever has.
    fn open_crash_log(&mut self, _: &OpenCrashLog, window: &mut Window, cx: &mut Context<Self>) {
        match self.session_file.as_deref().map(crate::crash::log_beside).filter(|log| log.is_file()) {
            Some(log) => self.open_path(&log, window, cx),
            None => {
                self.error = Some("No crash has been written down.".into());
                cx.notify();
            }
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
            // Every part of the window is drawn anew, kept or not: the
            // settings reach all of them.
            Ok(settings) => {
                settings.apply(cx);
                cx.refresh_windows();
            }
            Err(reason) => self.error = Some(format!("The settings were not applied: {reason}").into()),
        }
        cx.notify();
    }

    /// If the file just saved is the one of the user's own keys, puts the
    /// keys in force, and says what in the file could not be understood.
    fn keys_saved(&mut self, editor: &Entity<Editor>, cx: &mut Context<Self>) {
        let Some(file) = cx.try_global::<SettingsFile>().map(SettingsFile::keys) else {
            return;
        };
        if editor.read(cx).buffer().path() != file.canonicalize().ok().as_deref() {
            return;
        }
        let text = editor.read(cx).text();
        let wrong = crate::keys::apply(&text, cx);
        if !wrong.is_empty() {
            self.error = Some(format!("Some keys were not applied: {}", wrong.join("; ")).into());
        }
        cx.notify();
    }

    /// Opens the file of the user's own keys, written out with a word on
    /// how it is filled in if it does not exist yet. Saving it applies it.
    fn open_keys(&mut self, _: &OpenKeys, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = cx.try_global::<SettingsFile>().map(SettingsFile::keys) else {
            return;
        };
        if !file.exists() {
            let written = file.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(&file, crate::keys::STARTER));
            if let Err(cause) = written {
                self.error = Some(format!("Could not create the keys file: {cause}").into());
                cx.notify();
                return;
            }
        }
        self.open_path(&file, window, cx);
    }

    /// If the file just saved is the one of the user's own snippets, puts
    /// them in force, and says what in the file could not be understood.
    fn snippets_saved(&mut self, editor: &Entity<Editor>, cx: &mut Context<Self>) {
        let Some(file) = cx.try_global::<SettingsFile>().map(SettingsFile::snippets) else {
            return;
        };
        if editor.read(cx).buffer().path() != file.canonicalize().ok().as_deref() {
            return;
        }
        let text = editor.read(cx).text();
        let wrong = crate::snippets::apply(&text, cx);
        if !wrong.is_empty() {
            self.error = Some(format!("Some snippets were not taken: {}", wrong.join("; ")).into());
        }
        cx.notify();
    }

    /// Opens the file of the user's own snippets, written out with a word
    /// on how it is filled in if it does not exist yet. Saving it applies it.
    fn open_snippets(&mut self, _: &OpenSnippets, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = cx.try_global::<SettingsFile>().map(SettingsFile::snippets) else {
            return;
        };
        if !file.exists() {
            let written = file.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(&file, crate::snippets::STARTER));
            if let Err(cause) = written {
                self.error = Some(format!("Could not create the snippets file: {cause}").into());
                cx.notify();
                return;
            }
        }
        self.open_path(&file, window, cx);
    }

    /// If the file just saved is the one of MCP servers, starts the servers
    /// it now names in place of those running.
    fn mcp_servers_saved(&mut self, editor: &Entity<Editor>, cx: &mut Context<Self>) {
        let Some(file) = cx.try_global::<SettingsFile>().map(SettingsFile::mcp_servers) else {
            return;
        };
        if editor.read(cx).buffer().path() == file.canonicalize().ok().as_deref() {
            self.ai_panel.update(cx, |panel, cx| panel.load_mcp_servers(&file, cx));
        }
    }

    /// Opens the file of MCP servers, written out with an example that is
    /// switched off if it does not exist yet. Saving it starts the servers.
    fn open_mcp_servers(&mut self, _: &OpenMcpServers, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = cx.try_global::<SettingsFile>().map(SettingsFile::mcp_servers) else {
            return;
        };
        if !file.exists() {
            let written = file
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| std::fs::write(&file, crate::mcp::TEMPLATE));
            if let Err(cause) = written {
                self.error = Some(format!("Could not create the file of MCP servers: {cause}").into());
                cx.notify();
                return;
            }
        }
        self.open_path(&file, window, cx);
    }

    /// Cmd-Comma: opens the settings file, written out with the settings in
    /// force if it does not exist yet. Saving it applies it.
    /// Cmd-,: the settings, each with what it does, to change them; or
    /// back to the file if they are on show.
    fn open_settings(&mut self, _: &OpenSettings, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_view.take().is_some() {
            self.focus_tab(window, cx);
            cx.notify();
            return;
        }
        let view = cx.new(SettingsView::new);
        cx.subscribe_in(&view, window, |this, _, event, window, cx| match event {
            SettingsEvent::Closed => {
                this.settings_view = None;
                this.focus_tab(window, cx);
                cx.notify();
            }
            SettingsEvent::OpenFile => {
                this.settings_view = None;
                this.open_settings_file(&OpenSettingsFile, window, cx);
            }
            SettingsEvent::Edit(key) => {
                let current = settings_view::current_text(key, cx);
                this.ask_name(Naming::Setting(key), &current, "Enter sets it; Escape leaves it as it is".to_string(), window, cx);
            }
        })
        .detach();
        window.focus(&view.focus_handle(cx));
        self.settings_view = Some(view);
        self.error = None;
        cx.notify();
    }

    /// The settings file itself, for what the settings screen does not show.
    fn open_settings_file(&mut self, _: &OpenSettingsFile, window: &mut Window, cx: &mut Context<Self>) {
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
        if saved {
            // The text is in its file: the record of it has done its work.
            self.keep_unsaved(cx).ok();
        }
        self.update_title(window, cx);
        cx.notify();
        saved
    }

    /// Writes tabs the assistant asks to have saved, as a save by the user
    /// would: the record of their unsaved text goes, and a file new to the
    /// disk is new to the file list. They are not formatted: the
    /// assistant's text is what it asked to have written.
    fn save_for_assistant(&mut self, tabs: &[Entity<Editor>], cx: &mut Context<Self>) -> Result<(), String> {
        let mut failures = Vec::new();
        let mut created = false;
        for editor in tabs {
            let Some(path) = editor.read(cx).buffer().path().map(Path::to_path_buf) else {
                continue;
            };
            created |= !path.exists();
            self.keep_before_writing(editor, cx);
            if let Err(cause) = editor.update(cx, |editor, cx| editor.save(cx)) {
                failures.push(format!("could not save {}: {cause}", path.display()));
            }
        }
        if created {
            self.refresh_files(cx);
            self.save_session(cx);
        }
        self.keep_unsaved(cx).ok();
        cx.notify();
        match failures.is_empty() {
            true => Ok(()),
            false => Err(failures.join("; ")),
        }
    }

    /// Saves every changed file that has a name. Returns whether nothing is
    /// left unsaved.
    fn save_all_tabs(&mut self, cx: &mut Context<Self>) -> bool {
        let tabs = self.project.read(cx).tabs().to_vec();
        let mut failure = None;
        let mut untitled = false;
        let mut created = false;
        for editor in tabs {
            let (is_dirty, path, overtaken) = {
                let buffer = editor.read(cx).buffer();
                (buffer.is_dirty(), buffer.path().map(Path::to_path_buf), buffer.changed_on_disk())
            };
            match path {
                _ if !is_dirty => {}
                None => untitled = true,
                // Which of the two texts is kept is asked file by file.
                Some(path) if overtaken => {
                    failure = Some(format!("{} has changed on disk: save it on its own to say which text to keep.", path.display()));
                }
                Some(path) => {
                    created |= !path.exists();
                    self.keep_before_writing(&editor, cx);
                    if let Err(cause) = editor.update(cx, |editor, cx| editor.save(cx)) {
                        failure = Some(format!("Could not save {}: {cause}", path.display()));
                    }
                }
            }
        }
        if created {
            self.refresh_files(cx);
        }
        self.keep_unsaved(cx).ok();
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
            None => {
                self.keep_unsaved(cx).ok();
                window.remove_window();
            }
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

    /// A dragged tab was let go in `pane`: on the tab `before`, or past the
    /// last one.
    fn drop_tab(
        &mut self,
        dragged: &DraggedTab,
        pane: Pane,
        before: Option<&Entity<Editor>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.project.update(cx, |project, cx| project.move_tab(&dragged.0, pane, before, cx));
        self.focus_tab(window, cx);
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
        log_redraws_of(&picker, "by.picker", cx);
        cx.subscribe_in(&picker, window, |this, picker, event, window, cx| {
            this.picker = None;
            match event {
                PickerEvent::Dismissed => {
                    this.naming = None;
                    // A theme only looked at gives way to the one there was.
                    if matches!(this.choosing.take(), Some(Choosing::Theme(_))) {
                        Settings::get(cx).apply(cx);
                    }
                }
                PickerEvent::Chosen(index) => this.chosen(*index, window, cx),
                // The list is being looked up as the query is typed: the
                // pop-up stays, and gets its answer when the server gives it.
                PickerEvent::Asked(query) => {
                    this.picker = Some(picker.clone());
                    this.find_symbols(query, window, cx);
                    return;
                }
                PickerEvent::Highlighted(index) => {
                    this.picker = Some(picker.clone());
                    if let Some(Choosing::Theme(choices)) = &this.choosing
                        && let Some(choice) = choices.get(*index)
                    {
                        crate::theme::set(choice.theme(window.appearance()));
                        cx.refresh_windows();
                    }
                    return;
                }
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
            // The keys go back to the settings if the pop-up was asked over them.
            match &this.settings_view {
                Some(view) => window.focus(&view.focus_handle(cx)),
                None => this.focus_tab(window, cx),
            }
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
            Some(Choosing::Symbols(symbols)) => {
                if let Some(symbol) = symbols.get(index) {
                    self.language_servers
                        .update(cx, |servers, cx| servers.go_to_symbol(symbol, cx));
                }
            }
            Some(Choosing::Theme(choices)) => {
                if let Some(choice) = choices.get(index) {
                    self.keep_theme(*choice, cx);
                }
            }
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
            Some(Choosing::Command(commands)) => {
                if let Some(command) = commands.get(index) {
                    // The command is for whatever had the keyboard before
                    // the palette took it: back it goes first.
                    self.focus_tab(window, cx);
                    window.dispatch_action(command.action(), cx);
                }
            }
            Some(Choosing::DebugTarget(names)) => {
                if let Some(name) = names.get(index) {
                    self.focus_tab(window, cx);
                    self.debugger.update(cx, |debugger, cx| debugger.start(Some(name.clone()), cx));
                }
            }
            Some(Choosing::Branch(branches)) => match index.checked_sub(1).map(|index| branches.get(index)) {
                // Asked for once this pop-up is put away and the keyboard
                // is back, or the one asking for the name would lose it.
                None => window.dispatch_action(Box::new(NewBranch), cx),
                Some(Some(branch)) if !branch.current => {
                    let branch = branch.clone();
                    self.focus_tab(window, cx);
                    self.changes_panel.update(cx, |panel, cx| panel.switch_to(branch, cx));
                }
                Some(_) => {}
            },
            Some(Choosing::RebaseOnto(branches)) => {
                if let Some(branch) = branches.get(index) {
                    let onto = branch.name.clone();
                    self.focus_active_tab(window, cx);
                    self.rebase_onto(onto, window, cx);
                }
            }
            Some(Choosing::Commit(commits, file)) => {
                if let Some(commit) = commits.get(index).cloned() {
                    match file {
                        Some(file) => self.show_commit_diff(&file, commit, window, cx),
                        None => self.list_commit_files(commit, window, cx),
                    }
                }
            }
            Some(Choosing::CommitFile(commit, files)) => {
                if let Some(file) = files.get(index) {
                    self.show_commit_diff(file, commit, window, cx);
                }
            }
            Some(Choosing::Stash(stashed)) => {
                if let Some(stashed) = stashed.get(index).cloned() {
                    self.focus_tab(window, cx);
                    self.changes_panel.update(cx, |panel, cx| panel.unstash(stashed, cx));
                }
            }
            Some(Choosing::ChatFile) | None => {}
        }
    }

    /// Resolves the conflict at the cursor by taking one side, or both.
    fn take_side(&mut self, side: git::Side, cx: &mut Context<Self>) {
        let Some(editor) = self.active_editor(cx) else {
            return;
        };
        self.error = match editor.update(cx, |editor, cx| editor.take_side(side, cx)) {
            true => None,
            false => Some("Put the cursor in a conflict first: from its <<<<<<< line to its >>>>>>> line.".into()),
        };
        cx.notify();
    }

    /// Puts the cursor in the next conflict of the file.
    fn next_conflict(&mut self, _: &NextConflict, _: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.active_editor(cx) else {
            return;
        };
        if !editor.update(cx, |editor, cx| editor.next_conflict(cx)) {
            self.error = Some("This file has no conflicts left by a merge.".into());
            cx.notify();
        }
    }

    /// Gives up a merge that stopped at conflicts, once the user is sure.
    fn abort_merge(&mut self, _: &AbortMerge, window: &mut Window, cx: &mut Context<Self>) {
        if !self.project.read(cx).git_merging() {
            self.error = Some("No merge is under way.".into());
            cx.notify();
            return;
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            "Give up the merge?",
            Some("Every file goes back to what it was before the merge, and what was resolved so far is lost."),
            &["Give Up Merge", "Cancel"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await == Ok(0) {
                this.update(cx, |this, cx| this.changes_panel.update(cx, |panel, cx| panel.abort_merge(cx))).ok();
            }
        })
        .detach();
    }

    /// The commits of every branch laid out as a graph over the tabs.
    fn show_graph(&mut self, _: &ShowGraph, window: &mut Window, cx: &mut Context<Self>) {
        if self.graph_view.take().is_some() {
            self.rebase_plan = None;
            self.focus_active_tab(window, cx);
            cx.notify();
            return;
        }
        self.list_graph(None, window, cx);
    }

    /// Reads the graph afresh and puts it up, with `note` under its heading
    /// if there is one: what came of something done from it.
    fn list_graph(&mut self, note: Option<(String, bool)>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.project.read(cx).root().map(Path::to_path_buf).filter(|_| self.project.read(cx).branch().is_some()) else {
            self.error = Some("The open folder is not a git repository.".into());
            cx.notify();
            return;
        };
        let listing = cx.background_spawn(async move { git::graph(&root, GRAPH_LIMIT) });
        self.listing_branches = Some(cx.spawn_in(window, async move |this, cx| {
            let commits = listing.await;
            this.update_in(cx, |this, window, cx| {
                this.listing_branches = None;
                if commits.is_empty() {
                    this.error = Some("There are no commits to show.".into());
                    cx.notify();
                    return;
                }
                let graph = cx.new(|cx| GraphView::new(commits, cx));
                if let Some((note, error)) = note {
                    graph.update(cx, |graph, cx| graph.set_note(note, error, cx));
                }
                this.put_up_graph(graph, window, cx);
            })
            .ok();
        }));
    }

    fn put_up_graph(&mut self, graph: Entity<GraphView>, window: &mut Window, cx: &mut Context<Self>) {
        cx.subscribe_in(&graph, window, |this, _, event, window, cx| match event {
            GraphEvent::Open(commit) => this.list_commit_files(commit.clone(), window, cx),
            GraphEvent::Rebase(onto) => this.rebase_onto(onto.clone(), window, cx),
            GraphEvent::Plan(base) => this.plan_rebase(base.clone(), window, cx),
            GraphEvent::Closed => {
                this.graph_view = None;
                this.focus_active_tab(window, cx);
                cx.notify();
            }
        })
        .detach();
        window.focus(&graph.focus_handle(cx));
        // What was being compared or set gives way to it.
        self.diff = None;
        self.settings_view = None;
        self.rebase_plan = None;
        self.graph_view = Some(graph);
        self.error = None;
        cx.notify();
    }

    /// An interactive rebase starts from a commit chosen in the graph: it
    /// is put up, saying so.
    fn interactive_rebase(&mut self, _: &InteractiveRebase, window: &mut Window, cx: &mut Context<Self>) {
        let note = "Choose the commit to start from and press I: the commits after it are the ones to tidy.".to_string();
        self.list_graph(Some((note, false)), window, cx);
    }

    /// Offers the branches the one the folder is on can be rebased onto.
    fn rebase_onto_branch(&mut self, _: &RebaseOntoBranch, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.project.read(cx).root().map(Path::to_path_buf).filter(|_| self.changes_on_show(cx)) else {
            return;
        };
        let listing = cx.background_spawn(async move { git::branches(&root) });
        self.listing_branches = Some(cx.spawn_in(window, async move |this, cx| {
            let branches: Vec<git::Branch> = listing.await.into_iter().filter(|branch| !branch.current).collect();
            this.update_in(cx, |this, window, cx| {
                this.listing_branches = None;
                if branches.is_empty() {
                    this.error = Some("There is no other branch to rebase onto.".into());
                    cx.notify();
                    return;
                }
                let names = branches.iter().map(|branch| branch.name.clone()).collect();
                this.show_picker(cx.new(|cx| Picker::choices(names, "Rebase this branch onto which?", cx)), window, cx);
                this.choosing = Some(Choosing::RebaseOnto(branches));
            })
            .ok();
        }));
    }

    /// Rebases the branch the folder is on onto `onto`, a branch or a
    /// commit, and says how it went in the changes panel and, if it is on
    /// show, in the graph, which is read afresh.
    fn rebase_onto(&mut self, onto: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.project.read(cx).root().map(Path::to_path_buf) else {
            return;
        };
        let unsaved = self.project.read(cx).unsaved_tabs(cx).len();
        if unsaved > 0 {
            let said = "Save the files with unsaved changes first: a rebase rewrites the files on disk.";
            match &self.graph_view {
                Some(graph) => graph.update(cx, |graph, cx| graph.set_note(said, true, cx)),
                None => self.error = Some(said.into()),
            }
            cx.notify();
            return;
        }
        if let Some(graph) = &self.graph_view {
            graph.update(cx, |graph, cx| graph.set_note("Rebasing…", false, cx));
        }
        let rebasing = cx.background_spawn(async move { git::rebase(&root, &onto) });
        cx.spawn_in(window, async move |this, cx| {
            let outcome = rebasing.await;
            this.update_in(cx, |this, window, cx| {
                this.changes_panel.update(cx, |panel, cx| panel.report(outcome.clone(), cx));
                this.project.update(cx, |project, cx| project.files_changed(cx));
                if this.graph_view.is_some() {
                    let note = match outcome {
                        Ok(said) => (said, false),
                        Err(said) => (said, true),
                    };
                    this.list_graph(Some(note), window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Lists the commits after `base` for an interactive rebase, in a plan
    /// over the graph; what keeps it from being made is said in the graph.
    fn plan_rebase(&mut self, base: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.project.read(cx).root().map(Path::to_path_buf) else {
            return;
        };
        let listing = cx.background_spawn({
            let base = base.clone();
            async move { (git::rebase_plan(&root, &base), git::short_id(&root, &base)) }
        });
        cx.spawn_in(window, async move |this, cx| {
            let (planned, short) = listing.await;
            this.update_in(cx, |this, window, cx| match planned {
                Ok(commits) => {
                    let plan = cx.new(|cx| RebasePlanView::new((base, short), commits, cx));
                    cx.subscribe_in(&plan, window, |this, plan, event, window, cx| match event {
                        PlanEvent::Run(steps) => {
                            let base = plan.read(cx).base().to_string();
                            this.run_rebase_plan(base, steps.clone(), window, cx);
                        }
                        PlanEvent::Closed => {
                            this.rebase_plan = None;
                            this.focus_active_tab(window, cx);
                            cx.notify();
                        }
                    })
                    .detach();
                    window.focus(&plan.focus_handle(cx));
                    this.rebase_plan = Some(plan);
                    cx.notify();
                }
                Err(said) => {
                    if let Some(graph) = &this.graph_view {
                        graph.update(cx, |graph, cx| graph.set_note(said, true, cx));
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// Runs the plan of an interactive rebase, and says how it went in the
    /// changes panel and in the graph, which is read afresh.
    fn run_rebase_plan(&mut self, base: String, steps: Vec<(String, git::Action)>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.project.read(cx).root().map(Path::to_path_buf) else {
            return;
        };
        if !self.project.read(cx).unsaved_tabs(cx).is_empty() {
            if let Some(plan) = &self.rebase_plan {
                plan.update(cx, |plan, cx| plan.set_note("Save the files with unsaved changes first: a rebase rewrites the files on disk.", cx));
            }
            return;
        }
        let rebasing = cx.background_spawn(async move { git::rebase_interactive(&root, &base, &steps) });
        cx.spawn_in(window, async move |this, cx| {
            let outcome = rebasing.await;
            this.update_in(cx, |this, window, cx| {
                // A plan that came to nothing stays to be put right.
                if let (Err(said), Some(plan)) = (&outcome, &this.rebase_plan) {
                    let said = said.clone();
                    plan.update(cx, |plan, cx| plan.set_note(said, cx));
                }
                this.changes_panel.update(cx, |panel, cx| panel.report(outcome.clone(), cx));
                this.project.update(cx, |project, cx| project.files_changed(cx));
                if outcome.is_ok() {
                    this.rebase_plan = None;
                    if this.graph_view.is_some() {
                        let said = outcome.unwrap_or_default();
                        this.list_graph(Some((said, false)), window, cx);
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// Goes on with a rebase that stopped at conflicts.
    fn continue_rebase(&mut self, _: &ContinueRebase, _: &mut Window, cx: &mut Context<Self>) {
        if self.project.read(cx).git_rebasing().is_none() {
            self.error = Some("No rebase is under way.".into());
            cx.notify();
            return;
        }
        self.changes_on_show(cx);
        self.changes_panel.update(cx, |panel, cx| panel.continue_rebase(cx));
    }

    /// Gives up a rebase that stopped at conflicts, once the user is sure.
    fn abort_rebase(&mut self, _: &AbortRebase, window: &mut Window, cx: &mut Context<Self>) {
        if self.project.read(cx).git_rebasing().is_none() {
            self.error = Some("No rebase is under way.".into());
            cx.notify();
            return;
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            "Give up the rebase?",
            Some("The branch and every file go back to what they were before the rebase, and what was resolved so far is lost."),
            &["Give Up Rebase", "Cancel"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await == Ok(0) {
                this.update(cx, |this, cx| this.changes_panel.update(cx, |panel, cx| panel.abort_rebase(cx))).ok();
            }
        })
        .detach();
    }

    /// The commits of the branch, to see what one did.
    fn show_history(&mut self, _: &ShowHistory, window: &mut Window, cx: &mut Context<Self>) {
        self.list_history(None, window, cx);
    }

    /// The commits that changed the file on screen, to see what one did to it.
    fn show_file_history(&mut self, _: &ShowFileHistory, window: &mut Window, cx: &mut Context<Self>) {
        match self.active_editor(cx).and_then(|editor| editor.read(cx).buffer().path().map(Path::to_path_buf)) {
            Some(path) => self.list_history(Some(path), window, cx),
            None => {
                self.error = Some("Only a saved file has a history.".into());
                cx.notify();
            }
        }
    }

    /// Offers the last commits, of the branch or of a file, to choose one.
    fn list_history(&mut self, file: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.project.read(cx).root().map(Path::to_path_buf).filter(|_| self.project.read(cx).branch().is_some()) else {
            self.error = Some("The open folder is not a git repository.".into());
            cx.notify();
            return;
        };
        let of = file.as_ref().map(|file| self.shown(file, cx));
        let looked_for = file.clone();
        let listing = cx.background_spawn(async move { git::history(&root, looked_for.as_deref(), HISTORY_LIMIT) });
        self.listing_branches = Some(cx.spawn_in(window, async move |this, cx| {
            let commits = listing.await;
            this.update_in(cx, |this, window, cx| {
                this.listing_branches = None;
                if commits.is_empty() {
                    this.error = Some("There are no commits to show.".into());
                    cx.notify();
                    return;
                }
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |now| now.as_secs());
                let names = commits.iter().map(|commit| format!("{}  {}", commit.short, commit.subject)).collect();
                let details = commits.iter().map(|commit| format!("{}, {}", commit.author, git::ago(commit.time, now))).collect();
                let asking = if of.is_some() { "Which commit of the file?" } else { "Which commit?" };
                this.show_picker(cx.new(|cx| Picker::detailed_choices(names, details, asking, cx)), window, cx);
                this.choosing = Some(Choosing::Commit(commits, file));
            })
            .ok();
        }));
    }

    /// Offers the files a commit changed, or shows the one if it is one.
    fn list_commit_files(&mut self, commit: git::Logged, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.project.read(cx).root().map(Path::to_path_buf) else {
            return;
        };
        let id = commit.id.clone();
        let listing = cx.background_spawn(async move { git::files_of_commit(&root, &id) });
        self.listing_branches = Some(cx.spawn_in(window, async move |this, cx| {
            let files = listing.await;
            this.update_in(cx, |this, window, cx| {
                this.listing_branches = None;
                match &files[..] {
                    [] => {
                        this.error = Some(format!("{} changed no file.", commit.short).into());
                        cx.notify();
                    }
                    [(file, _)] => this.show_commit_diff(&file.clone(), commit, window, cx),
                    _ => {
                        let names = files.iter().map(|(file, _)| this.shown(file, cx)).collect();
                        let details = files
                            .iter()
                            .map(|(_, status)| match status {
                                FileStatus::Added => "added",
                                FileStatus::Deleted => "removed",
                                _ => "changed",
                            })
                            .map(str::to_string)
                            .collect();
                        this.show_picker(cx.new(|cx| Picker::detailed_choices(names, details, "Which file of the commit?", cx)), window, cx);
                        this.choosing = Some(Choosing::CommitFile(commit, files.into_iter().map(|(file, _)| file).collect()));
                    }
                }
            })
            .ok();
        }));
    }

    /// Shows what a commit did to a file: the file before it and after it.
    fn show_commit_diff(&mut self, path: &Path, commit: git::Logged, window: &mut Window, cx: &mut Context<Self>) {
        let (file, id) = (path.to_path_buf(), commit.id.clone());
        let texts = cx.background_spawn(async move { (git::text_at(&file, &format!("{id}^")), git::text_at(&file, &id)) });
        let (path, name) = (path.to_path_buf(), self.shown(path, cx));
        self.listing_branches = Some(cx.spawn_in(window, async move |this, cx| {
            let (before, after) = texts.await;
            this.update_in(cx, |this, window, cx| {
                this.listing_branches = None;
                let label = format!("{}  {}", commit.short, commit.subject);
                let against = Against::InHistory { before: before.unwrap_or_default(), label };
                let diff = cx.new(|cx| DiffView::against(&path, name, against, Some(after.unwrap_or_default()), None, 0, cx));
                this.put_up_diff(diff, window, cx);
            })
            .ok();
        }));
    }

    /// Asks what to call the changes to put aside, then puts them aside.
    fn stash_changes(&mut self, _: &StashChanges, window: &mut Window, cx: &mut Context<Self>) {
        if self.project.read(cx).branch().is_none() {
            self.error = Some("The open folder is not a git repository.".into());
            cx.notify();
            return;
        }
        if !self.project.read(cx).unsaved_tabs(cx).is_empty() {
            self.error = Some("Save the files with unsaved changes first: what is put aside is what is on disk.".into());
            cx.notify();
            return;
        }
        self.ask_name(Naming::Stash, "", "Enter puts every change aside under this name; \"Git: Unstash\" brings it back".to_string(), window, cx);
    }

    /// Offers the changes put aside, to bring some back.
    fn unstash(&mut self, _: &Unstash, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.project.read(cx).root().map(Path::to_path_buf).filter(|_| self.project.read(cx).branch().is_some()) else {
            self.error = Some("The open folder is not a git repository.".into());
            cx.notify();
            return;
        };
        let listing = cx.background_spawn(async move { git::stashes(&root) });
        self.listing_branches = Some(cx.spawn_in(window, async move |this, cx| {
            let stashed = listing.await;
            this.update_in(cx, |this, window, cx| {
                this.listing_branches = None;
                if stashed.is_empty() {
                    this.error = Some("Nothing has been put aside.".into());
                    cx.notify();
                    return;
                }
                let names = stashed.iter().map(|stashed| stashed.message.clone()).collect();
                let details = stashed.iter().map(|stashed| stashed.name.clone()).collect();
                this.show_picker(cx.new(|cx| Picker::detailed_choices(names, details, "Bring back which changes?", cx)), window, cx);
                this.choosing = Some(Choosing::Stash(stashed));
            })
            .ok();
        }));
    }

    /// Cmd-Shift-P: every command by name, with its keys.
    fn show_commands(&mut self, _: &CommandPalette, window: &mut Window, cx: &mut Context<Self>) {
        let commands = palette::commands();
        let names = commands.iter().map(|command| command.name.to_string()).collect();
        let keys = commands.iter().map(|command| command.keys(cx)).collect();
        let picker = cx.new(|cx| Picker::detailed_choices(names, keys, "Run a command…", cx));
        self.show_picker(picker, window, cx);
        self.choosing = Some(Choosing::Command(commands));
    }

    /// Notes a frame in the frame log, and sees that every tab's requests to
    /// be drawn again are counted there too.
    fn log_frame(&mut self, cx: &mut Context<Self>) {
        frame_log::count("frames");
        for tab in self.project.read(cx).tabs().to_vec() {
            if self.logged_tabs.insert(tab.entity_id()) {
                log_redraws_of(&tab, "by.editor", cx);
            }
        }
    }

    /// Makes the code text a point bigger or smaller, or the usual size
    /// again, and writes the size to the settings.
    fn zoom(&mut self, change: Option<f32>, cx: &mut Context<Self>) {
        let mut settings = Settings::get(cx);
        settings.font_size = match change {
            Some(change) => (settings.font_size + change).clamp(8., 40.),
            None => Settings::default().font_size,
        };
        if let Some(file) = cx.try_global::<SettingsFile>().map(|file| file.0.clone()) {
            let size = serde_json::json!(settings.font_size);
            if let Err(cause) = settings.save_value(&file, "font_size", size) {
                self.error = Some(format!("The text size could not be saved: {cause}").into());
            }
        }
        settings.apply(cx);
        cx.refresh_windows();
        cx.notify();
    }

    /// Lists the themes, "auto" first, with the one in force chosen; each
    /// is shown as the keys reach it.
    fn switch_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use crate::theme::{Choice, Theme};
        let choices: Vec<Choice> = std::iter::once(Choice::Auto).chain(Theme::all().map(Choice::Fixed)).collect();
        let labels = choices
            .iter()
            .map(|choice| match choice {
                Choice::Auto => "Auto".to_string(),
                Choice::Fixed(theme) => theme.title().to_string(),
            })
            .collect();
        let details = choices
            .iter()
            .map(|choice| match choice {
                Choice::Auto => "geckon Dark or Light, as the system is set".to_string(),
                Choice::Fixed(theme) if theme.is_dark() => "dark".to_string(),
                Choice::Fixed(_) => "light".to_string(),
            })
            .collect();
        let now = Settings::get(cx).theme;
        let picker = cx.new(|cx| {
            let mut picker = Picker::detailed_choices(labels, details, "Choose a theme…", cx);
            if let Some(at) = choices.iter().position(|choice| *choice == now) {
                picker.highlight(at, cx);
            }
            picker
        });
        self.show_picker(picker, window, cx);
        self.choosing = Some(Choosing::Theme(choices));
    }

    /// Keeps a theme: in force, and written to the settings.
    fn keep_theme(&mut self, choice: crate::theme::Choice, cx: &mut Context<Self>) {
        let mut settings = Settings::get(cx);
        settings.theme = choice;
        if let Some(file) = cx.try_global::<SettingsFile>().map(|file| file.0.clone()) {
            let name = serde_json::json!(settings.theme.name());
            if let Err(cause) = settings.save_value(&file, "theme", name) {
                self.error = Some(format!("The theme could not be saved: {cause}").into());
            }
        }
        settings.apply(cx);
        cx.notify();
    }

    /// Wraps the long lines of files, or stops wrapping them, and writes
    /// that to the settings.
    fn toggle_soft_wrap(&mut self, cx: &mut Context<Self>) {
        let mut settings = Settings::get(cx);
        settings.soft_wrap = !settings.soft_wrap;
        if let Some(file) = cx.try_global::<SettingsFile>().map(|file| file.0.clone()) {
            let wraps = serde_json::json!(settings.soft_wrap);
            if let Err(cause) = settings.save_value(&file, "soft_wrap", wraps) {
                self.error = Some(format!("The setting could not be saved: {cause}").into());
            }
        }
        settings.apply(cx);
        cx.notify();
    }

    /// Shows or hides what the language servers add to be read with the code.
    fn toggle_inlay_hints(&mut self, cx: &mut Context<Self>) {
        let mut settings = Settings::get(cx);
        settings.inlay_hints = !settings.inlay_hints;
        if let Some(file) = cx.try_global::<SettingsFile>().map(|file| file.0.clone()) {
            let shown = serde_json::json!(settings.inlay_hints);
            if let Err(cause) = settings.save_value(&file, "inlay_hints", shown) {
                self.error = Some(format!("The setting could not be saved: {cause}").into());
            }
        }
        settings.apply(cx);
        // The servers look at the setting when a file changes; this has
        // them look now, to bring the hints or take them away.
        for tab in self.project.read(cx).tabs().to_vec() {
            tab.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    /// Cmd-1 to Cmd-8 show a tab by its place; Cmd-9 shows the last one.
    fn show_tab(&mut self, place: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.project.update(cx, |project, cx| {
            // The places are those of the pane that has the keyboard.
            let tabs = project.pane_tabs(project.active_pane());
            let last = tabs.len().saturating_sub(1);
            if let Some(tab) = tabs.get(place.unwrap_or(last).min(last)) {
                project.activate(*tab, cx);
            }
        });
        self.focus_tab(window, cx);
    }

    /// Closes every tab but `keep`, or every tab if there is none to keep.
    /// Tabs with unsaved changes stay open rather than lose them.
    fn close_tabs_except(&mut self, keep: Option<&Entity<Editor>>, window: &mut Window, cx: &mut Context<Self>) {
        self.project.update(cx, |project, cx| {
            let closable = |tab: &Entity<Editor>, cx: &App| Some(tab) != keep && !tab.read(cx).buffer().is_dirty();
            while let Some(index) = project.tabs().iter().position(|tab| closable(tab, cx)) {
                project.close(index, cx);
            }
            if let Some(index) = keep.and_then(|keep| project.tabs().iter().position(|tab| tab == keep)) {
                project.activate(index, cx);
            }
        });
        self.focus_tab(window, cx);
    }

    /// The menu of a right-clicked tab, drawn at the pointer.
    fn render_tab_menu(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let (editor, position) = self.tab_menu.clone()?;
        let path = editor.read(cx).buffer().path().map(Path::to_path_buf);
        let item = |label: &'static str| {
            div()
                .id(label)
                .px_3()
                .py_1()
                .cursor_pointer()
                .hover(|style| style.bg(rgb(Role::Selected)))
                .child(label)
        };
        let close = editor.clone();
        let keep = editor.clone();
        let moved = editor.clone();
        let can_move = self.project.read(cx).tabs().len() > 1;
        let mut items = vec![
            item("Close").on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.tab_menu = None;
                this.close_tab(close.clone(), window, cx);
            })),
            item("Close Others").on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.tab_menu = None;
                this.close_tabs_except(Some(&keep), window, cx);
            })),
            item("Close All").on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.tab_menu = None;
                this.close_tabs_except(None, window, cx);
            })),
        ];
        if can_move {
            items.push(item("Move to Other Pane").on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.tab_menu = None;
                this.project.update(cx, |project, cx| {
                    if let Some(index) = project.tabs().iter().position(|tab| *tab == moved) {
                        project.activate(index, cx);
                        project.move_to_other_pane(cx);
                    }
                });
                this.focus_tab(window, cx);
            })));
        }
        // A tab without a file has no place on disk to speak of.
        if let Some(path) = path {
            let reveal = path.clone();
            items.push(item("Copy Path").on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.tab_menu = None;
                cx.write_to_clipboard(ClipboardItem::new_string(path.display().to_string()));
                cx.notify();
            })));
            items.push(item("Reveal in Finder").on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.tab_menu = None;
                cx.reveal_path(&reveal);
                cx.notify();
            })));
        }
        Some(deferred(
            anchored().position(position).snap_to_window().child(
                div()
                    .occlude()
                    .min_w(px(170.))
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(Role::PopupBorder))
                    .bg(rgb(Role::Popup))
                    .shadow_lg()
                    .text_size(px(12.))
                    .text_color(rgb(ACTIVE_TAB_TEXT))
                    .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                        this.tab_menu = None;
                        cx.notify();
                    }))
                    .children(items),
            ),
        ))
    }

    /// Cmd-R: the functions, types and other named things of the file, as a
    /// list to jump from.
    fn go_to_symbol(&mut self, _: &GoToSymbol, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.active_editor(cx) else {
            return;
        };
        let symbols = self
            .language_servers
            .update(cx, |servers, cx| servers.document_symbols(&editor, cx));
        cx.spawn_in(window, async move |this, cx| {
            let symbols = symbols.await;
            this.update_in(cx, |this, window, cx| {
                if symbols.is_empty() {
                    this.error = Some("The language server has no outline of this file.".into());
                    cx.notify();
                    return;
                }
                let labels = symbols.iter().map(|symbol| symbol.label.clone()).collect();
                this.show_picker(cx.new(|cx| Picker::choices(labels, "Go to symbol…", cx)), window, cx);
                this.choosing = Some(Choosing::Symbols(symbols));
            })
            .ok();
        })
        .detach();
    }

    /// Cmd-T: a search for named things across the project, by the language
    /// server of the file on screen.
    fn find_symbol(&mut self, _: &FindSymbol, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_editor(cx).is_none() {
            return;
        }
        self.show_picker(cx.new(|cx| Picker::lookup("Symbol in the project…", cx)), window, cx);
        self.choosing = Some(Choosing::Symbols(Vec::new()));
    }

    /// The query of the symbol search changed: asks the server again.
    fn find_symbols(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(editor), Some(picker)) = (self.active_editor(cx), self.picker.clone()) else {
            return;
        };
        let found = self
            .language_servers
            .update(cx, |servers, cx| servers.project_symbols(&editor, query, cx));
        self.symbol_search = Some(cx.spawn_in(window, async move |this, cx| {
            let symbols = found.await;
            this.update_in(cx, |this, _, cx| {
                let labels = symbols.iter().map(|symbol| symbol.label.clone()).collect();
                picker.update(cx, |picker, cx| picker.set_choices(labels, cx));
                this.choosing = Some(Choosing::Symbols(symbols));
            })
            .ok();
        }));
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
            self.error = Some("There is no name under the cursor to rename.".into());
            cx.notify();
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
            Some(Naming::Branch) => {
                self.changes_panel.update(cx, |panel, cx| panel.start_branch(name.to_string(), cx));
                Ok(())
            }
            Some(Naming::Setting(key)) => {
                let outcome = settings_view::change(key, settings_view::typed_value(key, name), cx);
                if let Some(view) = self.settings_view.clone() {
                    view.update(cx, |view, cx| view.set_error(outcome.err(), cx));
                    window.focus(&view.focus_handle(cx));
                }
                Ok(())
            }
            Some(Naming::Stash) => {
                self.focus_tab(window, cx);
                self.changes_panel.update(cx, |panel, cx| panel.stash(name.to_string(), cx));
                Ok(())
            }
            Some(Naming::BreakpointCondition(path, line)) => {
                self.debugger.update(cx, |debugger, cx| {
                    let terms = Terms { condition: Some(name.to_string()), ..debugger.terms_of(&path, line) };
                    debugger.set_terms(&path, line, terms, cx);
                });
                Ok(())
            }
            Some(Naming::BreakpointHits(path, line)) => {
                self.debugger.update(cx, |debugger, cx| {
                    let terms = Terms { hits: Some(name.to_string()), ..debugger.terms_of(&path, line) };
                    debugger.set_terms(&path, line, terms, cx);
                });
                Ok(())
            }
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

    /// The tabs of one pane. The one on show stands out, and brighter in
    /// the pane that has the keyboard.
    fn render_tabs(&self, pane: Pane, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let project = self.project.read(cx);
        let active = project.active_index();
        let shown = project.shown_in(pane).cloned();
        let tabs: Vec<_> = project
            .pane_tabs(pane)
            .into_iter()
            .map(|index| {
                let editor = &project.tabs()[index];
                let buffer = editor.read(cx).buffer();
                let is_active = active == Some(index);
                let is_shown = shown.as_ref() == Some(editor);
                let (to_show, to_close) = (editor.clone(), editor.clone());
                let (for_middle_click, for_menu) = (editor.clone(), editor.clone());
                let (dropped_on, title) = (editor.clone(), SharedString::from(tab_title(buffer)));
                let selector = format!("tab-{title}");
                div()
                    .id(("tab", index))
                    .debug_selector(|| selector)
                    // A tab is dragged to another place in the tab bars: it
                    // goes in front of the tab it is dropped on.
                    .on_drag(DraggedTab(editor.clone()), move |_, _, _, cx| cx.new(|_| TabGhost(title.clone())))
                    .drag_over::<DraggedTab>(|style, _, _, _| style.border_l_2().border_color(rgb(DROP_MARK)))
                    .on_drop(cx.listener(move |this, dragged: &DraggedTab, window, cx| {
                        this.drop_tab(dragged, pane, Some(&dropped_on), window, cx);
                    }))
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
                    .when(is_shown, |this| this.bg(rgb(BACKGROUND)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.project.update(cx, |project, cx| {
                            if let Some(index) = project.tabs().iter().position(|tab| *tab == to_show) {
                                project.activate(index, cx);
                            }
                        });
                        this.focus_tab(window, cx);
                    }))
                    // The middle button closes a tab; the right one asks what to do with it.
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                            this.close_tab(for_middle_click.clone(), window, cx);
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                            this.tab_menu = Some((for_menu.clone(), event.position));
                            cx.notify();
                        }),
                    )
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
            .id(("tabs", pane as usize))
            .h(px(32.))
            .flex_none()
            .flex()
            .overflow_x_scroll()
            .bg(rgb(TAB_BAR))
            // Dropped past the last tab, a dragged tab becomes the last.
            .drag_over::<DraggedTab>(|style, _, _, _| style.bg(rgb(HOVER)))
            .on_drop(cx.listener(move |this, dragged: &DraggedTab, window, cx| {
                this.drop_tab(dragged, pane, None, window, cx);
            }))
            .border_b_1()
            .border_color(rgb(BORDER))
            .text_size(px(12.))
            .children(tabs)
    }
}

/// A tab on its way to another place in the tab bars, held by the pointer.
struct DraggedTab(Entity<Editor>);

/// What follows the pointer while a tab is dragged: its title.
struct TabGhost(SharedString);

impl Render for TabGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .h(px(26.))
            .px_3()
            .flex()
            .items_center()
            .rounded_md()
            .border_1()
            .border_color(rgb(BORDER))
            .bg(rgb(HOVER))
            .text_size(px(12.))
            .text_color(rgb(ACTIVE_TAB_TEXT))
            .child(self.0.clone())
    }
}

/// A folder as it is listed among those opened lately: its name, then
/// where it is, with the home folder written as `~`.
/// Makes the text of a tab `text`, changing only what differs, as one step
/// that Cmd-Z takes back.
fn set_text(editor: &mut Editor, text: &str, cx: &mut Context<Editor>) {
    let now = editor.text();
    if let Some((range, with)) = crate::edits::difference(&now, text) {
        editor.replace(range, &text[with], cx);
    }
}

/// What the window offers to do when no file is open, with the keys of
/// each, as they are bound now.
fn start_tips(has_folder: bool, cx: &App) -> Vec<(&'static str, String)> {
    let mut tips: Vec<(&'static str, String)> = Vec::new();
    let wanted: &[&str] = if has_folder {
        &["Go to File…", "Find in Files…", "Toggle AI Panel", "Show Source Control", "Toggle Terminal", "Open Settings"]
    } else {
        &["Open Folder…", "Open File…", "New File", "Toggle AI Panel", "Open Settings"]
    };
    let commands = palette::commands();
    for name in wanted {
        if let Some(command) = commands.iter().find(|command| command.name == *name) {
            tips.push((command.name.trim_end_matches('…'), command.keys(cx)));
        }
    }
    tips.push(("Every command, by name", palette::keys_for(&CommandPalette, cx)));
    tips
}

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
fn panel_switch(id: &'static str, label: impl Into<SharedString>, is_open: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_string())
        .flex_none()
        .cursor_pointer()
        .text_color(rgb(if is_open { ACTIVE_TAB_TEXT } else { TAB_TEXT }))
        .hover(|style| style.text_color(rgb(Role::Accent)))
        .child(label.into())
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

/// A part of the window that is drawn once and then kept: as long as it
/// does not ask to be drawn again, its last layout and painting are used
/// as they are, however often the rest of the window changes. It fills the
/// space it is given.
fn kept<V: Render>(view: Entity<V>) -> AnyView {
    AnyView::from(view).cached(StyleRefinement::default().size_full())
}

/// Where a menu of `size` goes that belongs to a line of text: at `below`,
/// the point under the start of the word it is for, or over the line where
/// the window has no room under it, and no further right than fits.
fn menu_origin(below: Point<Pixels>, line_height: Pixels, size: Size<Pixels>, window: Size<Pixels>) -> Point<Pixels> {
    let left = below.x.min(window.width - size.width - px(8.)).max(px(0.));
    let over = below.y - line_height - size.height;
    let top = if below.y + size.height > window.height && over >= px(0.) { over } else { below.y };
    point(left, top)
}

/// Counts in the frame log, under `name`, each time `entity` asks to be drawn
/// again. Does nothing when no log is kept.
fn log_redraws_of<T: 'static>(entity: &Entity<T>, name: &'static str, cx: &mut Context<Workspace>) {
    if frame_log::is_on() {
        cx.observe(entity, move |_, _, _| frame_log::count(name)).detach();
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if frame_log::is_on() {
            self.log_frame(cx);
        }
        // Who last changed the line of the cursor, and when.
        let editor = self.project.read(cx).active_editor().cloned();
        let blame = editor.and_then(|editor| editor.update(cx, |editor, _| editor.blame_at_cursor()));
        let blame = blame.map(|commit| {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
            let when = crate::git::ago(commit.time, now.map_or(commit.time, |now| now.as_secs()));
            format!("{}, {when}  ·  {}", commit.author, commit.summary)
        });
        let project = self.project.read(cx);
        let has_folder = project.root().is_some();
        let editor = project.active_editor().cloned();
        let server_status = self.language_servers.read(cx).status(cx);
        let mut problem = None;
        let mut conflict = None;
        let mut completion = None;
        let mut hover = None;
        let mut signature = None;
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
                conflict = editor.conflict_at();
                // The problem under the cursor, in one line.
                problem = editor.diagnostic_at_cursor().map(|problem| {
                    let message = problem.message.lines().next().unwrap_or_default().to_string();
                    (message, problem.severity.color())
                });
                completion = editor.completion_view();
                // Documentation gives way to the completion menu.
                hover = editor.hover_view().filter(|_| completion.is_none());
                signature = editor.signature_view().map(|(origin, signature)| (origin, signature.clone()));
                let mut parts = Vec::new();
                match editor.problem_counts() {
                    (0, 0) => {}
                    (errors, warnings) => parts.push(format!("✕ {errors}  ⚠ {warnings}")),
                }
                parts.push(match editor.cursor_count() {
                    1 => format!("Ln {line}, Col {column}"),
                    cursors => format!("{cursors} cursors"),
                });
                parts.push(match buffer.line_count() {
                    1 => "1 line".to_string(),
                    lines => format!("{lines} lines"),
                });
                parts.push(buffer.language_name().unwrap_or("Plain text").to_string());
                (file, parts.join("  ·  "))
            }
            None => (project.name().unwrap_or_default(), String::new()),
        };
        // What a language server says of itself can be a sentence long, a
        // reason it stopped for one. It is given the room that is left and
        // cut to it, so that it never pushes the rest off the bar.
        // An error is of what the user just did, and has the bar before it.
        let server_status = server_status.filter(|_| editor.is_some() && self.error.is_none());
        // The files on offer for a name being typed in the chat's prompt
        // are drawn the same way.
        let completion = completion
            .or_else(|| self.ai_panel.read(cx).mention_menu(cx).filter(|_| self.ai_panel_visible));
        let completion = completion.map(|menu| {
            let size = size(px(MENU_WIDTH), px(MENU_ROW_HEIGHT * menu.rows.len() as f32 + 2.));
            let origin = menu_origin(menu.origin, menu.line_height, size, window.viewport_size());
            let rows = menu.rows.into_iter().enumerate().map(|(row, (label, detail))| {
                div()
                    .h(px(MENU_ROW_HEIGHT))
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_2()
                    .when(row == menu.selected, |this| this.bg(rgb(Role::Selected)))
                    .child(div().flex_none().child(label))
                    .child(div().truncate().text_color(rgb(TAB_TEXT)).child(detail))
            });
            div()
                .absolute()
                .left(origin.x)
                .top(origin.y)
                .w(px(MENU_WIDTH))
                .flex()
                .flex_col()
                .rounded_md()
                .border_1()
                .border_color(rgb(Role::PopupBorder))
                .bg(rgb(Role::Popup))
                .shadow_lg()
                .overflow_hidden()
                .font_family("Menlo")
                .text_size(px(12.))
                .text_color(rgb(ACTIVE_TAB_TEXT))
                .children(rows)
        });
        let changed = project.git_change_count();
        let branch = project.branch().map(|branch| match changed {
            0 => format!("⎇ {branch}"),
            count => format!("⎇ {branch}  ·  {count}"),
        });

        let recent = if editor.is_none() { self.other_recent_folders(cx) } else { Vec::new() };
        // The tabs are in one pane or two, each showing a tab of its own.
        let is_split = project.is_split();
        let active_pane = project.active_pane();
        let beside = project.shown_in(Pane::Second).cloned().filter(|_| is_split);
        let first = project.shown_in(Pane::First).cloned();
        let (tabs_left, tabs_width) = self.tabs_span(window, cx);
        let first_width = tabs_width * self.split;
        // While a tab is dragged, the place under each pane's tabs takes it
        // too: a pane takes it for itself, and the right half of a lone pane
        // opens a second one for it.
        let dragging = cx.has_active_drag();
        let pane_of_tab = |pane: Pane, editor: Entity<Editor>, cx: &mut Context<Self>| {
            let takes = if is_split { pane } else { Pane::Second };
            let drop_zone = dragging.then(|| {
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right_0()
                    .w(gpui::relative(if is_split { 1. } else { 0.5 }))
                    .drag_over::<DraggedTab>(|style, _, _, _| {
                        style.bg(rgba(DROP_TINT)).border_l_1().border_color(rgb(DROP_MARK))
                    })
                    .on_drop(cx.listener(move |this, dragged: &DraggedTab, window, cx| {
                        this.drop_tab(dragged, takes, None, window, cx);
                    }))
            });
            div()
                .relative()
                .flex_1()
                .overflow_hidden()
                // A click in a pane gives it the keyboard.
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                        this.project.update(cx, |project, cx| {
                            if project.active_pane() != pane {
                                project.focus_other_pane(cx);
                            }
                        });
                    }),
                )
                .child(kept(editor))
                .children(drop_zone)
                .into_any_element()
        };
        let beside = beside.map(|editor| pane_of_tab(Pane::Second, editor, cx));
        let center = match first {
            Some(editor) => pane_of_tab(Pane::First, editor, cx),
            None => div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_1()
                .text_size(px(13.))
                .text_color(rgb(TAB_TEXT))
                .child(div().text_size(px(20.)).text_color(rgb(ACTIVE_TAB_TEXT)).child(if has_folder { "No file is open" } else { "geckon" }))
                .child(div().mb_3().child(if has_folder {
                    "Pick a file in the list, or:"
                } else {
                    "Open a folder to work on its files with the assistant beside them."
                }))
                // What there is to do, each with its keys as they are bound now.
                .children(start_tips(has_folder, cx).into_iter().map(|(what, keys)| {
                    div()
                        .w(px(360.))
                        .flex()
                        .justify_between()
                        .child(what)
                        .child(div().text_color(rgb(ACTIVE_TAB_TEXT)).child(keys))
                }))
                .children((recent.is_empty() && !has_folder).then(|| {
                    div()
                        .mt_4()
                        .w(px(360.))
                        .text_size(px(12.))
                        .child("The assistant asks for the API key of its model's provider (Anthropic, OpenAI or DeepSeek) the first time it is used, and keeps it in the macOS Keychain.")
                }))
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
                                .text_color(rgb(Role::Accent))
                                .hover(|style| style.text_color(rgb(ACTIVE_TAB_TEXT)))
                                .child(recent_label(&folder))
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.switch_folder(folder.clone(), window, cx)
                                }))
                        }))
                }))
                .into_any_element(),
        };
        let tabs = self.render_tabs(Pane::First, cx);
        let tabs_beside = is_split.then(|| self.render_tabs(Pane::Second, cx));
        let side_bar_shown = has_folder && self.side_bar_visible;
        // The switch for the list of problems says how many there are.
        let tests_label: SharedString = self.tests_panel.read(cx).label().into();
        let problems_label: SharedString = match self.language_servers.read(cx).problem_totals() {
            (0, 0) => "Problems".into(),
            (errors, warnings) => format!("Problems ({})", errors + warnings).into(),
        };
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
            // For the frame log: what input reached the window.
            .when(frame_log::is_on(), |root| {
                root.on_mouse_move(|_, _, _| frame_log::count("in.move"))
                    .on_scroll_wheel(|_, _, _| frame_log::count("in.scroll"))
                    .capture_any_mouse_down(|_, _, _| frame_log::count("in.down"))
                    .capture_any_mouse_up(|_, _, _| frame_log::count("in.up"))
                    .capture_key_down(|_, _, _| frame_log::count("in.key"))
                    .on_modifiers_changed(|_, _, _| frame_log::count("in.modifiers"))
            })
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
            .on_action(cx.listener(Self::move_tab_to_other_pane))
            .on_action(cx.listener(Self::focus_other_pane))
            .on_action(cx.listener(Self::join_panes))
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
            .on_action(cx.listener(Self::open_settings_file))
            .on_action(cx.listener(Self::open_crash_log))
            .on_action(cx.listener(Self::open_keys))
            .on_action(cx.listener(Self::open_snippets))
            .on_action(cx.listener(Self::open_mcp_servers))
            .on_action(cx.listener(Self::toggle_terminal))
            .on_action(cx.listener(Self::show_file_changes))
            .on_action(cx.listener(Self::switch_branch))
            .on_action(cx.listener(Self::new_branch))
            .on_action(cx.listener(|this, _: &GitPull, _, cx| {
                if this.changes_on_show(cx) {
                    this.changes_panel.update(cx, |panel, cx| panel.pull(cx));
                }
            }))
            .on_action(cx.listener(|this, _: &GitPush, _, cx| {
                if this.changes_on_show(cx) {
                    this.changes_panel.update(cx, |panel, cx| panel.push(cx));
                }
            }))
            .on_action(cx.listener(|this, _: &GitFetch, _, cx| {
                if this.changes_on_show(cx) {
                    this.changes_panel.update(cx, |panel, cx| panel.fetch(cx));
                }
            }))
            .on_action(cx.listener(Self::show_debug))
            .on_action(cx.listener(Self::show_problems))
            .on_action(cx.listener(Self::show_tests))
            .on_action(cx.listener(Self::run_tests))
            .on_action(cx.listener(Self::run_test_at_cursor))
            .on_action(cx.listener(Self::stop_tests))
            .on_action(cx.listener(Self::start_debugging))
            .on_action(cx.listener(Self::choose_debug_target))
            .on_action(cx.listener(Self::restart_debugging))
            .on_action(cx.listener(Self::toggle_breakpoint))
            .on_action(cx.listener(Self::edit_breakpoint_condition))
            .on_action(cx.listener(Self::edit_breakpoint_hits))
            .on_action(cx.listener(Self::run_to_cursor))
            .on_action(cx.listener(|this, _: &ToggleStopOnErrors, _, cx| {
                this.debugger.update(cx, |debugger, cx| debugger.set_stop_on_errors(!debugger.stops_on_errors(), cx))
            }))
            .on_action(cx.listener(Self::open_debug_configurations))
            .on_action(cx.listener(|this, _: &StopDebugging, _, cx| this.debugger.update(cx, |debugger, cx| debugger.stop(cx))))
            .on_action(cx.listener(|this, _: &PauseDebugging, _, cx| this.debugger.update(cx, |debugger, cx| debugger.pause(cx))))
            .on_action(cx.listener(|this, _: &StepOver, _, cx| this.debugger.update(cx, |debugger, cx| debugger.step_over(cx))))
            .on_action(cx.listener(|this, _: &StepInto, _, cx| this.debugger.update(cx, |debugger, cx| debugger.step_into(cx))))
            .on_action(cx.listener(|this, _: &StepOut, _, cx| this.debugger.update(cx, |debugger, cx| debugger.step_out(cx))))
            .on_action(cx.listener(Self::quick_fix))
            .on_action(cx.listener(Self::find_references))
            .on_action(cx.listener(Self::fix_with_ai))
            .on_action(cx.listener(Self::open_recent))
            .on_action(cx.listener(Self::show_commands))
            .on_action(cx.listener(Self::show_changes))
            .on_action(cx.listener(Self::go_to_symbol))
            .on_action(cx.listener(Self::review_changes))
            .on_action(cx.listener(|this, _: &TakeOurs, _, cx| this.take_side(git::Side::Ours, cx)))
            .on_action(cx.listener(|this, _: &TakeTheirs, _, cx| this.take_side(git::Side::Theirs, cx)))
            .on_action(cx.listener(|this, _: &TakeBoth, _, cx| this.take_side(git::Side::Both, cx)))
            .on_action(cx.listener(Self::next_conflict))
            .on_action(cx.listener(Self::abort_merge))
            .on_action(cx.listener(Self::show_history))
            .on_action(cx.listener(Self::show_graph))
            .on_action(cx.listener(Self::rebase_onto_branch))
            .on_action(cx.listener(Self::interactive_rebase))
            .on_action(cx.listener(Self::continue_rebase))
            .on_action(cx.listener(Self::abort_rebase))
            .on_action(cx.listener(Self::show_file_history))
            .on_action(cx.listener(Self::stash_changes))
            .on_action(cx.listener(Self::unstash))
            .on_action(cx.listener(Self::find_symbol))
            .on_action(cx.listener(|this, _: &ZoomIn, _, cx| this.zoom(Some(1.), cx)))
            .on_action(cx.listener(|this, _: &ZoomOut, _, cx| this.zoom(Some(-1.), cx)))
            .on_action(cx.listener(|this, _: &ZoomReset, _, cx| this.zoom(None, cx)))
            .on_action(cx.listener(|this, _: &ToggleSoftWrap, _, cx| this.toggle_soft_wrap(cx)))
            .on_action(cx.listener(|this, _: &ToggleInlayHints, _, cx| this.toggle_inlay_hints(cx)))
            .on_action(cx.listener(|this, _: &SwitchTheme, window, cx| this.switch_theme(window, cx)))
            // Files dropped on the window from outside are opened, unless
            // something in it, as the chat does, takes them for itself.
            .on_drop(cx.listener(|this, dropped: &gpui::ExternalPaths, window, cx| {
                this.open_dropped(dropped.paths(), window, cx);
            }))
            .on_action(cx.listener(|this, _: &Tab1, window, cx| this.show_tab(Some(0), window, cx)))
            .on_action(cx.listener(|this, _: &Tab2, window, cx| this.show_tab(Some(1), window, cx)))
            .on_action(cx.listener(|this, _: &Tab3, window, cx| this.show_tab(Some(2), window, cx)))
            .on_action(cx.listener(|this, _: &Tab4, window, cx| this.show_tab(Some(3), window, cx)))
            .on_action(cx.listener(|this, _: &Tab5, window, cx| this.show_tab(Some(4), window, cx)))
            .on_action(cx.listener(|this, _: &Tab6, window, cx| this.show_tab(Some(5), window, cx)))
            .on_action(cx.listener(|this, _: &Tab7, window, cx| this.show_tab(Some(6), window, cx)))
            .on_action(cx.listener(|this, _: &Tab8, window, cx| this.show_tab(Some(7), window, cx)))
            .on_action(cx.listener(|this, _: &LastTab, window, cx| this.show_tab(None, window, cx)))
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
                            SideBar::Files => side_bar.child(kept(self.file_tree.clone())),
                            SideBar::Search => side_bar.child(kept(self.search_panel.clone())),
                            SideBar::Changes => side_bar.child(kept(self.changes_panel.clone())),
                            SideBar::Debug => side_bar.child(kept(self.debug_panel.clone())),
                            SideBar::Problems => side_bar.child(kept(self.problems_panel.clone())),
                            SideBar::Tests => side_bar.child(kept(self.tests_panel.clone())),
                        })
                    })
                    .child(
                        div()
                            .flex_1()
                            .h_full()
                            .overflow_hidden()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .relative()
                                    .flex_1()
                                    .overflow_hidden()
                                    .flex()
                                    .flex_row()
                                    .child(
                                        div()
                                            .h_full()
                                            .overflow_hidden()
                                            .flex()
                                            .flex_col()
                                            .map(|pane| match is_split {
                                                true => pane.w(first_width).flex_none(),
                                                false => pane.flex_1(),
                                            })
                                            .child(tabs)
                                            // What is asked of a file is asked in its pane.
                                            .children(find_bar.clone().filter(|_| active_pane == Pane::First))
                                            .children(inline_edit.clone().filter(|_| active_pane == Pane::First))
                                            .child(center),
                                    )
                                    .children(beside.map(|beside| {
                                        div()
                                            .flex_1()
                                            .h_full()
                                            .overflow_hidden()
                                            .flex()
                                            .flex_col()
                                            .border_l_1()
                                            .border_color(rgb(BORDER))
                                            .children(tabs_beside)
                                            .children(find_bar.filter(|_| active_pane == Pane::Second))
                                            .children(inline_edit.filter(|_| active_pane == Pane::Second))
                                            .child(beside)
                                    }))
                                    // What lies over the tabs comes after
                                    // them: a later child is drawn over an
                                    // earlier one and takes the mouse from
                                    // it. Put before them, these were drawn
                                    // under the text and never seen.
                                    // The branch graph lies over the tabs
                                    // until it is closed.
                                    .children(self.graph_view.clone().map(|graph| {
                                        div().absolute().top_0().left_0().size_full().occlude().debug_selector(|| "graph".into()).child(kept(graph))
                                    }))
                                    // The plan of an interactive rebase lies
                                    // over the graph it was made from.
                                    .children(self.rebase_plan.clone().map(|plan| {
                                        div().absolute().top_0().left_0().size_full().occlude().debug_selector(|| "rebase-plan".into()).child(kept(plan))
                                    }))
                                    // What changed in a file lies over the
                                    // tabs until it is closed, and over the
                                    // graph it was opened from.
                                    .children(self.diff.clone().map(|diff| {
                                        div().absolute().top_0().left_0().size_full().occlude().debug_selector(|| "diff".into()).child(kept(diff))
                                    })),
                            )
                            .children(terminal.map(|terminal| {
                                div()
                                    .h(self.terminal_height)
                                    .flex_none()
                                    .border_t_1()
                                    .border_color(rgb(BORDER))
                                    .child(kept(terminal))
                            })),
                    )
                    .when(self.ai_panel_visible, |this| {
                        this.child(
                            div()
                                .w(self.ai_panel_width)
                                .h_full()
                                .flex_none()
                                .child(kept(self.ai_panel.clone())),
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
                            .flex_1()
                            .min_w_0()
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
                            .children(branch.map(|branch| {
                                div()
                                    .id("show-changes")
                                    .flex_none()
                                    .cursor_pointer()
                                    .hover(|style| style.text_color(rgb(Role::Accent)))
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.show_changes(&ShowChanges, window, cx)
                                    }))
                                    .child(branch)
                            }))
                            .child(match (self.error.clone(), problem) {
                                (Some(error), _) => div()
                                    .debug_selector(|| "status-error".into())
                                    .min_w_0()
                                    .truncate()
                                    .text_color(rgb(STATUS_ERROR))
                                    .child(error),
                                // In a conflict, the ways to resolve it.
                                (None, _) if conflict.is_some() => {
                                    let (at, of) = conflict.unwrap_or_default();
                                    // In a rebase, git's "ours" is the base
                                    // and "theirs" the commit being put on it.
                                    let (ours, theirs) = match self.project.read(cx).git_rebasing() {
                                        Some(_) => ("Take the base", "Take yours"),
                                        None => ("Take ours", "Take theirs"),
                                    };
                                    let side = |id: &'static str, label: &'static str, side: git::Side| {
                                        div()
                                            .id(id)
                                            .flex_none()
                                            .cursor_pointer()
                                            .text_color(rgb(Role::Accent))
                                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.take_side(side, cx)))
                                            .child(label)
                                    };
                                    div()
                                        .flex()
                                        .gap_3()
                                        .child(div().flex_none().child(format!("Conflict {at} of {of}:")))
                                        .child(side("take-ours", ours, git::Side::Ours))
                                        .child(side("take-theirs", theirs, git::Side::Theirs))
                                        .child(side("take-both", "Take both", git::Side::Both))
                                }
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
                                            .text_color(rgb(Role::Accent))
                                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                                this.fix_with_ai(&FixWithAi, window, cx)
                                            }))
                                            .child("Fix with AI"),
                                    )
                                    .child(div().truncate().text_color(rgb(color)).child(message)),
                                (None, None) => div()
                                    .min_w_0()
                                    .flex()
                                    .gap_4()
                                    .overflow_hidden()
                                    .child(div().flex_none().child(status.0))
                                    .children(blame.map(|blame| div().truncate().text_color(rgb(TAB_TEXT)).child(blame))),
                            }),
                    )
                    .child(
                        div()
                            .max_w(gpui::relative(0.7))
                            .flex()
                            .gap_4()
                            .children(server_status.map(|status| {
                                div().debug_selector(|| "server-status".into()).min_w_0().truncate().child(status)
                            }))
                            .child(div().flex_none().child(status.1))
                            .child(panel_switch("toggle-problems", problems_label, side_bar_shown && self.side_bar == SideBar::Problems).on_click(
                                cx.listener(|this, _: &ClickEvent, window, cx| {
                                    if this.side_bar == SideBar::Problems && this.side_bar_visible {
                                        this.toggle_panel(Panel::SideBar, window, cx);
                                    } else {
                                        this.show_problems(&ShowProblems, window, cx);
                                    }
                                }),
                            ))
                            .child(panel_switch("toggle-tests", tests_label, side_bar_shown && self.side_bar == SideBar::Tests).on_click(
                                cx.listener(|this, _: &ClickEvent, window, cx| {
                                    if this.side_bar == SideBar::Tests && this.side_bar_visible {
                                        this.toggle_panel(Panel::SideBar, window, cx);
                                    } else {
                                        this.show_tests(&ShowTests, window, cx);
                                    }
                                }),
                            ))
                            .child(panel_switch("toggle-debug", "Debug", side_bar_shown && self.side_bar == SideBar::Debug).on_click(
                                cx.listener(|this, _: &ClickEvent, window, cx| {
                                    if this.side_bar == SideBar::Debug && this.side_bar_visible {
                                        this.toggle_panel(Panel::SideBar, window, cx);
                                    } else {
                                        this.show_debug(&ShowDebug, window, cx);
                                    }
                                }),
                            ))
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
            .children(is_split.then(|| {
                // The line between the panes, to drag; it ends where the terminal begins.
                let terminal = if terminal_shown { self.terminal_height } else { px(0.) };
                div()
                    .id("split-edge")
                    .absolute()
                    .top_0()
                    .bottom(px(STATUS_BAR_HEIGHT) + terminal)
                    .left(tabs_left + first_width - px(3.))
                    .w(px(6.))
                    .cursor(CursorStyle::ResizeLeftRight)
                    .hover(|style| style.bg(rgba(RESIZE_HANDLE)))
                    .when(self.resizing == Some(Panel::Split), |this| this.bg(rgba(RESIZE_HANDLE)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, _, cx| this.press_panel_edge(Panel::Split, event, cx)),
                    )
            }))
            // The settings are a screen of their own: they take the whole
            // window, the panels at its sides and the status bar included.
            // Between the file list and the assistant they read as one more
            // file. What is asked for a typed setting comes over them.
            .children(self.settings_view.clone().map(|view| {
                div().absolute().top_0().left_0().size_full().occlude().debug_selector(|| "settings".into()).child(kept(view))
            }))
            .children(self.render_tab_menu(cx))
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
                    .border_color(rgb(Role::PopupBorder))
                    .bg(rgb(Role::Popup))
                    .shadow_lg()
                    .font_family("Menlo")
                    .text_size(px(12.))
                    .text_color(rgb(ACTIVE_TAB_TEXT))
                    .child(text)
            }))
            // The signature of the call being typed, above the cursor, with
            // the parameter the cursor is at picked out.
            .children(signature.map(|(origin, signature)| {
                let picked = gpui::HighlightStyle {
                    color: Some(rgb(Role::Accent).into()),
                    font_weight: Some(gpui::FontWeight::BOLD),
                    ..Default::default()
                };
                let highlights: Vec<_> = signature.parameter.into_iter().map(|parameter| (parameter, picked)).collect();
                div()
                    .debug_selector(|| "signature".into())
                    .absolute()
                    .left(origin.x)
                    .bottom(window.viewport_size().height - origin.y)
                    .max_w(px(640.))
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(Role::PopupBorder))
                    .bg(rgb(Role::Popup))
                    .shadow_lg()
                    .font_family("Menlo")
                    .text_size(px(12.))
                    .text_color(rgb(ACTIVE_TAB_TEXT))
                    .child(StyledText::new(signature.label).with_highlights(highlights))
            }))
            .children(self.picker.clone())
    }
}

#[cfg(test)]
mod tests {
    use gpui::{TestAppContext, VisualTestContext, WindowHandle, point};

    use super::*;
    use crate::project::testing::TempProject;

    mod watching;

    fn open(path: &Path, cx: &mut TestAppContext) -> WindowHandle<Workspace> {
        cx.update(crate::keys::bind_usual);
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
        assert_eq!(folder.read("a.rs"), "xfn a() {}\n");

        cx.simulate_keystrokes("cmd-w");
        assert_eq!(tabs(window, &mut cx), ["[b.rs]"]);
        cx.simulate_keystrokes("cmd-w");
        assert_eq!(tabs(window, &mut cx), Vec::<String>::new());
        // With no tab the shortcuts still reach the workspace.
        cx.simulate_keystrokes("cmd-n");
        assert_eq!(tabs(window, &mut cx), ["[untitled]"]);
    }

    #[gpui::test]
    fn a_command_is_run_by_typing_part_of_its_name(cx: &mut TestAppContext) {
        let folder = TempProject::new(&[("a.rs", "one\ntwo\n"), ("b.rs", "")]);
        let window = open(&folder.root, cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        window
            .update(&mut cx, |workspace, window, cx| workspace.open_path(&folder.path("a.rs"), window, cx))
            .unwrap();
        cx.run_until_parked();

        // A command of the editor's is carried out in the file that had the
        // keyboard before the palette took it.
        cx.simulate_keystrokes("cmd-shift-p");
        cx.simulate_input("dupl");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(file_text(window, &mut cx), "one\none\ntwo\n");
        assert!(window.update(&mut cx, |workspace, _, _| workspace.picker.is_none()).unwrap());
        // The keyboard is back in the file, on the copy of the line.
        cx.simulate_input("x");
        assert_eq!(file_text(window, &mut cx), "one\nxone\ntwo\n");

        // One of the window's own may open another pop-up in its turn.
        cx.simulate_keystrokes("cmd-shift-p");
        cx.simulate_input("gotofile");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.simulate_input("b.rs");
        cx.simulate_keystrokes("enter");
        assert_eq!(tabs(window, &mut cx), ["a.rs*", "[b.rs]"]);

        // Every row says which keys do the same, where there are any.
        cx.update(|_, cx| {
            let commands = palette::commands();
            let keys = |name: &str| commands.iter().find(|command| command.name == name).unwrap().keys(cx);
            assert_eq!(keys("Go to File…"), "⌘P");
            assert_eq!(keys("Duplicate Line"), "⌥⇧↓");
            assert_eq!(keys("Open File…"), "⌘O");
        });
    }

    #[gpui::test]
    fn tabs_are_shown_in_two_panes_side_by_side(cx: &mut TestAppContext) {
        let state = TempProject::new(&[]);
        let session_file = state.path("session.json");
        let folder = TempProject::new(&[("a.rs", "a\n"), ("b.rs", "b\n"), ("c.rs", "c\n")]);
        cx.update(|cx| {
            crate::editor::bind_keys(cx);
            bind_keys(cx);
        });
        let (root, file) = (folder.root.clone(), session_file.clone());
        let window = cx.add_window(|window, cx| Workspace::with_session(Some(root), Some(file), window, cx));
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.simulate_resize(gpui::size(px(1400.), px(900.)));
        for name in ["a.rs", "b.rs", "c.rs"] {
            window
                .update(&mut cx, |workspace, window, cx| workspace.open_path(&folder.path(name), window, cx))
                .unwrap();
        }
        // The tabs of each pane, the one on show in brackets and a star on
        // those with unsaved changes, and the pane that has the keyboard.
        let panes = |window: WindowHandle<Workspace>, cx: &mut VisualTestContext| {
            cx.run_until_parked();
            window
                .update(cx, |workspace, _, cx| {
                    let project = workspace.project.read(cx);
                    let titles = |pane: Pane| -> String {
                        let shown = project.shown_in(pane);
                        let tabs = project.pane_tabs(pane).into_iter().map(|index| {
                            let tab = &project.tabs()[index];
                            let buffer = tab.read(cx).buffer();
                            let title = format!("{}{}", tab_title(buffer), if buffer.is_dirty() { "*" } else { "" });
                            if shown == Some(tab) { format!("[{title}]") } else { title }
                        });
                        tabs.collect::<Vec<_>>().join(" ")
                    };
                    (titles(Pane::First), titles(Pane::Second), project.active_pane())
                })
                .unwrap()
        };
        // Where the tab on show in each pane was drawn.
        let drawn = |window: WindowHandle<Workspace>, cx: &mut VisualTestContext| {
            cx.run_until_parked();
            window
                .update(cx, |workspace, _, cx| {
                    let project = workspace.project.read(cx);
                    let bounds = |pane: Pane| project.shown_in(pane).unwrap().read(cx).drawn_in().unwrap();
                    (bounds(Pane::First), bounds(Pane::Second))
                })
                .unwrap()
        };
        let none = gpui::Modifiers::default();
        assert_eq!(panes(window, &mut cx), ("a.rs b.rs [c.rs]".into(), "".into(), Pane::First));

        // Cmd-Backslash moves the tab to a second pane beside the first.
        cx.simulate_keystrokes("cmd-\\");
        assert_eq!(panes(window, &mut cx), ("a.rs [b.rs]".into(), "[c.rs]".into(), Pane::Second));
        let width = f32::from(window.update(&mut cx, |_, window, _| window.viewport_size().width).unwrap());
        let (first, second) = drawn(window, &mut cx);
        // The two share what is between the side panels, half each, with
        // a line between them.
        let tabs_width = width - SIDE_BAR_WIDTH - AI_PANEL_WIDTH;
        assert_eq!(f32::from(first.left()), SIDE_BAR_WIDTH);
        assert_eq!(f32::from(first.size.width), tabs_width / 2.);
        assert_eq!(f32::from(second.left()), SIDE_BAR_WIDTH + tabs_width / 2. + 1.);
        assert_eq!(f32::from(second.right()), width - AI_PANEL_WIDTH);
        assert_eq!((first.top(), first.bottom()), (second.top(), second.bottom()));
        assert!(first.size.height > px(400.));

        // The keyboard is in the pane the tab went to, and goes to the
        // other with Cmd-Alt-Backslash or a click.
        cx.simulate_input("x");
        cx.simulate_keystrokes("cmd-alt-\\");
        cx.simulate_input("y");
        assert_eq!(panes(window, &mut cx), ("a.rs [b.rs*]".into(), "[c.rs*]".into(), Pane::First));
        assert_eq!(folder.read("b.rs"), "b\n");
        assert_eq!(file_text(window, &mut cx), "yb\n");
        cx.simulate_click(second.center(), none);
        assert_eq!(panes(window, &mut cx).2, Pane::Second);
        assert_eq!(file_text(window, &mut cx), "xc\n");
        // The click is a click in the text too: the cursor is where it was made.
        cx.simulate_input("z");
        assert_eq!(file_text(window, &mut cx), "xc\nz");
        // A file that is open is shown where it is; the tabs are gone
        // through, and counted, pane by pane.
        window
            .update(&mut cx, |workspace, window, cx| workspace.open_path(&folder.path("a.rs"), window, cx))
            .unwrap();
        assert_eq!(panes(window, &mut cx), ("[a.rs] b.rs*".into(), "[c.rs*]".into(), Pane::First));
        cx.simulate_keystrokes("ctrl-tab");
        assert_eq!(panes(window, &mut cx), ("a.rs [b.rs*]".into(), "[c.rs*]".into(), Pane::First));
        cx.simulate_keystrokes("cmd-1 cmd-alt-\\ cmd-1");
        assert_eq!(panes(window, &mut cx), ("[a.rs] b.rs*".into(), "[c.rs*]".into(), Pane::Second));

        // The line between the panes follows the pointer, as far as leaves
        // both of use.
        let left = SIDE_BAR_WIDTH;
        let selected = selection(window, &mut cx);
        cx.simulate_mouse_down(point(second.left(), px(300.)), MouseButton::Left, none);
        cx.simulate_mouse_move(point(px(left + 300.), px(310.)), MouseButton::Left, none);
        assert_eq!(f32::from(drawn(window, &mut cx).0.size.width), 300.);
        cx.simulate_mouse_move(point(px(left + 20.), px(310.)), MouseButton::Left, none);
        assert_eq!(f32::from(drawn(window, &mut cx).0.size.width), MIN_PANE_WIDTH);
        cx.simulate_mouse_move(point(px(left + 400.), px(310.)), MouseButton::Left, none);
        cx.simulate_mouse_up(point(px(left + 400.), px(310.)), MouseButton::Left, none);
        cx.simulate_mouse_move(point(px(left + 500.), px(310.)), None, none);
        let (first, second) = drawn(window, &mut cx);
        assert_eq!((f32::from(first.size.width), f32::from(second.left())), (400., left + 401.));
        // The text was not selected by the drag over it.
        assert_eq!(selection(window, &mut cx), selected);

        // The next launch has the same tabs in the same panes, each showing
        // what it did.
        cx.simulate_keystrokes("cmd-alt-\\ ctrl-tab cmd-alt-\\");
        assert_eq!(panes(window, &mut cx), ("a.rs [b.rs*]".into(), "[c.rs*]".into(), Pane::Second));
        let file = session_file.clone();
        let again = cx.update(|_, cx| cx.open_window(Default::default(), |window, cx| {
            cx.new(|cx| Workspace::with_session(None, Some(file), window, cx))
        }))
        .unwrap();
        let mut second_cx = VisualTestContext::from_window(again.into(), &cx);
        assert_eq!(panes(again, &mut second_cx), ("a.rs [b.rs]".into(), "[c.rs]".into(), Pane::Second));
        let kept = again.update(&mut second_cx, |workspace, _, _| workspace.split).unwrap();
        assert!((kept - 400. / tabs_width).abs() < 0.001, "{kept}");

        // Closing the last tab of a pane closes the pane.
        cx.simulate_keystrokes("cmd-z cmd-z cmd-w");
        assert_eq!(panes(window, &mut cx), ("a.rs [b.rs*]".into(), "".into(), Pane::First));
        let alone = window
            .update(&mut cx, |workspace, _, cx| workspace.active_editor(cx).unwrap().read(cx).drawn_in().unwrap())
            .unwrap();
        assert_eq!(f32::from(alone.size.width), tabs_width);
    }

    #[gpui::test]
    fn a_tab_is_dragged_to_another_place_or_pane(cx: &mut TestAppContext) {
        let folder = TempProject::new(&[("a.rs", "a\n"), ("b.rs", "b\n"), ("c.rs", "c\n")]);
        let window = open(&folder.root, cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.simulate_resize(gpui::size(px(1400.), px(900.)));
        for name in ["a.rs", "b.rs", "c.rs"] {
            window
                .update(&mut cx, |workspace, window, cx| workspace.open_path(&folder.path(name), window, cx))
                .unwrap();
        }
        // The tabs of each pane, the one on show in brackets.
        let panes = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            window
                .update(cx, |workspace, _, cx| {
                    let project = workspace.project.read(cx);
                    let titles = |pane: Pane| -> String {
                        let shown = project.shown_in(pane);
                        let tabs = project.pane_tabs(pane).into_iter().map(|index| {
                            let tab = &project.tabs()[index];
                            let title = tab_title(tab.read(cx).buffer());
                            if shown == Some(tab) { format!("[{title}]") } else { title }
                        });
                        tabs.collect::<Vec<_>>().join(" ")
                    };
                    format!("{} | {}", titles(Pane::First), titles(Pane::Second))
                })
                .unwrap()
        };
        let none = gpui::Modifiers::default();
        // Presses on a tab, carries it to a point and lets go there.
        let drag = |tab: &'static str, to: Point<Pixels>, cx: &mut VisualTestContext| {
            cx.run_until_parked();
            let from = cx.debug_bounds(tab).unwrap().center();
            cx.simulate_mouse_down(from, MouseButton::Left, none);
            cx.simulate_mouse_move(from + point(px(6.), px(0.)), MouseButton::Left, none);
            cx.simulate_mouse_move(to, MouseButton::Left, none);
            cx.simulate_mouse_up(to, MouseButton::Left, none);
        };
        let center_of = |tab: &'static str, cx: &mut VisualTestContext| {
            cx.run_until_parked();
            cx.debug_bounds(tab).unwrap().center()
        };
        let editor_area = |pane: Pane, cx: &mut VisualTestContext| {
            cx.run_until_parked();
            window
                .update(cx, |workspace, _, cx| workspace.project.read(cx).shown_in(pane).unwrap().read(cx).drawn_in().unwrap())
                .unwrap()
        };
        assert_eq!(panes(&mut cx), "a.rs b.rs [c.rs] | ");

        // Dropped on a tab, the dragged one goes in front of it and is shown.
        let on_a = center_of("tab-a.rs", &mut cx);
        drag("tab-c.rs", on_a, &mut cx);
        assert_eq!(panes(&mut cx), "[c.rs] a.rs b.rs | ");
        // Dropped past the last tab, it becomes the last.
        let bar_end = point(on_a.x + px(600.), on_a.y);
        drag("tab-c.rs", bar_end, &mut cx);
        assert_eq!(panes(&mut cx), "a.rs b.rs [c.rs] | ");
        // A press and release without moving is still a click.
        let on_b = center_of("tab-b.rs", &mut cx);
        cx.simulate_click(on_b, none);
        assert_eq!(panes(&mut cx), "a.rs [b.rs] c.rs | ");

        // Dropped on the left half of the file, a tab stays in its pane; on
        // the right half it opens a second pane.
        let area = editor_area(Pane::First, &mut cx);
        drag("tab-a.rs", point(area.left() + area.size.width * 0.25, area.center().y), &mut cx);
        assert_eq!(panes(&mut cx), "a.rs [b.rs] c.rs | ");
        drag("tab-a.rs", point(area.left() + area.size.width * 0.75, area.center().y), &mut cx);
        assert_eq!(panes(&mut cx), "[b.rs] c.rs | [a.rs]");
        // The keyboard is with the tab that was dropped.
        cx.simulate_input("x");
        assert_eq!(file_text(window, &mut cx), "xa\n");

        // With two panes, a tab goes to the pane it is dropped in: on a
        // tab there, past its tabs, or on its file.
        let on_a = center_of("tab-a.rs", &mut cx);
        drag("tab-c.rs", on_a, &mut cx);
        assert_eq!(panes(&mut cx), "[b.rs] | [c.rs] a.rs");
        let first = editor_area(Pane::First, &mut cx);
        drag("tab-a.rs", first.center(), &mut cx);
        assert_eq!(panes(&mut cx), "b.rs [a.rs] | [c.rs]");
        // The last tab of a pane, dragged away, takes the pane with it.
        let on_b = center_of("tab-b.rs", &mut cx);
        drag("tab-c.rs", on_b, &mut cx);
        assert_eq!(panes(&mut cx), "[c.rs] b.rs a.rs | ");
        // Let go where nothing takes it, a tab stays where it was.
        drag("tab-b.rs", point(px(700.), px(895.)), &mut cx);
        assert_eq!(panes(&mut cx), "[c.rs] b.rs a.rs | ");
        assert!(!cx.update(|_, cx| cx.has_active_drag()));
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

    #[gpui::test]
    fn files_and_pictures_come_in_from_outside(cx: &mut TestAppContext) {
        use gpui::{ClipboardItem, ExternalPaths, FileDropEvent, Image, ImageFormat};

        let folder = TempProject::new(&[("a.rs", "fn a() {}\n"), ("notes.md", "notes\n")]);
        let outside = TempProject::new(&[("other.txt", "other\n")]);
        let png = crate::pictures::testing::plain(64, 48, image::ImageFormat::Png);
        std::fs::write(outside.root.join("shot.png"), &png).unwrap();
        let window = open(&folder.root, cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.simulate_resize(gpui::size(px(1400.), px(900.)));
        cx.run_until_parked();
        // Files held over a point of the window and let go there.
        let drop = |paths: Vec<PathBuf>, at: Point<Pixels>, cx: &mut VisualTestContext| {
            cx.simulate_event(FileDropEvent::Entered { position: at, paths: ExternalPaths::new(paths) });
            cx.simulate_event(FileDropEvent::Pending { position: at });
            cx.simulate_event(FileDropEvent::Submit { position: at });
            cx.run_until_parked();
        };
        let chat = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            window
                .update(cx, |workspace, _, cx| {
                    let panel = workspace.ai_panel.read(cx);
                    (panel.attachment_names(), panel.picture_sizes(), panel.prompt_and_message_count(cx).0)
                })
                .unwrap()
        };

        // Dropped where the files are shown, they open in tabs.
        let over_files = window
            .update(&mut cx, |workspace, window, cx| {
                let (left, width) = workspace.tabs_span(window, cx);
                point(left + width * 0.5, px(400.))
            })
            .unwrap();
        drop(vec![folder.path("a.rs"), outside.root.join("other.txt")], over_files, &mut cx);
        assert_eq!(tabs(window, &mut cx), ["a.rs", "[other.txt]"]);

        // Dropped on the chat, they go along with the next message: a
        // picture as a picture, another file as its text.
        cx.simulate_keystrokes("cmd-l");
        cx.run_until_parked();
        let over_chat = cx.debug_bounds("ai-panel").unwrap().center();
        drop(vec![folder.path("notes.md"), outside.root.join("shot.png")], over_chat, &mut cx);
        assert_eq!(chat(&mut cx), (vec!["notes.md".to_string()], vec![(64, 48)], String::new()));
        assert_eq!(tabs(window, &mut cx), ["a.rs", "[other.txt]"]);
        // The picture is shown waiting, and a click takes it off.
        let on_picture = cx.debug_bounds("picture-0").unwrap().center();
        cx.simulate_click(on_picture, gpui::Modifiers::default());
        assert_eq!(chat(&mut cx).1, []);

        // A picture on the clipboard is pasted into the prompt as a picture,
        // and text as text.
        cx.write_to_clipboard(ClipboardItem::new_image(&Image::from_bytes(ImageFormat::Png, png)));
        cx.simulate_keystrokes("cmd-v");
        assert_eq!(chat(&mut cx), (vec!["notes.md".to_string()], vec![(64, 48)], String::new()));
        cx.write_to_clipboard(ClipboardItem::new_string("What is this?".to_string()));
        cx.simulate_keystrokes("cmd-v");
        assert_eq!(chat(&mut cx).2, "What is this?");

        // A folder dropped alone becomes the open folder.
        drop(vec![outside.root.clone()], over_files, &mut cx);
        let root = window.update(&mut cx, |workspace, _, cx| workspace.project.read(cx).root().map(Path::to_path_buf)).unwrap();
        assert_eq!(root, Some(outside.root.clone()));
    }

    /// Every command of the menu bar, by the menu it is in and its name.
    fn menu_commands() -> Vec<(String, Box<dyn gpui::Action>)> {
        let mut commands = Vec::new();
        for menu in crate::menus() {
            for item in menu.items {
                if let gpui::MenuItem::Action { name, action, .. } = item {
                    commands.push((format!("{} ▸ {}", menu.name, name), action));
                }
            }
        }
        commands
    }

    #[gpui::test]
    fn the_menu_commands_are_alive_wherever_the_keyboard_is(cx: &mut TestAppContext) {
        let folder = TempProject::new(&[("a.rs", "fn a() {}\n"), ("b.rs", "fn b() {}\n")]);
        let window = open(&folder.root, cx);
        window.update(cx, |workspace, window, cx| workspace.open_path(&folder.path("a.rs"), window, cx)).unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        // The window in front, as the one whose menu bar is on screen is.
        cx.update(|window, _| window.activate_window());
        // The commands the menu bar would show grey: those nothing that has
        // the keyboard, nor the window, answers to.
        let dead = |cx: &mut VisualTestContext| -> Vec<(String, String)> {
            cx.run_until_parked();
            cx.update(|window, cx| {
                let commands = menu_commands().into_iter().filter(|(_, action)| !window.is_action_available(action.as_ref(), cx));
                commands.map(|(name, action)| (name, action.name().to_string())).collect()
            })
        };
        // The window's own commands answer wherever the keyboard is. Those
        // of the text (undo, copy, fold) answer where there is text to do
        // them to, and are rightly grey elsewhere.
        let check = |place: &str, text_has_the_keys: bool, cx: &mut VisualTestContext| {
            let dead = dead(cx);
            let of_the_window: Vec<&str> = dead.iter().filter(|(_, action)| !action.starts_with("editor::")).map(|(name, _)| name.as_str()).collect();
            assert!(of_the_window.is_empty(), "{place}: dead are {of_the_window:?}");
            if text_has_the_keys {
                assert!(dead.is_empty(), "{place}: dead are {dead:?}");
            }
        };
        let none = gpui::Modifiers::default();
        let size = cx.update(|window, _| window.viewport_size());
        let tabs = window.update(&mut cx, |workspace, window, cx| workspace.tabs_span(window, cx)).unwrap();

        check("in the text", true, &mut cx);
        // Clicks on what takes no keyboard leave it in the text.
        cx.simulate_click(point(size.width * 0.5, size.height - px(8.)), none);
        check("after a click on the status bar", true, &mut cx);
        cx.simulate_click(point(tabs.0 + tabs.1 - px(20.), px(14.)), none);
        check("after a click on the bar of tabs", true, &mut cx);
        cx.simulate_click(point(px(60.), size.height - px(60.)), none);
        check("after a click under the file list", true, &mut cx);
        cx.simulate_click(point(tabs.0 + tabs.1 * 0.5, size.height * 0.5), none);
        check("after a click in the text", true, &mut cx);
        // The assistant's panel: its prompt is text; its messages are not.
        cx.simulate_keystrokes("cmd-l");
        check("in the assistant's prompt", true, &mut cx);
        let panel = cx.debug_bounds("ai-panel").unwrap();
        cx.simulate_click(point(panel.center().x, panel.top() + px(120.)), none);
        check("after a click on the assistant's messages", true, &mut cx);
        cx.simulate_keystrokes("cmd-l");
        // Screens and bars that come and go.
        cx.simulate_keystrokes("cmd-,");
        check("in the settings", false, &mut cx);
        cx.simulate_keystrokes("escape");
        check("after the settings", true, &mut cx);
        cx.simulate_keystrokes("cmd-p");
        check("in the list of files to go to", true, &mut cx);
        cx.simulate_keystrokes("escape");
        check("after the list of files to go to", true, &mut cx);
        cx.simulate_keystrokes("cmd-shift-p");
        cx.simulate_keystrokes("escape");
        check("after the command palette", true, &mut cx);
        cx.simulate_keystrokes("cmd-f");
        cx.simulate_keystrokes("escape");
        check("after the find bar", true, &mut cx);
        cx.dispatch_action(ToggleTerminal);
        check("in the terminal", false, &mut cx);
        cx.dispatch_action(ToggleTerminal);
        check("after the terminal", true, &mut cx);
        // With the keyboard taken from everything, it comes back by itself.
        cx.update(|window, _| window.blur());
        check("after the keyboard was left nowhere", true, &mut cx);
        cx.dispatch_action(CloseTab);
        check("with no file open", false, &mut cx);
        cx.update(|window, _| window.blur());
        check("with no file open and the keyboard left nowhere", false, &mut cx);
    }

    /// A language server that stops says why at length, and the status
    /// bar gave it all the room it asked for: the switches of the panels
    /// went off the window's edge, the file's name with them, and what a
    /// command had to say (that there are no symbols, no other folder) was
    /// never seen.
    #[gpui::test]
    fn a_long_word_from_a_server_leaves_the_status_bar_whole(cx: &mut TestAppContext) {
        let folder = TempProject::new(&[("a.rs", "fn a() {}\n")]);
        let window = open(&folder.root, cx);
        window.update(cx, |workspace, window, cx| workspace.open_path(&folder.path("a.rs"), window, cx)).unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let long = "rust-analyzer has stopped: error: rustup could not choose a version of rust-analyzer to run, \
                    because one wasn't specified explicitly, and no default is configured.";
        // Longer than the window is wide, as the sentence was in the window it was seen in.
        let long = long.repeat(4);
        let long = long.as_str();
        let servers = window.update(&mut cx, |workspace, _, _| workspace.language_servers.clone()).unwrap();
        servers.update(&mut cx, |servers, cx| servers.tell(long, cx));
        window.update(&mut cx, |_, _, cx| cx.notify()).unwrap();
        cx.run_until_parked();
        let width = cx.update(|window, _| window.viewport_size().width);
        let whole = |cx: &mut VisualTestContext| {
            let switches = ["toggle-side-bar", "toggle-problems", "toggle-tests", "toggle-debug", "toggle-terminal", "toggle-ai-panel"];
            let mut right = px(0.);
            for switch in switches {
                let bounds = cx.debug_bounds(switch).unwrap_or_else(|| panic!("{switch} is not drawn"));
                assert!(bounds.left() >= right && bounds.right() <= width, "{switch} is at {bounds:?} in a window {width:?} wide");
                right = bounds.right();
            }
        };
        whole(&mut cx);
        // What the server says is cut to the room left before the switches.
        let said = cx.debug_bounds("server-status").unwrap();
        let problems = cx.debug_bounds("toggle-problems").unwrap();
        assert!(said.size.width > px(100.) && said.right() <= problems.left(), "{said:?} before {problems:?}");

        // What a command has to say is of the moment, and has the bar
        // before the server; it is cut to the bar as well.
        window
            .update(&mut cx, |workspace, _, cx| {
                workspace.error = Some(long.repeat(2).into());
                cx.notify();
            })
            .unwrap();
        cx.run_until_parked();
        whole(&mut cx);
        let error = cx.debug_bounds("status-error").unwrap();
        let problems = cx.debug_bounds("toggle-problems").unwrap();
        assert!(error.size.width > px(100.) && error.right() <= problems.left(), "{error:?} before {problems:?}");
    }

    #[gpui::test]
    fn what_is_picked_to_open_may_be_a_folder_or_files(cx: &mut TestAppContext) {
        let first = TempProject::new(&[("a.rs", "fn a() {}\n")]);
        let second = TempProject::new(&[("src/b.rs", "fn b() {}\n"), ("c.txt", "c\n")]);
        let window = open(&first.root, cx);
        let root = |cx: &mut TestAppContext| window.update(cx, |workspace, _, cx| workspace.project.read(cx).root().map(Path::to_path_buf)).unwrap();
        let choose = |paths: Vec<PathBuf>, cx: &mut TestAppContext| {
            window.update(cx, |workspace, window, cx| workspace.open_chosen(paths, window, cx)).unwrap();
            cx.run_until_parked();
        };

        // Files alone open in tabs, and the folder stays.
        choose(vec![first.path("a.rs")], cx);
        assert_eq!(tabs(window, cx), ["[a.rs]"]);
        assert_eq!(root(cx), Some(first.root.clone()));
        // A folder becomes the open one, and its tabs are its own.
        choose(vec![second.root.clone()], cx);
        assert_eq!(root(cx), Some(second.root.clone()));
        assert!(tabs(window, cx).is_empty(), "{:?}", tabs(window, cx));
        // A folder and files picked together: the folder, then the files in it.
        choose(vec![second.path("c.txt"), first.root.clone(), first.path("a.rs")], cx);
        assert_eq!(root(cx), Some(first.root.clone()));
        assert_eq!(tabs(window, cx), ["c.txt", "[a.rs]"]);
    }

    #[gpui::test]
    fn the_model_is_picked_by_a_click_on_its_name_in_the_chat(cx: &mut TestAppContext) {
        let folder = TempProject::new(&[("a.rs", "")]);
        let window = open(&folder.root, cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, _| window.activate_window());
        let picked = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let taken = picked.clone();
        window
            .update(&mut cx, |workspace, _, cx| {
                workspace.ai_panel.update(cx, |panel, _| {
                    panel.connect_with(|| None);
                    panel.set_model_with(move |model, _| {
                        taken.borrow_mut().push(model.to_string());
                        Ok(())
                    });
                })
            })
            .unwrap();
        let none = gpui::Modifiers::default();
        // Asked of the panel: the window keeps the place of what it drew
        // last, also once it draws it no more.
        let listed = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            window
                .update(cx, |workspace, _, cx| {
                    let panel = workspace.ai_panel.read(cx);
                    panel.is_choosing_model().then(|| panel.models_listed())
                })
                .unwrap()
        };
        let notice = |cx: &mut VisualTestContext| window.update(cx, |workspace, _, cx| workspace.ai_panel.read(cx).last_notice()).unwrap();

        cx.simulate_keystrokes("cmd-l");
        cx.run_until_parked();
        assert_eq!(listed(&mut cx), None);
        // The model's name is under the prompt, as the prompt's own.
        let panel = cx.debug_bounds("ai-panel").unwrap();
        let name = cx.debug_bounds("ai-model-name").expect("the model's name is under the prompt");
        assert!(panel.contains(&name.center()) && name.top() > panel.center().y, "{name:?} in {panel:?}");
        cx.simulate_click(name.center(), none);
        // Every known model is offered, in a list over the prompt, inside
        // the panel.
        let all: Vec<String> = crate::ai::KNOWN_MODELS.iter().map(|name| name.to_string()).collect();
        assert_eq!(listed(&mut cx).as_ref(), Some(&all));
        let list = cx.debug_bounds("ai-models").unwrap();
        assert!(list.left() >= panel.left() && list.right() <= panel.right() && list.bottom() <= name.top(), "{list:?} over {name:?} in {panel:?}");

        // What is typed finds a model by its name or its maker's; the
        // arrows go among those found, and Enter takes one.
        cx.simulate_input("deeps");
        assert_eq!(listed(&mut cx), Some(vec!["deepseek-v4-pro".to_string(), "deepseek-flash".to_string()]));
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        assert_eq!(picked.borrow()[..], ["deepseek-flash"]);
        assert_eq!(listed(&mut cx), None);
        assert_eq!(notice(&mut cx).as_deref(), Some("The model is now deepseek-flash, DeepSeek's."));

        // A click on a row takes that model; the list comes up clear of
        // the last search.
        cx.simulate_click(name.center(), none);
        assert_eq!(listed(&mut cx).as_ref(), Some(&all));
        let row = cx.debug_bounds("ai-model-deepseek-v4-pro").unwrap();
        cx.simulate_click(row.center(), none);
        assert_eq!(picked.borrow().last().map(String::as_str), Some("deepseek-v4-pro"));
        assert_eq!(listed(&mut cx), None);

        // A name that is none of the known can be used as it is typed.
        cx.simulate_click(name.center(), none);
        cx.simulate_input("claude-next-7");
        assert_eq!(listed(&mut cx), Some(vec!["claude-next-7".to_string()]));
        cx.simulate_keystrokes("enter");
        assert_eq!(picked.borrow().last().map(String::as_str), Some("claude-next-7"));

        // Escape puts the list away without taking anything, and so do a
        // second click on the name and a click elsewhere.
        let count = picked.borrow().len();
        for close in ["elsewhere", "name", "escape"] {
            cx.simulate_click(name.center(), none);
            assert!(listed(&mut cx).is_some(), "the list did not come up before {close}");
            match close {
                "escape" => cx.simulate_keystrokes("escape"),
                "name" => cx.simulate_click(name.center(), none),
                _ => cx.simulate_click(point(panel.center().x, panel.top() + px(60.)), none),
            }
            assert_eq!(listed(&mut cx), None, "{close} left the list up");
        }
        assert_eq!(picked.borrow().len(), count);
        // Put away by Escape or by its name, the list leaves the keys where
        // they were: in the key's field, which is up for want of a key, and
        // once that is put away, in the prompt.
        let typed = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            window.update(cx, |workspace, _, cx| workspace.ai_panel.read(cx).prompt_text(cx)).unwrap()
        };
        cx.simulate_input("k");
        assert_eq!(typed(&mut cx), (String::new(), "k".to_string()));
        cx.simulate_keystrokes("escape");
        cx.simulate_click(name.center(), none);
        cx.simulate_keystrokes("escape");
        cx.simulate_input("hello");
        assert_eq!(typed(&mut cx), ("hello".to_string(), String::new()));

        // The name is whole under the prompt and inside the panel at the
        // widths the panel takes, and cut in the narrowest.
        let width_of_name = |width: f32, cx: &mut VisualTestContext| {
            window
                .update(cx, |workspace, _, cx| {
                    workspace.ai_panel_width = px(width);
                    cx.notify();
                })
                .unwrap();
            cx.run_until_parked();
            let (name, panel) = (cx.debug_bounds("ai-model-name").unwrap(), cx.debug_bounds("ai-panel").unwrap());
            assert!(name.left() >= panel.left() && name.right() <= panel.right(), "at {width}: {name:?} leaves {panel:?}");
            name.size.width
        };
        let whole = width_of_name(AI_PANEL_WIDTH, &mut cx);
        assert_eq!(width_of_name(290., &mut cx), whole);
        width_of_name(MIN_PANEL_WIDTH, &mut cx);
    }

    #[gpui::test]
    fn a_file_is_named_in_the_chat_by_typing_part_of_its_name(cx: &mut TestAppContext) {
        let folder = TempProject::new(&[("src/main.rs", ""), ("src/lib.rs", ""), ("README.md", "")]);
        let window = open(&folder.root, cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let prompt = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            window
                .update(cx, |workspace, _, cx| workspace.ai_panel.read(cx).prompt_and_message_count(cx))
                .unwrap()
        };
        let menu = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            window
                .update(cx, |workspace, _, cx| {
                    let menu = workspace.ai_panel.read(cx).mention_menu(cx)?;
                    Some((menu.rows.iter().map(|(label, _)| label.to_string()).collect::<Vec<_>>(), menu.selected))
                })
                .unwrap()
        };

        cx.simulate_keystrokes("cmd-l");
        cx.simulate_input("Compare @");
        assert_eq!(menu(&mut cx), Some((vec!["README.md".to_string(), "lib.rs".into(), "main.rs".into()], 0)));
        // Enter takes the file the menu is on instead of sending the message.
        cx.simulate_keystrokes("down enter");
        assert_eq!(prompt(&mut cx), ("Compare @src/lib.rs ".to_string(), 0));
        assert_eq!(menu(&mut cx), None);
        // Letters narrow the list as they are typed and taken back; Tab takes too.
        cx.simulate_input("with @mai");
        assert_eq!(menu(&mut cx), Some((vec!["main.rs".to_string()], 0)));
        cx.simulate_keystrokes("backspace backspace");
        assert_eq!(menu(&mut cx), Some((vec!["README.md".to_string(), "main.rs".into()], 0)));
        cx.simulate_keystrokes("down tab");
        assert_eq!(prompt(&mut cx), ("Compare @src/lib.rs with @src/main.rs ".to_string(), 0));
        // Escape shuts the menu and leaves what was typed.
        cx.simulate_input("@");
        assert!(menu(&mut cx).is_some());
        cx.simulate_keystrokes("escape");
        assert_eq!(menu(&mut cx), None);
        assert_eq!(prompt(&mut cx), ("Compare @src/lib.rs with @src/main.rs @".to_string(), 0));
        // Each file named is listed under the messages, and a click there
        // takes its name out of the prompt.
        assert!(cx.debug_bounds("mention-src/main.rs").is_some());
        let on_lib = cx.debug_bounds("mention-src/lib.rs").unwrap().center();
        cx.simulate_click(on_lib, gpui::Modifiers::default());
        assert_eq!(prompt(&mut cx), ("Compare with @src/main.rs @".to_string(), 0));
    }

    #[test]
    fn a_menu_goes_over_its_line_where_there_is_no_room_under_it() {
        let window = size(px(1000.), px(700.));
        let menu = size(px(420.), px(178.));
        // Room under the line: the menu hangs there.
        assert_eq!(menu_origin(point(px(300.), px(200.)), px(18.), menu, window), point(px(300.), px(200.)));
        // At the bottom of the window it sits on top of the line instead,
        // and it is kept inside the right edge.
        assert_eq!(menu_origin(point(px(800.), px(660.)), px(18.), menu, window), point(px(572.), px(464.)));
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

    #[gpui::test]
    fn the_graph_shows_the_branches_and_a_branch_is_rebased_from_it(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let folder = TempProject::new(&[("a.txt", "one\n"), ("b.txt", "b\n")]);
        crate::git::testing::init_repo(&folder);
        crate::git::testing::set_author(&folder);
        let git = |args: &[&str]| {
            let done = std::process::Command::new("git").arg("-C").arg(&folder.root).args(args).output().unwrap();
            assert!(done.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&done.stderr));
            String::from_utf8(done.stdout).unwrap()
        };
        // Commits a second apart, for the graph to have them in an order.
        let commit_at = |message: &str, second: u32| {
            let date = format!("2030-01-01T00:00:{second:02}");
            let done = std::process::Command::new("git")
                .arg("-C")
                .arg(&folder.root)
                .args(["commit", "-q", "-am", message])
                .env("GIT_AUTHOR_DATE", &date)
                .env("GIT_COMMITTER_DATE", &date)
                .output()
                .unwrap();
            assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stderr));
        };
        // feature changes b and then a; trunk changes a as well.
        git(&["switch", "-q", "-c", "feature"]);
        folder.write("b.txt", "b on feature\n");
        commit_at("Feature b", 1);
        folder.write("a.txt", "feature\n");
        commit_at("Feature a", 2);
        git(&["switch", "-q", "trunk"]);
        folder.write("a.txt", "trunk\n");
        commit_at("Trunk a", 3);
        git(&["switch", "-q", "feature"]);

        let window = open(&folder.root, cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let graph = |cx: &mut VisualTestContext, said: &dyn Fn(&[String], Option<&str>) -> bool| {
            for _ in 0..500 {
                cx.run_until_parked();
                let seen = window.update(cx, |workspace, _, cx| workspace.graph_view.as_ref().map(|graph| (graph.read(cx).lines(), graph.read(cx).note()))).unwrap();
                if let Some((lines, note)) = seen
                    && said(&lines, note.as_deref())
                {
                    return (lines, note);
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let seen = window.update(cx, |workspace, _, cx| workspace.graph_view.as_ref().map(|graph| (graph.read(cx).lines(), graph.read(cx).note()))).unwrap();
            panic!("the graph never showed what was waited for: {seen:?}");
        };

        // Two branches from the first commit: two lanes, the folder's own
        // commit chosen.
        cx.dispatch_action(ShowGraph);
        let (lines, _) = graph(&mut cx, &|lines, _| lines.len() == 4);
        assert_eq!(lines, ["  ● [trunk] Trunk a", "› │● [feature] Feature a", "  │● Feature b", "  ● first"]);

        // The branch the folder is on is not rebased onto itself.
        cx.simulate_keystrokes("r");
        let (_, note) = graph(&mut cx, &|_, note| note.is_some());
        assert!(note.unwrap().starts_with("That is the branch the folder is on"));

        // Onto trunk: it stops at the conflict in a.txt, which the changes
        // panel shows, and the side bar is the changes.
        cx.simulate_keystrokes("up r");
        let (lines, note) = graph(&mut cx, &|_, note| note.is_some_and(|note| note.starts_with("The rebase stopped")));
        assert_eq!(note.as_deref(), Some("The rebase stopped at a conflict in 1 file. Resolve them and Continue rebase, or Give up rebase."));
        assert!(lines.iter().any(|line| line.contains("Feature b") && line.contains("[HEAD]")), "{lines:?}");
        let panel = window.update(&mut cx, |workspace, _, cx| workspace.changes_panel.read(cx).lines(cx)).unwrap();
        assert_eq!(panel[..2], ["feature  ·  rebasing, 1 file with conflicts  ·  1 changed file", "Continue rebase"]);

        // Enter on a commit offers its files; Escape goes back to the graph.
        // Meanwhile the branch is still where it was, and HEAD is on the
        // commits put on so far.
        cx.simulate_keystrokes("escape");
        cx.dispatch_action(ShowGraph);
        let (lines, _) = graph(&mut cx, &|lines, _| lines.len() == 5);
        assert_eq!(lines, ["  ● [feature] Feature a", "  ● Feature b", "› │● [HEAD] Feature b", "  │● [trunk] Trunk a", "  ● first"]);
        cx.simulate_keystrokes("enter");
        wait_until(&mut cx, |cx| window.update(cx, |workspace, _, _| workspace.picker.is_some() || workspace.diff.is_some()).unwrap());
        cx.simulate_keystrokes("escape");

        // Resolved and saved, it is continued to the end.
        window.update(&mut cx, |workspace, window, cx| workspace.open_path(&folder.path("a.txt"), window, cx)).unwrap();
        assert!(window.update(&mut cx, |workspace, _, _| workspace.graph_view.is_none()).unwrap());
        cx.dispatch_action(NextConflict);
        cx.dispatch_action(TakeBoth);
        cx.simulate_keystrokes("cmd-s");
        cx.dispatch_action(ContinueRebase);
        for _ in 0..500 {
            cx.run_until_parked();
            if window.update(&mut cx, |workspace, _, cx| workspace.project.read(cx).git_rebasing().is_none() && !workspace.changes_panel.read(cx).is_busy()).unwrap() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(git(&["log", "--format=%s"]), "Feature a\nFeature b\nTrunk a\nfirst\n");
        assert_eq!(folder.read("a.txt"), "trunk\nfeature\n");

        // The graph is one line now.
        cx.dispatch_action(ShowGraph);
        let (lines, _) = graph(&mut cx, &|lines, _| lines.len() == 4);
        assert_eq!(lines, ["› ● [feature] Feature a", "  ● Feature b", "  ● [trunk] Trunk a", "  ● first"]);
        // The same action puts it away.
        cx.dispatch_action(ShowGraph);
        assert!(window.update(&mut cx, |workspace, _, _| workspace.graph_view.is_none()).unwrap());
    }

    #[gpui::test]
    fn commits_are_tidied_in_an_interactive_rebase_planned_from_the_graph(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let folder = TempProject::new(&[("a.txt", "one\n")]);
        crate::git::testing::init_repo(&folder);
        crate::git::testing::set_author(&folder);
        let git = |args: &[&str]| {
            let done = std::process::Command::new("git").arg("-C").arg(&folder.root).args(args).output().unwrap();
            assert!(done.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&done.stderr));
            String::from_utf8(done.stdout).unwrap()
        };
        for (second, (file, message)) in [("b.txt", "Add b"), ("c.txt", "Add c"), ("d.txt", "Fix b")].into_iter().enumerate() {
            folder.write(file, &format!("{message}\n"));
            git(&["add", "-A"]);
            let date = format!("2030-01-01T00:00:{:02}", second + 1);
            let done = std::process::Command::new("git")
                .arg("-C")
                .arg(&folder.root)
                .args(["commit", "-q", "-m", message])
                .env("GIT_AUTHOR_DATE", &date)
                .env("GIT_COMMITTER_DATE", &date)
                .output()
                .unwrap();
            assert!(done.status.success());
        }

        let window = open(&folder.root, cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let wait_for = |cx: &mut VisualTestContext, done: &dyn Fn(&Workspace, &App) -> bool| {
            for _ in 0..500 {
                cx.run_until_parked();
                if window.update(cx, |workspace, _, cx| done(workspace, cx)).unwrap() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("never came to pass");
        };
        let plan = |cx: &mut VisualTestContext| {
            window.update(cx, |workspace, _, cx| workspace.rebase_plan.as_ref().map(|plan| (plan.read(cx).lines(), plan.read(cx).note()))).unwrap()
        };
        cx.dispatch_action(ShowGraph);
        wait_for(&mut cx, &|workspace, cx| workspace.graph_view.as_ref().is_some_and(|graph| graph.read(cx).lines().len() == 4));

        // On the folder's own commit there is nothing after it to tidy.
        cx.simulate_keystrokes("i");
        wait_for(&mut cx, &|workspace, cx| workspace.graph_view.as_ref().is_some_and(|graph| graph.read(cx).note().is_some()));
        let note = window.update(&mut cx, |workspace, _, cx| workspace.graph_view.as_ref().unwrap().read(cx).note()).unwrap();
        assert_eq!(note.as_deref(), Some("No commit of this branch comes after that one."));

        // From the first commit: the three after it, oldest first. The
        // command puts the graph up again, saying how.
        cx.dispatch_action(InteractiveRebase);
        wait_for(&mut cx, &|workspace, cx| workspace.graph_view.as_ref().is_some_and(|graph| graph.read(cx).note().is_some_and(|note| note.starts_with("Choose the commit"))));
        cx.simulate_keystrokes("end i");
        wait_for(&mut cx, &|workspace, _| workspace.rebase_plan.is_some());
        let (lines, _) = plan(&mut cx).unwrap();
        assert_eq!(lines.iter().map(|line| line.split(' ').filter(|word| word.len() != 7).collect::<Vec<_>>().join(" ")).collect::<Vec<_>>(), ["› pick Add b", "  pick Add c", "  pick Fix b"]);

        // A fixup with nothing above it is refused.
        cx.simulate_keystrokes("f enter");
        assert_eq!(plan(&mut cx).unwrap().1.as_deref(), Some("The first commit kept cannot be a fixup: there is no commit before it to join."));
        // "Fix b" moved up under "Add b" and folded into it; "Add b" said better.
        cx.simulate_keystrokes("p end alt-up f up r");
        let editor = window.update(&mut cx, |workspace, _, cx| workspace.rebase_plan.as_ref().unwrap().read(cx).message_editor()).unwrap().expect("no message to rewrite");
        assert_eq!(editor.read_with(&cx, |editor, _| editor.text()), "Add b");
        cx.simulate_input("Add the b file");
        cx.simulate_keystrokes("shift-enter shift-enter");
        cx.simulate_input("With a body.");
        cx.simulate_keystrokes("enter");
        let words = |cx: &mut VisualTestContext| plan(cx).unwrap().0.iter().map(|line| line.split(' ').filter(|word| word.len() != 7).collect::<Vec<_>>().join(" ")).collect::<Vec<_>>();
        assert_eq!(words(&mut cx), ["› reword Add the b file", "  fixup Fix b", "  pick Add c"]);
        // Typing in the message moved nothing in the list.
        cx.simulate_keystrokes("enter");
        wait_for(&mut cx, &|workspace, _| workspace.rebase_plan.is_none());
        assert_eq!(git(&["log", "--format=%B%x1e"]).split('\u{1e}').map(str::trim).filter(|m| !m.is_empty()).collect::<Vec<_>>(), ["Add c", "Add the b file\n\nWith a body.", "first"]);
        assert!(folder.path("d.txt").exists());
        // The graph comes back with what came of it.
        wait_for(&mut cx, &|workspace, cx| workspace.graph_view.as_ref().is_some_and(|graph| graph.read(cx).lines().len() == 3));
        let note = window.update(&mut cx, |workspace, _, cx| workspace.graph_view.as_ref().unwrap().read(cx).note()).unwrap();
        assert_eq!(note.as_deref(), Some("Successfully rebased and updated refs/heads/trunk."));

        // Escape goes from a plan back to the graph.
        cx.simulate_keystrokes("end i");
        wait_for(&mut cx, &|workspace, _| workspace.rebase_plan.is_some());
        cx.simulate_keystrokes("escape");
        assert!(window.update(&mut cx, |workspace, _, _| workspace.rebase_plan.is_none() && workspace.graph_view.is_some()).unwrap());
        cx.simulate_keystrokes("escape");
        assert!(window.update(&mut cx, |workspace, _, _| workspace.graph_view.is_none()).unwrap());
    }

    /// Lets the app run until `done` holds. Requests to the model go through
    /// a real socket, so the test executor alone cannot wait for them.
    #[track_caller]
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
                snippet: None,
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
    fn saving_the_keys_file_gives_commands_other_keys(cx: &mut TestAppContext) {
        let state = TempProject::new(&[]);
        let folder = TempProject::new(&[("a.rs", "one\ntwo\n")]);
        cx.update(|cx| cx.set_global(SettingsFile(state.path("settings.json"))));
        let window = open(&folder.path("a.rs"), cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let error = |cx: &mut VisualTestContext| window.update(cx, |workspace, _, _| workspace.error.clone()).unwrap().map(|error| error.to_string());
        let write = |text: &str, cx: &mut VisualTestContext| {
            window
                .update(cx, |workspace, _, cx| {
                    workspace.active_editor(cx).unwrap().update(cx, |editor, cx| {
                        let all = 0..editor.text().len();
                        editor.replace(all, text, cx);
                    })
                })
                .unwrap();
            cx.simulate_keystrokes("cmd-s");
            cx.run_until_parked();
        };

        // The file is written out the first time it is asked for, with a
        // word on how it is filled in and no keys in it.
        cx.dispatch_action(OpenKeys);
        assert_eq!(tabs(window, &mut cx), ["a.rs", "[keys.json]"]);
        assert_eq!(file_text(window, &mut cx), crate::keys::STARTER);
        assert_eq!(std::fs::read_to_string(state.path("keys.json")).unwrap(), crate::keys::STARTER);

        // Saving it applies what can be understood, and says what cannot.
        write("[{\"command\": \"Duplicate Line\", \"keys\": \"cmd-alt-d\"}, {\"command\": \"Fly\", \"keys\": \"f1\"}]\n", &mut cx);
        assert_eq!(error(&mut cx).as_deref(), Some("Some keys were not applied: entry 2: there is no command called \"Fly\""));
        cx.simulate_keystrokes("ctrl-tab");
        assert_eq!(tabs(window, &mut cx), ["[a.rs]", "keys.json"]);
        cx.simulate_keystrokes("cmd-alt-d");
        assert_eq!(file_text(window, &mut cx), "one\none\ntwo\n");
        // The keys the command came with are no longer its.
        cx.simulate_keystrokes("alt-shift-down");
        assert_eq!(file_text(window, &mut cx), "one\none\ntwo\n");
        cx.update(|_, cx| {
            let commands = palette::commands();
            assert_eq!(commands.iter().find(|command| command.name == "Duplicate Line").unwrap().keys(cx), "⌥⌘D");
        });

        // An empty file gives every command its own keys back.
        cx.simulate_keystrokes("ctrl-tab");
        write("[]\n", &mut cx);
        assert_eq!(error(&mut cx), None);
        cx.simulate_keystrokes("ctrl-tab");
        cx.simulate_keystrokes("cmd-alt-d");
        assert_eq!(file_text(window, &mut cx), "one\none\ntwo\n");
        cx.simulate_keystrokes("alt-shift-down");
        assert_eq!(file_text(window, &mut cx), "one\none\none\ntwo\n");
    }

    #[gpui::test]
    fn saving_the_snippets_file_puts_them_in_force(cx: &mut TestAppContext) {
        let state = TempProject::new(&[]);
        let folder = TempProject::new(&[("a.rs", "fn main() {\n    \n}\n")]);
        cx.update(|cx| cx.set_global(SettingsFile(state.path("settings.json"))));
        let window = open(&folder.path("a.rs"), cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let error = |cx: &mut VisualTestContext| window.update(cx, |workspace, _, _| workspace.error.clone()).unwrap().map(|error| error.to_string());
        let write = |text: &str, cx: &mut VisualTestContext| {
            window
                .update(cx, |workspace, _, cx| {
                    workspace.active_editor(cx).unwrap().update(cx, |editor, cx| {
                        let all = 0..editor.text().len();
                        editor.replace(all, text, cx);
                    })
                })
                .unwrap();
            cx.simulate_keystrokes("cmd-s");
            cx.run_until_parked();
        };

        cx.dispatch_action(OpenSnippets);
        assert_eq!(tabs(window, &mut cx), ["a.rs", "[snippets.json]"]);
        assert_eq!(file_text(window, &mut cx), crate::snippets::STARTER);

        write("{\"Print\": {\"scope\": \"rust\", \"prefix\": \"dbg\", \"body\": \"dbg!(&$1);\"},\n \"Odd\": {\"body\": \"x\"}}\n", &mut cx);
        assert_eq!(error(&mut cx).as_deref(), Some("Some snippets were not taken: \"Odd\" has no \"prefix\""));
        cx.simulate_keystrokes("ctrl-tab");
        cx.simulate_keystrokes("down cmd-right");
        cx.simulate_input("dbg");
        cx.simulate_keystrokes("tab");
        cx.simulate_input("total");
        assert_eq!(file_text(window, &mut cx), "fn main() {\n    dbg!(&total);\n}\n");
    }

    #[gpui::test]
    fn the_settings_lie_over_the_text_and_take_its_clicks(cx: &mut TestAppContext) {
        let state = TempProject::new(&[]);
        let text = "a long line of text, long enough to lie under every row of the settings\n".repeat(60);
        let folder = TempProject::new(&[("a.rs", text.as_str())]);
        cx.update(|cx| cx.set_global(SettingsFile(state.path("settings.json"))));
        let window = open(&folder.path("a.rs"), cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let wrap = |cx: &mut VisualTestContext| cx.update(|_, cx| Settings::get(cx).soft_wrap);
        let cursor = |cx: &mut VisualTestContext| window.update(cx, |workspace, _, cx| workspace.active_editor(cx).unwrap().read(cx).cursor()).unwrap();
        assert_eq!((cursor(&mut cx), wrap(&mut cx)), (0, false));

        cx.simulate_keystrokes("cmd-,");
        cx.run_until_parked();
        // A click on a row changes its setting, and the text that lies
        // under the row does not get the click: what is drawn later lies
        // over what was drawn before it and takes the mouse from it, so a
        // click that reached the text would say the text is on top.
        let row = cx.debug_bounds("setting-3").expect("the settings are drawn");
        cx.simulate_click(row.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        assert!(wrap(&mut cx), "the click did not reach the row");
        assert_eq!(cursor(&mut cx), 0, "the text under the settings took the click");
        // They take the whole window, not the place of the text alone.
        let (settings, size) = (cx.debug_bounds("settings").unwrap(), cx.update(|window, _| window.viewport_size()));
        assert_eq!((settings.origin, settings.size), (point(px(0.), px(0.)), size));
        // The rows keep to a column in the middle, however wide the window.
        let rows = cx.debug_bounds("settings-column").unwrap();
        assert!(rows.size.width <= px(760.) && rows.size.width >= px(400.), "{:?}", rows.size.width);
        let (left, right) = (rows.left() - settings.left(), settings.right() - rows.right());
        assert!((left - right).abs() <= px(1.), "the column is {left:?} from the left and {right:?} from the right");
    }

    #[gpui::test]
    fn settings_are_changed_on_their_screen_from_the_keyboard(cx: &mut TestAppContext) {
        let state = TempProject::new(&[]);
        let folder = TempProject::new(&[("a.rs", "fn a() {}\n")]);
        cx.update(|cx| cx.set_global(SettingsFile(state.path("settings.json"))));
        let window = open(&folder.path("a.rs"), cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let lines = |cx: &mut VisualTestContext| window.update(cx, |workspace, _, cx| workspace.settings_view.as_ref().map(|view| view.read(cx).lines(cx))).unwrap();
        let saved = || serde_json::from_str::<serde_json::Value>(&state.read("settings.json")).unwrap();

        cx.simulate_keystrokes("cmd-,");
        let shown = lines(&mut cx).unwrap();
        assert_eq!(shown[..4], ["> Theme: dark", "Font: Menlo", "Text size: 13", "Wrap long lines: Off"]);
        // Enter turns a switch, and the file says so at once.
        cx.simulate_keystrokes("down down down enter");
        assert_eq!(lines(&mut cx).unwrap()[3], "> Wrap long lines: On");
        assert!(cx.update(|_, cx| Settings::get(cx).soft_wrap));
        assert_eq!(saved()["soft_wrap"], true);
        // A number goes a step at a time, and a choice goes round.
        cx.simulate_keystrokes("up right right left");
        assert_eq!(lines(&mut cx).unwrap()[2], "> Text size: 14");
        cx.simulate_keystrokes("up up left");
        assert_eq!(lines(&mut cx).unwrap()[0], "> Theme: auto");
        assert_eq!(saved()["theme"], "auto");

        // One that is typed is asked for, and what the file would refuse is refused.
        let fetch_row = |cx: &mut VisualTestContext| lines(cx).unwrap().iter().position(|line| line.contains("Ask git what is new every")).unwrap();
        let row = fetch_row(&mut cx);
        for _ in 0..row {
            cx.simulate_keystrokes("down");
        }
        cx.simulate_keystrokes("enter");
        assert!(window.update(&mut cx, |workspace, _, _| workspace.picker.is_some()).unwrap());
        cx.simulate_keystrokes("cmd-a");
        cx.simulate_input("5000");
        cx.simulate_keystrokes("enter");
        let shown = lines(&mut cx).unwrap();
        assert_eq!(shown.last().map(String::as_str), Some("! \"git_fetch_minutes\" must be a whole number from 0 (never) to 1440"));
        assert_eq!(cx.update(|_, cx| Settings::get(cx).git_fetch_minutes), 5);
        // The keys are back on the screen to try again.
        cx.simulate_keystrokes("enter");
        cx.simulate_keystrokes("cmd-a");
        cx.simulate_input("15");
        cx.simulate_keystrokes("enter");
        let shown = lines(&mut cx).unwrap();
        assert_eq!(shown[row], "> Ask git what is new every: 15");
        assert!(!shown.last().unwrap().starts_with('!'));
        assert_eq!(saved()["git_fetch_minutes"], 15);
        // What the file has that the screen does not show stays in it.
        let mut with_more = saved();
        with_more["keymap"] = serde_json::json!("mine");
        std::fs::write(state.path("settings.json"), with_more.to_string()).unwrap();
        for _ in 0..row {
            cx.simulate_keystrokes("up");
        }
        cx.simulate_keystrokes("right");
        assert_eq!((saved()["theme"].as_str(), saved()["keymap"].as_str()), (Some("dark"), Some("mine")));

        // Escape puts the screen away and gives the keys back to the file.
        cx.simulate_keystrokes("escape");
        assert!(lines(&mut cx).is_none());
        cx.simulate_input("x");
        assert_eq!(file_text(window, &mut cx), "xfn a() {}\n");
    }

    #[gpui::test]
    fn the_empty_window_says_what_there_is_to_do(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::keys::bind_usual(cx);
            let tips = start_tips(false, cx);
            assert_eq!(tips[0], ("Open Folder", "⇧⌘O".to_string()));
            assert_eq!(tips.last().map(|(what, keys)| (*what, keys.as_str())), Some(("Every command, by name", "⇧⌘P")));
            assert!(start_tips(true, cx).iter().any(|(what, _)| *what == "Go to File"));
            assert!(start_tips(true, cx).iter().all(|(_, keys)| !keys.is_empty()), "{:?}", start_tips(true, cx));
        });
    }

    #[gpui::test]
    fn saving_the_settings_file_applies_it(cx: &mut TestAppContext) {
        let state = TempProject::new(&[]);
        let folder = TempProject::new(&[("a.rs", "fn a() {}\n")]);
        cx.update(|cx| cx.set_global(SettingsFile(state.path("settings.json"))));
        let window = open(&folder.path("a.rs"), cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);

        // The file is written out with the defaults the first time it is opened.
        cx.dispatch_action(OpenSettingsFile);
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
    fn changes_are_compared_and_discarded_and_branches_are_switched(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let folder = TempProject::new(&[("a.rs", "one\ntwo\nthree\n"), ("b.rs", "b\n")]);
        crate::git::testing::init_repo(&folder);
        crate::git::testing::set_author(&folder);
        folder.write("a.rs", "one\nTWO\nthree\n");
        folder.write("c.rs", "new\n");
        let window = open(&folder.root, cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        // Tests remove for good instead of filling the Trash, and note
        // what they were asked to remove.
        let trashed = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let noted = trashed.clone();
        window
            .update(&mut cx, |workspace, _, _| {
                workspace.trash = Box::new(move |path| {
                    noted.lock().unwrap().push(path.to_path_buf());
                    std::fs::remove_file(path).map_err(|cause| cause.to_string())
                });
            })
            .unwrap();
        let panel = |cx: &mut VisualTestContext| window.update(cx, |workspace, _, cx| workspace.changes_panel.read(cx).lines(cx)).unwrap();
        let settled = |cx: &mut VisualTestContext, heading: &str| {
            for _ in 0..500 {
                cx.run_until_parked();
                if window.update(cx, |workspace, _, cx| !workspace.changes_panel.read(cx).is_busy()).unwrap() && panel(cx)[0] == heading {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("the panel never said {heading:?}: {:?}", panel(cx));
        };
        let diff = |cx: &mut VisualTestContext| {
            wait_until(cx, |cx| window.update(cx, |workspace, _, cx| workspace.diff.as_ref().is_some_and(|diff| diff.read(cx).is_ready())).unwrap());
            window.update(cx, |workspace, _, cx| workspace.diff.as_ref().unwrap().read(cx).lines()).unwrap()
        };
        let has_diff = |cx: &mut VisualTestContext| window.update(cx, |workspace, _, _| workspace.diff.is_some()).unwrap();
        let click = |selector: &'static str, cx: &mut VisualTestContext| {
            let at = cx.debug_bounds(selector).unwrap_or_else(|| panic!("nothing called {selector} is on show")).center();
            cx.simulate_click(at, gpui::Modifiers::default());
            cx.run_until_parked();
        };

        cx.simulate_keystrokes("ctrl-shift-g");
        settled(&mut cx, "trunk  ·  2 changed files");
        assert_eq!(panel(&mut cx)[2..], ["[x] Modified a.rs", "[x] Added c.rs"]);

        // A click on a changed file sets what it was against what it is.
        click("change-0", &mut cx);
        assert_eq!(diff(&mut cx), ["a.rs  ·  1 change since the last commit", "1 one = 1 one", "[x] 2 two | 2 TWO", "3 three = 3 three"]);
        assert!(cx.debug_bounds("diff").is_some());
        assert_eq!(tabs(window, &mut cx), Vec::<String>::new());
        cx.simulate_keystrokes("escape");
        assert!(!has_diff(&mut cx));
        // Of a file that is new, all of it is new.
        click("change-1", &mut cx);
        assert_eq!(diff(&mut cx), ["c.rs  ·  1 change since the last commit", "[x]  | 1 new"]);
        click("diff-close", &mut cx);
        assert!(!has_diff(&mut cx));

        // Of a file in a tab it is the text in the tab that is compared,
        // and Enter goes to the file, at the first line that differs.
        window
            .update(&mut cx, |workspace, window, cx| {
                workspace.open_path(&folder.path("a.rs"), window, cx);
                workspace.active_editor(cx).unwrap().update(cx, |editor, cx| editor.go_to(3, 1, cx));
            })
            .unwrap();
        cx.simulate_input("y");
        cx.dispatch_action(ShowFileChanges);
        assert_eq!(diff(&mut cx), ["a.rs  ·  1 change since the last commit", "1 one = 1 one", "2 two | 2 TWO", "3 three | 3 ythree"]);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(!has_diff(&mut cx));
        cx.simulate_input("z");
        assert_eq!(file_text(window, &mut cx), "one\nzTWO\nythree\n");
        assert_eq!(tabs(window, &mut cx), ["[a.rs*]"]);
        // The same command puts the comparison away again.
        cx.dispatch_action(ShowFileChanges);
        assert!(has_diff(&mut cx));
        cx.dispatch_action(ShowFileChanges);
        assert!(!has_diff(&mut cx));

        // Discarding asks first; then the file is what the last commit
        // has, on disk and in its tab, unsaved typing and all.
        click("discard-0", &mut cx);
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        assert_eq!(folder.read("a.rs"), "one\nTWO\nthree\n");
        assert_eq!(tabs(window, &mut cx), ["[a.rs*]"]);
        click("discard-0", &mut cx);
        cx.simulate_prompt_answer("Discard Changes");
        settled(&mut cx, "trunk  ·  1 changed file");
        assert_eq!(panel(&mut cx)[2..], ["Discarded the changes to a.rs.", "[x] Added c.rs"]);
        assert_eq!(folder.read("a.rs"), "one\ntwo\nthree\n");
        assert_eq!(file_text(window, &mut cx), "one\ntwo\nthree\n");
        assert_eq!(tabs(window, &mut cx), ["[a.rs]"]);
        // A new file has nothing to go back to: it goes to the Trash.
        assert!(trashed.lock().unwrap().is_empty());
        click("discard-0", &mut cx);
        cx.simulate_prompt_answer("Move to Trash");
        settled(&mut cx, "trunk  ·  nothing to commit");
        assert_eq!(panel(&mut cx)[2..], ["Moved c.rs to the Trash."]);
        assert_eq!(*trashed.lock().unwrap(), [folder.path("c.rs")]);
        assert!(!folder.path("c.rs").exists());

        // A click on the branch offers the branches; the first row starts
        // a new one.
        let picking = |cx: &mut VisualTestContext| {
            wait_until(cx, |cx| window.update(cx, |workspace, _, _| workspace.picker.is_some() && matches!(workspace.choosing, Some(Choosing::Branch(_)))).unwrap());
        };
        click("branch", &mut cx);
        picking(&mut cx);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.simulate_input("feature");
        cx.simulate_keystrokes("enter");
        settled(&mut cx, "feature  ·  nothing to commit");
        assert_eq!(panel(&mut cx)[2..], ["Started feature and switched to it."]);
        cx.dispatch_action(SwitchBranch);
        picking(&mut cx);
        cx.simulate_input("trunk");
        cx.simulate_keystrokes("enter");
        settled(&mut cx, "trunk  ·  nothing to commit");
        assert_eq!(panel(&mut cx)[2..], ["Now on trunk."]);

        // Sending commits where there is nowhere to send them says so.
        cx.dispatch_action(GitPush);
        wait_until(&mut cx, |cx| panel(cx).get(2).is_some_and(|said| said.contains("no other side")));
    }

    #[gpui::test]
    fn problems_are_listed_in_the_side_bar_and_gone_to(cx: &mut TestAppContext) {
        use crate::editor::Severity;
        let folder = TempProject::new(&[("src/main.rs", "fn main() {\n    wrong();\n}\n"), ("src/lib.rs", "use nothing;\n")]);
        let window = open(&folder.root, cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        window
            .update(&mut cx, |workspace, window, cx| {
                workspace.open_path(&folder.path("src/lib.rs"), window, cx);
                workspace.language_servers.update(cx, |servers, cx| {
                    servers.set_problems(&folder.path("src/main.rs"), &[(2, 5, Severity::Error, "cannot find function `wrong`")], cx);
                    servers.set_problems(&folder.path("src/lib.rs"), &[(1, 5, Severity::Warning, "unused import")], cx);
                });
            })
            .unwrap();
        cx.run_until_parked();
        let shown = |cx: &mut VisualTestContext| window.update(cx, |workspace, _, _| workspace.side_bar == SideBar::Problems && workspace.side_bar_visible).unwrap();
        let in_panel = |cx: &mut VisualTestContext| window.update(cx, |workspace, window, cx| workspace.problems_panel.focus_handle(cx).is_focused(window)).unwrap();
        let listed = |cx: &mut VisualTestContext| window.update(cx, |workspace, _, cx| workspace.problems_panel.read(cx).lines()).unwrap();

        // Cmd-Shift-M shows them with the keyboard in the list; again, and
        // the keyboard is back in the file.
        cx.simulate_keystrokes("cmd-shift-m");
        assert!(shown(&mut cx) && in_panel(&mut cx));
        assert_eq!(
            listed(&mut cx),
            ["1 error, 1 warning in 2 files", "src/lib.rs  ⚠ 1", "  ⚠ 1: unused import", "src/main.rs  ✕ 1", "  ✕ 2: cannot find function `wrong`"]
        );
        cx.simulate_keystrokes("cmd-shift-m");
        assert!(shown(&mut cx) && !in_panel(&mut cx));
        cx.simulate_keystrokes("cmd-shift-m");

        // The arrows walk the list and Enter goes to the problem, in a
        // file that was not open as well.
        cx.simulate_keystrokes("down down down enter");
        cx.run_until_parked();
        assert_eq!(tabs(window, &mut cx), ["lib.rs", "[main.rs]"]);
        assert_eq!(selection(window, &mut cx), 16..16);
        assert!(!in_panel(&mut cx));
        cx.simulate_input("x");
        assert_eq!(file_text(window, &mut cx), "fn main() {\n    xwrong();\n}\n");
        // A click does the same.
        let on_problem = cx.debug_bounds("problem-1").expect("the problems are not on show").center();
        cx.simulate_click(on_problem, gpui::Modifiers::default());
        cx.run_until_parked();
        assert_eq!(tabs(window, &mut cx), ["[lib.rs]", "main.rs*"]);
        assert_eq!(selection(window, &mut cx), 4..4);

        // The switch in the status bar puts the list away and brings it
        // back, and Escape in the list gives the keyboard to the file.
        let on_switch = cx.debug_bounds("toggle-problems").expect("no switch for the problems").center();
        cx.simulate_click(on_switch, gpui::Modifiers::default());
        assert!(!shown(&mut cx));
        cx.simulate_click(on_switch, gpui::Modifiers::default());
        assert!(shown(&mut cx) && in_panel(&mut cx));
        cx.simulate_keystrokes("escape");
        assert!(shown(&mut cx) && !in_panel(&mut cx));
    }

    /// The tests are real: a small Cargo project with no dependencies,
    /// built and tested by cargo, which takes about a second.
    #[gpui::test]
    fn the_tests_are_run_on_what_is_on_screen_and_their_failures_gone_to(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let library = "pub fn half(value: i32) -> i32 {\n    value / 3\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn half_of_four() {\n        assert_eq!(super::half(4), 2);\n    }\n}\n";
        let folder = TempProject::new(&[
            ("Cargo.toml", "[package]\nname = \"halves\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
            (".gitignore", "target/\n"),
            ("src/lib.rs", library),
        ]);
        let window = open(&folder.root, cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        window.update(&mut cx, |workspace, window, cx| workspace.open_path(&folder.path("src/lib.rs"), window, cx)).unwrap();
        cx.run_until_parked();
        // A line typed and not saved: the failure is a line further down
        // only if the tests see it.
        cx.simulate_input("// halves\n");
        assert_eq!(tabs(window, &mut cx), ["[lib.rs*]"]);

        cx.simulate_keystrokes("cmd-shift-t");
        let panel = |cx: &mut VisualTestContext| window.update(cx, |workspace, _, cx| workspace.tests_panel.read(cx).lines()).unwrap();
        let shown = window.update(&mut cx, |workspace, _, _| workspace.side_bar == SideBar::Tests && workspace.side_bar_visible).unwrap();
        assert!(shown);
        assert_eq!(tabs(window, &mut cx), ["[lib.rs]"]);
        let started = std::time::Instant::now();
        while window.update(&mut cx, |workspace, _, cx| workspace.tests_panel.read(cx).is_running()).unwrap() {
            assert!(started.elapsed() < std::time::Duration::from_secs(120), "the tests never finished");
            cx.run_until_parked();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let lines = panel(&mut cx);
        assert!(lines[0].starts_with("1 of 1 tests failed"), "{lines:?}");
        assert_eq!(lines[1], "✕ tests::half_of_four  src/lib.rs:10");
        let switch = window.update(&mut cx, |workspace, _, cx| workspace.tests_panel.read(cx).label()).unwrap();
        assert_eq!(switch, "Tests ✕ 1");

        // Typing went on in the file meanwhile; a click on the failure
        // goes to its line.
        cx.simulate_input("x");
        assert!(file_text(window, &mut cx).starts_with("// halves\nx"));
        let on_failure = cx.debug_bounds("test-0").expect("the failures are not on show").center();
        cx.simulate_click(on_failure, gpui::Modifiers::default());
        cx.run_until_parked();
        let line_ten = file_text(window, &mut cx).split_inclusive('\n').take(9).map(str::len).sum::<usize>();
        assert_eq!(selection(window, &mut cx), line_ten..line_ten);
    }

    /// The tests are real, as above.
    #[gpui::test]
    fn the_test_at_the_cursor_is_run_alone_and_again(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let library = "pub fn half(value: i32) -> i32 {\n    value / 3\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn half_of_four() {\n        assert_eq!(super::half(4), 2);\n    }\n\n    #[test]\n    fn half_of_nought() {\n        assert_eq!(super::half(0), 0);\n    }\n}\n";
        let folder = TempProject::new(&[
            ("Cargo.toml", "[package]\nname = \"halves\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
            (".gitignore", "target/\n"),
            ("src/lib.rs", library),
        ]);
        let window = open(&folder.root, cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        window.update(&mut cx, |workspace, window, cx| workspace.open_path(&folder.path("src/lib.rs"), window, cx)).unwrap();
        cx.run_until_parked();
        let put_cursor_at = |text: &str, cx: &mut VisualTestContext| {
            let offset = library.find(text).unwrap();
            window.update(cx, |workspace, _, cx| workspace.active_editor(cx).unwrap().update(cx, |editor, cx| editor.select_range(offset..offset, cx))).unwrap();
        };
        let heading_after_run = |cx: &mut VisualTestContext| {
            let started = std::time::Instant::now();
            while window.update(cx, |workspace, _, cx| workspace.tests_panel.read(cx).is_running()).unwrap() {
                assert!(started.elapsed() < std::time::Duration::from_secs(120), "the tests never finished");
                cx.run_until_parked();
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            window.update(cx, |workspace, _, cx| workspace.tests_panel.read(cx).lines()[0].clone()).unwrap()
        };

        // Of two tests, one passes: run alone, it is all that runs.
        put_cursor_at("super::half(0)", &mut cx);
        cx.simulate_keystrokes("cmd-alt-t");
        let heading = heading_after_run(&mut cx);
        assert!(heading.starts_with("The 1 test passed"), "{heading}");

        // From the attribute over the other, that one alone fails.
        put_cursor_at("#[test]", &mut cx);
        cx.simulate_keystrokes("cmd-alt-t");
        let heading = heading_after_run(&mut cx);
        assert!(heading.starts_with("1 of 1 tests failed"), "{heading}");

        // Run Again runs it again, and only it. (What the panel shows is
        // put aside first, to see that a run came after.)
        window
            .update(&mut cx, |workspace, _, cx| {
                let stopped = crate::tests_panel::Ran { result: Err("Stopped.".into()), took: std::time::Duration::ZERO, by_assistant: false };
                workspace.tests_panel.update(cx, |panel, cx| panel.show(stopped, cx));
            })
            .unwrap();
        let on_again = cx.debug_bounds("tests-run").expect("no Run Again").center();
        cx.simulate_click(on_again, gpui::Modifiers::default());
        let heading = heading_after_run(&mut cx);
        assert!(heading.starts_with("1 of 1 tests failed"), "{heading}");

        // Outside a test, the module of tests runs; outside that, nothing
        // does, and the window says why.
        put_cursor_at("mod tests", &mut cx);
        cx.simulate_keystrokes("cmd-alt-t");
        let heading = heading_after_run(&mut cx);
        assert!(heading.starts_with("1 of 2 tests failed"), "{heading}");
        put_cursor_at("value / 3", &mut cx);
        cx.simulate_keystrokes("cmd-alt-t");
        let said = window.update(&mut cx, |workspace, _, _| workspace.error.clone()).unwrap();
        assert!(said.is_some_and(|said| said.contains("not a test")));
    }

    #[gpui::test]
    fn single_changes_of_a_file_are_ticked_and_committed(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let folder = TempProject::new(&[("a.rs", "one\ntwo\nthree\nfour\nfive\n"), ("b.rs", "b\n")]);
        crate::git::testing::init_repo(&folder);
        crate::git::testing::set_author(&folder);
        folder.write("a.rs", "one\nTWO\nthree\nfour\nFIVE\n");
        folder.write("b.rs", "B\n");
        let window = open(&folder.root, cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let panel = |cx: &mut VisualTestContext| window.update(cx, |workspace, _, cx| workspace.changes_panel.read(cx).lines(cx)).unwrap();
        let settled = |cx: &mut VisualTestContext, heading: &str| {
            for _ in 0..500 {
                cx.run_until_parked();
                if window.update(cx, |workspace, _, cx| !workspace.changes_panel.read(cx).is_busy()).unwrap() && panel(cx)[0] == heading {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("the panel never said {heading:?}: {:?}", panel(cx));
        };
        let diff = |cx: &mut VisualTestContext| {
            wait_until(cx, |cx| window.update(cx, |workspace, _, cx| workspace.diff.as_ref().is_some_and(|diff| diff.read(cx).is_ready())).unwrap());
            window.update(cx, |workspace, _, cx| workspace.diff.as_ref().unwrap().read(cx).lines()).unwrap()
        };
        let click = |selector: &'static str, cx: &mut VisualTestContext| {
            let at = cx.debug_bounds(selector).unwrap_or_else(|| panic!("nothing called {selector} is on show")).center();
            cx.simulate_click(at, gpui::Modifiers::default());
            cx.run_until_parked();
        };
        let committed = |name: &str| {
            let shown = std::process::Command::new("git").arg("-C").arg(&folder.root).args(["show", &format!("HEAD:{name}")]).output().unwrap();
            String::from_utf8(shown.stdout).unwrap()
        };

        cx.simulate_keystrokes("ctrl-shift-g");
        settled(&mut cx, "trunk  ·  2 changed files");
        // Each stretch that differs has a tick of its own.
        click("change-0", &mut cx);
        assert_eq!(
            diff(&mut cx),
            ["a.rs  ·  2 changes since the last commit", "1 one = 1 one", "[x] 2 two | 2 TWO", "3 three = 3 three", "4 four = 4 four", "[x] 5 five | 5 FIVE"]
        );
        // One that is unticked stays out of the commit, and the file is
        // then marked as going in part.
        click("hunk-1", &mut cx);
        assert_eq!(diff(&mut cx)[0], "a.rs  ·  2 changes since the last commit  ·  1 of them to commit");
        assert_eq!(diff(&mut cx)[5], "[ ] 5 five | 5 FIVE");
        assert_eq!(panel(&mut cx)[1..], ["Commit 2 of 2, 1 in part", "[-] Modified a.rs", "[x] Modified b.rs"]);
        // Space does the same for the stretch the view is at. With none
        // ticked the file is left out, as if unticked in the list.
        cx.simulate_keystrokes("space");
        assert_eq!(panel(&mut cx)[1..], ["Commit 1 of 2", "[ ] Modified a.rs", "[x] Modified b.rs"]);
        cx.simulate_keystrokes("space");
        assert_eq!(panel(&mut cx)[1..], ["Commit 2 of 2, 1 in part", "[-] Modified a.rs", "[x] Modified b.rs"]);
        // The choice is kept while the comparison is put away.
        cx.simulate_keystrokes("escape");
        click("change-0", &mut cx);
        assert_eq!(diff(&mut cx)[5], "[ ] 5 five | 5 FIVE");

        // The commit takes the ticked stretch and the other file whole;
        // what was left out is still a change, shown against the new commit.
        cx.simulate_keystrokes("ctrl-shift-g");
        cx.simulate_input("First change");
        cx.simulate_keystrokes("enter");
        settled(&mut cx, "trunk  ·  1 changed file");
        let said = panel(&mut cx);
        assert!(said[2].starts_with("Committed ") && said[2].ends_with(" First change."), "{said:?}");
        assert_eq!(said[1], "Commit all");
        assert_eq!(said[3..], ["[x] Modified a.rs"]);
        assert_eq!(committed("a.rs"), "one\nTWO\nthree\nfour\nfive\n");
        assert_eq!(committed("b.rs"), "B\n");
        assert_eq!(folder.read("a.rs"), "one\nTWO\nthree\nfour\nFIVE\n");
        wait_until(&mut cx, |cx| diff(cx).len() == 6 && diff(cx)[0] == "a.rs  ·  1 change since the last commit");
        assert_eq!(diff(&mut cx)[1..], ["1 one = 1 one", "2 TWO = 2 TWO", "3 three = 3 three", "4 four = 4 four", "[x] 5 five | 5 FIVE"]);
        // The keyboard stayed in the message.
        cx.simulate_input("Rest");
        cx.simulate_keystrokes("enter");
        settled(&mut cx, "trunk  ·  nothing to commit");
        assert_eq!(committed("a.rs"), "one\nTWO\nthree\nfour\nFIVE\n");

        // A text that is not saved is compared, but a commit would not
        // take it: there is nothing to tick.
        window.update(&mut cx, |workspace, window, cx| workspace.open_path(&folder.path("a.rs"), window, cx)).unwrap();
        cx.simulate_input("x");
        cx.dispatch_action(ShowFileChanges);
        assert_eq!(diff(&mut cx)[..2], ["a.rs  ·  1 change since the last commit", "1 one | 1 xone"]);
        // Space, which ticks and unticks, has nothing to act on either.
        cx.simulate_keystrokes("space");
        assert_eq!(panel(&mut cx)[1], "Commit all");
    }

    #[gpui::test]
    fn the_assistant_saves_what_it_made_as_the_user_would(cx: &mut TestAppContext) {
        use crate::ai::testing::{serve, test_client, text_response, tool_response};
        use crate::tools;
        cx.executor().allow_parking();
        let folder = TempProject::new(&[("a.txt", "one\n")]);
        let (url, server) = serve(vec![
            tool_response("t1", tools::CREATE_FILE, serde_json::json!({"path": "notes/b.txt", "content": "two\n"})),
            tool_response("t2", tools::EDIT_FILE, serde_json::json!({"path": "a.txt", "old_text": "one", "new_text": "ONE"})),
            tool_response("t3", tools::SAVE_FILES, serde_json::json!({})),
            text_response("Saved."),
        ]);
        let window = open(&folder.root, cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let panel = window.update(&mut cx, |workspace, _, _| workspace.ai_panel.clone()).unwrap();
        panel.update(&mut cx, |panel, cx| {
            panel.connect_with(move || Some(test_client(url.clone())));
            panel.ask("Add notes", cx);
        });
        wait_until(&mut cx, |cx| panel.update(cx, |panel, cx| panel.changes_to_review(cx).is_some()));
        assert_eq!(server.join().unwrap().len(), 4);
        assert_eq!((folder.read("a.txt"), folder.read("notes/b.txt")), ("ONE\n".to_string(), "two\n".to_string()));
        // The new file is in the list of files, and no tab is left unsaved.
        let (listed, dirty) = window
            .update(&mut cx, |workspace, _, cx| {
                let project = workspace.project.read(cx);
                let dirty = project.tabs().iter().filter(|tab| tab.read(cx).buffer().is_dirty()).count();
                (project.files().contains(&PathBuf::from("notes/b.txt")), dirty)
            })
            .unwrap();
        assert!(listed);
        assert_eq!(dirty, 0);
    }

    #[gpui::test]
    fn a_turn_that_edits_three_files_is_half_accepted_from_the_keyboard(cx: &mut TestAppContext) {
        use crate::ai::testing::{serve, test_client, text_response, tool_response};
        use crate::tools;
        cx.executor().allow_parking();
        let folder = TempProject::new(&[("a.txt", "a1\na2\na3\na4\na5\n"), ("b.txt", "b1\nb2\n")]);
        let edit = |id: &str, path: &str, old: &str, new: &str| tool_response(id, tools::EDIT_FILE, serde_json::json!({"path": path, "old_text": old, "new_text": new}));
        let (url, server) = serve(vec![
            edit("t1", "a.txt", "a2", "A2"),
            edit("t2", "a.txt", "a5", "A5"),
            edit("t3", "b.txt", "b1", "B1"),
            tool_response("t4", tools::CREATE_FILE, serde_json::json!({"path": "c.txt", "content": "c\n"})),
            text_response("Done."),
        ]);
        let window = open(&folder.root, cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let panel = window.update(&mut cx, |workspace, _, _| workspace.ai_panel.clone()).unwrap();
        panel.update(&mut cx, |panel, cx| {
            panel.connect_with(move || Some(test_client(url.clone())));
            panel.ask("Change them", cx);
        });
        // The turn runs while the test drives the window, not before.
        wait_until(&mut cx, |cx| panel.update(cx, |panel, cx| panel.changes_to_review(cx).is_some()));
        assert_eq!(server.join().unwrap().len(), 5);
        let tab_text = |name: &str, cx: &mut VisualTestContext| {
            let path = folder.path(name);
            window
                .update(cx, |workspace, _, cx| {
                    let project = workspace.project.read(cx);
                    project.tab_for_path(&path, cx).map(|tab| project.tabs()[tab].read(cx).text())
                })
                .unwrap()
        };
        assert_eq!(tab_text("c.txt", &mut cx).as_deref(), Some("c\n"));
        let diff = |cx: &mut VisualTestContext| {
            wait_until(cx, |cx| window.update(cx, |workspace, _, cx| workspace.diff.as_ref().is_some_and(|diff| diff.read(cx).is_ready())).unwrap());
            window.update(cx, |workspace, _, cx| workspace.diff.as_ref().unwrap().read(cx).lines()).unwrap()
        };

        // The files come one by one, each against what it was before.
        cx.simulate_keystrokes("cmd-shift-r");
        assert_eq!(
            diff(&mut cx),
            ["a.txt  ·  2 changes by the assistant  ·  file 1 of 3", "1 a1 = 1 a1", "2 a2 | 2 A2", "3 a3 = 3 a3", "4 a4 = 4 a4", "5 a5 | 5 A5"]
        );
        // Y keeps the change the view is at; the next is then the first left.
        cx.simulate_keystrokes("y");
        assert_eq!(diff(&mut cx)[..3], ["a.txt  ·  1 change by the assistant  ·  file 1 of 3", "1 a1 = 1 a1", "2 A2 = 2 A2"]);
        // U undoes it, in the tab, and a file with nothing left gives way
        // to the next.
        cx.simulate_keystrokes("u");
        assert_eq!(tab_text("a.txt", &mut cx).as_deref(), Some("a1\nA2\na3\na4\na5\n"));
        assert_eq!(diff(&mut cx), ["b.txt  ·  1 change by the assistant  ·  file 2 of 3", "1 b1 | 1 B1", "2 b2 = 2 b2"]);
        // ] passes a file by for now; the file the assistant made, undone,
        // is closed, never having been saved.
        cx.simulate_keystrokes("]");
        assert_eq!(diff(&mut cx)[0], "c.txt  ·  1 change by the assistant  ·  file 3 of 3");
        cx.simulate_keystrokes("shift-u");
        assert_eq!(tab_text("c.txt", &mut cx), None);
        // What was passed by comes round again; Shift-Y keeps all of it.
        assert_eq!(diff(&mut cx)[0], "b.txt  ·  1 change by the assistant  ·  file 2 of 3");
        cx.simulate_keystrokes("shift-y");
        let left = window.update(&mut cx, |workspace, _, cx| workspace.diff.as_ref().map(|diff| diff.read(cx).lines())).unwrap();
        assert_eq!(left, None);
        assert_eq!(tab_text("b.txt", &mut cx).as_deref(), Some("B1\nb2\n"));
        let said = panel.read_with(&cx, |panel, _| panel.last_notice());
        assert_eq!(said.as_deref(), Some("Review done: 2 changes kept, 2 changes undone. Nothing is saved yet."));
        // Nothing was written: it is all in the tabs, to be saved or not.
        assert_eq!((folder.read("a.txt"), folder.read("b.txt")), ("a1\na2\na3\na4\na5\n".to_string(), "b1\nb2\n".to_string()));
        assert!(!folder.path("c.txt").exists());
        // What was kept is not shown again.
        cx.simulate_keystrokes("cmd-shift-r");
        let error = window.update(&mut cx, |workspace, _, _| workspace.error.clone()).unwrap();
        assert_eq!(error.as_ref().map(|error| error.as_ref()), Some("Nothing the assistant changed is left to go through."));
    }

    #[gpui::test]
    fn a_single_change_of_ones_own_is_reverted_from_the_comparison(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let folder = TempProject::new(&[("a.txt", "one\ntwo\nthree\nfour\nfive\n")]);
        crate::git::testing::init_repo(&folder);
        folder.write("a.txt", "one\nTWO\nthree\nfour\nFIVE\n");
        let window = open(&folder.root, cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        window.update(&mut cx, |workspace, window, cx| workspace.open_path(&folder.path("a.txt"), window, cx)).unwrap();
        let diff = |cx: &mut VisualTestContext| {
            wait_until(cx, |cx| window.update(cx, |workspace, _, cx| workspace.diff.as_ref().is_some_and(|diff| diff.read(cx).is_ready())).unwrap());
            window.update(cx, |workspace, _, cx| workspace.diff.as_ref().unwrap().read(cx).lines()).unwrap()
        };
        cx.dispatch_action(ShowFileChanges);
        assert_eq!(diff(&mut cx)[0], "a.txt  ·  2 changes since the last commit");
        // The second change goes back to what the commit has, the first stays.
        cx.simulate_keystrokes("n u");
        assert_eq!(file_text(window, &mut cx), "one\nTWO\nthree\nfour\nfive\n");
        assert_eq!(
            diff(&mut cx),
            ["a.txt  ·  1 change since the last commit", "1 one = 1 one", "2 two | 2 TWO", "3 three = 3 three", "4 four = 4 four", "5 five = 5 five"]
        );
        // It is in the tab, unsaved, and Cmd-Z there brings it back.
        assert_eq!(folder.read("a.txt"), "one\nTWO\nthree\nfour\nFIVE\n");
        cx.simulate_keystrokes("escape cmd-z");
        assert_eq!(file_text(window, &mut cx), "one\nTWO\nthree\nfour\nFIVE\n");
    }

    #[gpui::test]
    fn a_pull_that_conflicts_is_resolved_and_committed_without_leaving(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let folder = TempProject::new(&[("a.txt", "one\ntwo\n")]);
        let elsewhere = TempProject::new(&[]);
        crate::git::testing::init_repo(&folder);
        crate::git::testing::set_author(&folder);
        let git = |at: &Path, args: &[&str]| {
            let done = std::process::Command::new("git").arg("-C").arg(at).args(args).output().unwrap();
            assert!(done.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&done.stderr));
            String::from_utf8(done.stdout).unwrap()
        };
        // Whatever the machine's own settings, a pull here merges.
        git(&folder.root, &["config", "pull.rebase", "false"]);
        let (far, other) = (elsewhere.root.join("far.git"), elsewhere.root.join("other"));
        git(&elsewhere.root, &["init", "-q", "--bare", "-b", "trunk", far.to_str().unwrap()]);
        git(&folder.root, &["remote", "add", "origin", far.to_str().unwrap()]);
        git(&folder.root, &["push", "-q", "-u", "origin", "trunk"]);
        // Somebody else changes the same line, and so does the user.
        git(&elsewhere.root, &["clone", "-q", far.to_str().unwrap(), other.to_str().unwrap()]);
        std::fs::write(other.join("a.txt"), "one\ntheirs\n").unwrap();
        git(&other, &["-c", "user.name=other", "-c", "user.email=other@example.com", "commit", "-q", "-am", "Theirs"]);
        git(&other, &["push", "-q", "origin", "trunk"]);
        folder.write("a.txt", "one\nours\n");
        git(&folder.root, &["commit", "-q", "-am", "Ours"]);

        let window = open(&folder.root, cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let panel = |cx: &mut VisualTestContext| window.update(cx, |workspace, _, cx| workspace.changes_panel.read(cx).lines(cx)).unwrap();
        let settled = |cx: &mut VisualTestContext, said: &dyn Fn(&[String]) -> bool| {
            for _ in 0..500 {
                cx.run_until_parked();
                let lines = panel(cx);
                if window.update(cx, |workspace, _, cx| !workspace.changes_panel.read(cx).is_busy()).unwrap() && said(&lines) {
                    return lines;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("the panel never said what was waited for: {:?}", panel(cx));
        };
        let diff = |cx: &mut VisualTestContext| {
            wait_until(cx, |cx| window.update(cx, |workspace, _, cx| workspace.diff.as_ref().is_some_and(|diff| diff.read(cx).is_ready())).unwrap());
            window.update(cx, |workspace, _, cx| workspace.diff.as_ref().unwrap().read(cx).lines()).unwrap()
        };

        // Every few minutes the other side is asked what is new, unasked.
        settled(&mut cx, &|lines| lines[0] == "trunk ↑1  ·  nothing to commit");
        for _ in 0..5 {
            cx.executor().advance_clock(std::time::Duration::from_secs(60));
            cx.run_until_parked();
        }
        settled(&mut cx, &|lines| lines[0] == "trunk ↑1 ↓1  ·  nothing to commit");

        // The pull stops at the conflict and says what to do.
        cx.dispatch_action(GitPull);
        let lines = settled(&mut cx, &|lines| lines[0].contains("merging"));
        assert_eq!(lines[..2], ["trunk ↑1 ↓1  ·  merging, 1 file with conflicts  ·  1 changed file", "Commit merge"]);
        assert!(lines[2].starts_with("The pull stopped at conflicts in 1 file."), "{lines:?}");
        assert_eq!(lines[3], "[x] Conflicted a.txt");

        // Committing with the conflict still there is refused.
        cx.simulate_keystrokes("ctrl-shift-g");
        cx.simulate_keystrokes("enter");
        let lines = settled(&mut cx, &|lines| lines[2].contains("still has conflicts"));
        assert!(lines[2].starts_with("a.txt still has conflicts"), "{lines:?}");

        // In the file, the cursor goes to the conflict, and both sides are taken.
        window.update(&mut cx, |workspace, window, cx| workspace.open_path(&folder.path("a.txt"), window, cx)).unwrap();
        let editor = window.update(&mut cx, |workspace, _, cx| workspace.active_editor(cx).unwrap()).unwrap();
        assert_eq!(editor.update(&mut cx, |editor, _| editor.conflict_at_cursor()), None);
        cx.dispatch_action(NextConflict);
        assert_eq!(editor.update(&mut cx, |editor, _| editor.conflict_at_cursor()), Some((1, 1)));
        cx.dispatch_action(TakeBoth);
        assert_eq!(file_text(window, &mut cx), "one\nours\ntheirs\n");
        cx.dispatch_action(NextConflict);
        let error = window.update(&mut cx, |workspace, _, _| workspace.error.clone()).unwrap().map(|error| error.to_string());
        assert_eq!(error.as_deref(), Some("This file has no conflicts left by a merge."));
        cx.simulate_keystrokes("cmd-s");

        // The commit ends the merge, with the message git had ready.
        cx.simulate_keystrokes("ctrl-shift-g");
        cx.simulate_keystrokes("enter");
        let lines = settled(&mut cx, &|lines| lines[0] == "trunk ↑2  ·  nothing to commit");
        assert!(lines[2].starts_with("Committed ") && lines[2].contains("Merge branch"), "{lines:?}");
        assert_eq!(git(&folder.root, &["log", "-1", "--format=%P"]).split_whitespace().count(), 2);
        assert_eq!(folder.read("a.txt"), "one\nours\ntheirs\n");

        // The history shows the merge first, and what it did to the file.
        cx.dispatch_action(ShowHistory);
        wait_until(&mut cx, |cx| window.update(cx, |workspace, _, _| workspace.picker.is_some()).unwrap());
        cx.simulate_keystrokes("enter");
        let lines = diff(&mut cx);
        assert!(lines[0].starts_with("a.txt  ·  1 change in ") && lines[0].contains("Merge branch"), "{lines:?}");
        assert_eq!(lines[1..], ["1 one = 1 one", "2 ours = 2 ours", " | 3 theirs"]);
        // It is to be read, not changed.
        cx.simulate_keystrokes("u");
        assert_eq!(file_text(window, &mut cx), "one\nours\ntheirs\n");
        cx.simulate_keystrokes("escape");
        // The history of one file lists only the commits that changed it.
        cx.dispatch_action(ShowFileHistory);
        wait_until(&mut cx, |cx| window.update(cx, |workspace, _, _| workspace.picker.is_some()).unwrap());
        let offered = window.update(&mut cx, |workspace, _, _| match &workspace.choosing {
            Some(Choosing::Commit(commits, Some(_))) => commits.iter().map(|commit| commit.subject.clone()).collect::<Vec<_>>(),
            _ => Vec::new(),
        }).unwrap();
        // Following a file through renames, git leaves the merge out.
        let mut offered = offered;
        offered.sort();
        assert_eq!(offered, ["Ours", "Theirs", "first"]);
        cx.simulate_keystrokes("escape");

        // A change is put aside and brought back.
        folder.write("a.txt", "one\nours\ntheirs\nmore\n");
        cx.dispatch_action(StashChanges);
        cx.simulate_input("half done");
        cx.simulate_keystrokes("enter");
        let lines = settled(&mut cx, &|lines| lines[2].starts_with("Put the changes aside"));
        assert_eq!(lines[2], "Put the changes aside as \"half done\".");
        assert_eq!(folder.read("a.txt"), "one\nours\ntheirs\n");
        cx.dispatch_action(Unstash);
        wait_until(&mut cx, |cx| window.update(cx, |workspace, _, _| workspace.picker.is_some()).unwrap());
        cx.simulate_keystrokes("enter");
        let lines = settled(&mut cx, &|lines| lines[2].starts_with("Brought back"));
        assert!(lines[2].ends_with("half done\"."), "{lines:?}");
        assert_eq!(folder.read("a.txt"), "one\nours\ntheirs\nmore\n");
    }

    #[gpui::test]
    fn source_control_says_when_there_is_no_repository(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let folder = TempProject::new(&[("a.rs", "one\n")]);
        let window = open(&folder.root, cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let error = |cx: &mut VisualTestContext| window.update(cx, |workspace, _, _| workspace.error.clone()).unwrap().map(|error| error.to_string());
        for ask in 0..4 {
            window.update(&mut cx, |workspace, _, _| workspace.error = None).unwrap();
            match ask {
                0 => cx.dispatch_action(SwitchBranch),
                1 => cx.dispatch_action(NewBranch),
                2 => cx.dispatch_action(GitPull),
                _ => cx.dispatch_action(GitPush),
            }
            cx.run_until_parked();
            assert_eq!(error(&mut cx).as_deref(), Some("The open folder is not a git repository."));
            assert!(window.update(&mut cx, |workspace, _, _| workspace.picker.is_none()).unwrap());
        }
        // A file that was never saved has nothing to be compared with.
        cx.simulate_keystrokes("cmd-n");
        cx.dispatch_action(ShowFileChanges);
        assert_eq!(error(&mut cx).as_deref(), Some("Only a saved file has a last commit to be compared with."));
        // Outside a repository the comparison says why it is empty.
        window.update(&mut cx, |workspace, window, cx| workspace.open_path(&folder.path("a.rs"), window, cx)).unwrap();
        cx.dispatch_action(ShowFileChanges);
        wait_until(&mut cx, |cx| window.update(cx, |workspace, _, cx| workspace.diff.as_ref().is_some_and(|diff| diff.read(cx).is_ready())).unwrap());
        let lines = window.update(&mut cx, |workspace, _, cx| workspace.diff.as_ref().unwrap().read(cx).lines()).unwrap();
        assert!(lines[0].starts_with("a.rs  ·  ") && !lines[0].contains("change"), "{lines:?}");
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

    /// Not a test: times what geckon itself adds between the end of the
    /// pause in typing and a suggestion on show, with a model that answers
    /// at once from this machine. A real model's time comes on top. Run it
    /// with `cargo test --release -- --ignored measure_suggestion --nocapture`.
    #[gpui::test]
    #[ignore]
    fn measure_suggestion_overhead(cx: &mut TestAppContext) {
        use crate::ai::testing::{serve, test_client, text_response};
        use std::time::{Duration, Instant};
        const RUNS: usize = 30;
        cx.executor().allow_parking();
        let folder = TempProject::new(&[("a.rs", &format!("fn main() {{\n    let total = 1;\n    \n}}\n{}", include_str!("editor.rs")))]);
        let (url, _server) = serve((0..RUNS).map(|_| text_response("println!(\"{total}\");")).collect());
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
        editor.update(&mut cx, |editor, cx| editor.go_to(3, 5, cx));
        let mut times = Vec::new();
        for run in 0..RUNS {
            cx.simulate_input(if run % 2 == 0 { "p" } else { "r" });
            // The pause itself passes on the test's clock, at once.
            cx.executor().advance_clock(Duration::from_millis(351));
            let start = Instant::now();
            loop {
                cx.run_until_parked();
                if editor.read_with(&cx, |editor, _| editor.suggestion_text()).is_some() {
                    break;
                }
                assert!(start.elapsed() < Duration::from_secs(5), "no suggestion came");
                std::thread::sleep(Duration::from_micros(200));
            }
            times.push(start.elapsed());
            cx.simulate_keystrokes("escape");
        }
        times.sort();
        println!(
            "\nfrom the end of the pause to a suggestion on show, a model on this machine: median {:.1} ms, slowest {:.1} ms, of {RUNS}; the pause is {} ms",
            times[RUNS / 2].as_secs_f64() * 1000.,
            times[RUNS - 1].as_secs_f64() * 1000.,
            350
        );
    }

    /// Not a test: times how long the window takes to lay out and paint a
    /// frame, with a long file open and a folder of some size at the side.
    /// Nothing is put on a screen, so it runs anywhere. Run it with
    /// `cargo test --release -- --ignored frame_times --nocapture`.
    #[gpui::test]
    #[ignore]
    fn frame_times(cx: &mut TestAppContext) {
        use std::time::{Duration, Instant};

        let long_file = include_str!("workspace.rs").repeat(8);
        let mut files: Vec<(String, &str)> = (0..400)
            .map(|file| (format!("part_{:02}/file_{file}.rs", file / 20), "fn main() {}\n"))
            .collect();
        files.push(("long.rs".into(), &long_file));
        let files: Vec<(&str, &str)> = files.iter().map(|(name, text)| (name.as_str(), *text)).collect();
        let folder = TempProject::new(&files);
        let window = open(&folder.root, cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.simulate_resize(gpui::size(px(1400.), px(900.)));
        window
            .update(&mut cx, |workspace, window, cx| workspace.open_path(&folder.path("long.rs"), window, cx))
            .unwrap();
        cx.run_until_parked();

        // One frame, drawn whether or not anything changed.
        fn frame(cx: &mut VisualTestContext) -> Duration {
            cx.update(|window, cx| {
                window.refresh();
                let started = Instant::now();
                window.draw(cx).clear();
                started.elapsed()
            })
        }
        fn report(name: &str, mut input: Vec<Duration>, mut frames: Vec<Duration>) {
            let micros = |times: &mut Vec<Duration>, part: f64| {
                times.sort();
                times[((times.len() - 1) as f64 * part) as usize].as_micros()
            };
            println!(
                "{name:28} the whole window drawn anew: median {:>5} us, 95% {:>5} us, slowest {:>6} us | \
                 the step, with the frame it brings: median {:>5} us",
                micros(&mut frames, 0.5),
                micros(&mut frames, 0.95),
                micros(&mut frames, 1.0),
                micros(&mut input, 0.5),
            );
        }
        // GECKON_FRAMES asks for more frames of each kind, and GECKON_ONLY for
        // one kind alone, which is what a profiler wants.
        let frames_wanted = std::env::var("GECKON_FRAMES").ok().and_then(|frames| frames.parse().ok());
        let frames_wanted: usize = frames_wanted.unwrap_or(400);
        let only = std::env::var("GECKON_ONLY").ok();
        let middle = point(px(800.), px(450.));
        let run = |name: &str, cx: &mut VisualTestContext, act: &mut dyn FnMut(usize, &mut VisualTestContext)| {
            if only.as_deref().is_some_and(|only| only != name) {
                return;
            }
            for step in 0..20 {
                act(step, cx);
                frame(cx);
            }
            let (mut input, mut frames) = (Vec::new(), Vec::new());
            for step in 0..frames_wanted {
                let started = Instant::now();
                act(step, cx);
                input.push(started.elapsed());
                frames.push(frame(cx));
            }
            report(name, input, frames);
        };

        run("nothing changes", &mut cx, &mut |_, _| {});
        run("pointer over the text", &mut cx, &mut |step, cx| {
            cx.simulate_mouse_move(point(px(600. + (step % 200) as f32), px(450.)), None, gpui::Modifiers::default());
        });
        run("pointer over the files", &mut cx, &mut |step, cx| {
            cx.simulate_mouse_move(point(px(90.), px(70. + (step % 300) as f32 * 2.)), None, gpui::Modifiers::default());
        });
        run("scrolling", &mut cx, &mut |_, cx| {
            cx.simulate_event(gpui::ScrollWheelEvent {
                position: middle,
                delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-24.))),
                modifiers: gpui::Modifiers::default(),
                touch_phase: gpui::TouchPhase::Moved,
            });
        });
        run("typing", &mut cx, &mut |step, cx| {
            if step % 40 == 39 {
                cx.simulate_keystrokes("enter");
            } else {
                cx.simulate_input("e");
            }
        });
        // One part of the window asks to be drawn again, as the assistant's
        // panel does for every piece of an answer; the time is that of the
        // frame this brings about, in which the other parts are kept.
        let (editor, panel) = window
            .update(&mut cx, |workspace, _, cx| (workspace.active_editor(cx).unwrap(), workspace.ai_panel.clone()))
            .unwrap();
        run("the text alone changes", &mut cx, &mut |_, cx| {
            editor.update(cx, |_, cx| cx.notify());
            cx.run_until_parked();
        });
        run("the assistant alone changes", &mut cx, &mut |_, cx| {
            panel.update(cx, |_, cx| cx.notify());
            cx.run_until_parked();
        });
    }

    #[gpui::test]
    fn a_program_is_debugged_from_the_window(cx: &mut TestAppContext) {
        use crate::debugger::testing::{launch, play};
        use serde_json::json;

        let folder = TempProject::new(&[("main.rs", "fn main() {\n    let total = 5;\n    println!(\"{total}\");\n}\n"), ("other.rs", "")]);
        let state = TempProject::new(&[]);
        let session_file = state.path("session.json");
        let main = folder.path("main.rs");
        cx.update(|cx| {
            crate::editor::bind_keys(cx);
            bind_keys(cx);
        });
        let start = |cx: &mut TestAppContext| {
            let (path, session_file) = (folder.root.clone(), Some(session_file.clone()));
            let window = cx.add_window(|window, cx| Workspace::with_session(Some(path), session_file, window, cx));
            cx.run_until_parked();
            window
        };
        let window = start(cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.executor().allow_parking();
        let source = main.clone();
        let debugger = window
            .update(&mut cx, |workspace, window, cx| {
                workspace.open_path(&main, window, cx);
                workspace.debugger.update(cx, |debugger, _| {
                    play(debugger, vec![launch("Debug app", &folder.root)], move |mut adapter| {
                        let asked = adapter.begin(1);
                        assert_eq!(asked[0]["breakpoints"], json!([{"line": 2}]));
                        let mut line = 2;
                        loop {
                            adapter.event("stopped", json!({"reason": if line == 2 { "breakpoint" } else { "step" }, "threadId": 1}));
                            let threads = adapter.expect("threads");
                            adapter.reply(&threads, json!({"threads": [{"id": 1, "name": "main"}]}));
                            let stack = adapter.expect("stackTrace");
                            adapter.reply(&stack, json!({"stackFrames": [{"id": line, "name": "app::main", "source": {"path": source}, "line": line}]}));
                            let scopes = adapter.expect("scopes");
                            adapter.reply(&scopes, json!({"scopes": [{"name": "Locals", "variablesReference": 10 + line}]}));
                            let locals = adapter.expect("variables");
                            adapter.reply(&locals, json!({"variables": [{"name": "total", "value": "5", "type": "i32", "variablesReference": 0}]}));
                            // Each step is to the next line, until the session is ended.
                            loop {
                                let message = adapter.0.receive();
                                match message["command"].as_str() {
                                    Some("next") => break,
                                    Some("disconnect") => return adapter.reply(&message, json!({})),
                                    _ => {}
                                }
                            }
                            line += 1;
                        }
                    });
                });
                workspace.debugger.clone()
            })
            .unwrap();
        cx.run_until_parked();
        let editor = window.update(&mut cx, |workspace, _, cx| workspace.active_editor(cx).unwrap()).unwrap();

        // F9 sets a breakpoint on the line of the cursor, and it is written
        // down for the next launch.
        editor.update(&mut cx, |editor, cx| editor.go_to(2, 5, cx));
        cx.simulate_keystrokes("f9");
        cx.run_until_parked();
        assert_eq!(editor.read_with(&cx, |editor, _| editor.breakpoint_lines()), [1]);
        assert_eq!(Session::load(&session_file).unwrap().breakpoints, [(main.clone(), vec![1])]);

        // F5 starts the program; when it stops, the debugger is on show
        // beside its file, and the keyboard is still in the code.
        window.update(&mut cx, |workspace, window, cx| workspace.open_path(&folder.path("other.rs"), window, cx)).unwrap();
        cx.simulate_keystrokes("f5");
        let stopped_with_variables = |cx: &mut VisualTestContext, line: usize| {
            wait_until(cx, |cx| {
                debugger.read_with(cx, |debugger, _| {
                    debugger.state() == crate::debugger::State::Stopped
                        && debugger.frames().first().is_some_and(|frame| frame.line == line)
                        && debugger.variable_rows().len() == 2
                })
            });
        };
        stopped_with_variables(&mut cx, 2);
        let shown = window
            .update(&mut cx, |workspace, _, cx| {
                assert!(workspace.side_bar == SideBar::Debug && workspace.side_bar_visible);
                workspace.debug_panel.read(cx).lines(cx)
            })
            .unwrap();
        assert_eq!(shown, [
            "Debug app  ·  stopped",
            "Continue | Step over | Step in | Step out | Restart | Stop",
            "Stopped at a breakpoint.",
            "frame app::main  main.rs:2",
            "▾ Locals",
            "    total = 5",
            "[x] Stop on panics and errors",
            "breakpoint main.rs:2",
        ]);
        assert_eq!(tabs(window, &mut cx), ["[main.rs]", "other.rs"]);
        let editor = window.update(&mut cx, |workspace, _, cx| workspace.active_editor(cx).unwrap()).unwrap();
        assert_eq!(editor.read_with(&cx, |editor, _| editor.stopped_line()), Some(1));
        assert!(window.update(&mut cx, |_, window, cx| editor.focus_handle(cx).is_focused(window)).unwrap());

        // A step by the link in the panel, and one by its key.
        let step_over = cx.debug_bounds("debug-step-over").expect("no link to step with");
        cx.simulate_click(step_over.center(), gpui::Modifiers::default());
        stopped_with_variables(&mut cx, 3);
        assert_eq!(editor.read_with(&cx, |editor, _| editor.stopped_line()), Some(2));
        cx.simulate_keystrokes("f10");
        stopped_with_variables(&mut cx, 4);

        // Shift-F5 ends it.
        cx.simulate_keystrokes("shift-f5");
        wait_until(&mut cx, |cx| debugger.read_with(cx, |debugger, _| debugger.state() == crate::debugger::State::Idle));
        let shown = window.update(&mut cx, |workspace, _, cx| workspace.debug_panel.read(cx).lines(cx)).unwrap();
        assert_eq!(shown, ["Debug app  ·  not running", "Start | Configure…", "Debugging was stopped.", "[x] Stop on panics and errors", "breakpoint main.rs:2"]);
        assert_eq!(editor.read_with(&cx, |editor, _| editor.stopped_line()), None);

        // Shift-F9 asks what must be true for the breakpoint on the line of
        // the cursor to stop the program, and that is written down too.
        editor.update(&mut cx, |editor, cx| editor.go_to(2, 5, cx));
        cx.simulate_keystrokes("shift-f9");
        cx.simulate_input("total > 3");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let when = Terms { condition: Some("total > 3".to_string()), hits: None };
        assert_eq!(editor.read_with(&cx, |editor, _| editor.breakpoint_terms()), [(1, when.clone())]);
        assert_eq!(Session::load(&session_file).unwrap().conditions, [(main.clone(), 1, when.clone())]);
        // The terms in the panel can be clicked to change them: emptied,
        // they are none.
        let terms = cx.debug_bounds("debug-breakpoint-terms-0").expect("the terms are not shown");
        cx.simulate_click(terms.center(), gpui::Modifiers::default());
        cx.simulate_keystrokes("cmd-a backspace enter");
        cx.run_until_parked();
        assert!(editor.read_with(&cx, |editor, _| editor.breakpoint_terms().is_empty()));
        assert_eq!(editor.read_with(&cx, |editor, _| editor.breakpoint_lines()), [1]);
        // How often the line must have been reached is asked by a command,
        // and for a line without a breakpoint puts one there.
        editor.update(&mut cx, |editor, cx| editor.go_to(3, 1, cx));
        cx.dispatch_action(EditBreakpointHits);
        cx.simulate_input("5");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let often = Terms { condition: None, hits: Some("5".to_string()) };
        assert_eq!(editor.read_with(&cx, |editor, _| (editor.breakpoint_lines(), editor.breakpoint_terms())), (vec![1, 2], vec![(2, often.clone())]));
        // Whether a program that panics is stopped is a click in the panel.
        let errors = cx.debug_bounds("debug-stop-on-errors").expect("no switch for errors");
        cx.simulate_click(errors.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        let shown = window.update(&mut cx, |workspace, _, cx| workspace.debug_panel.read(cx).lines(cx)).unwrap();
        assert_eq!(shown[3..], ["[ ] Stop on panics and errors", "breakpoint main.rs:2", "breakpoint main.rs:3 hit 5"]);
        assert!(Session::load(&session_file).unwrap().pass_errors);

        // The file of configurations is made with an example in it.
        cx.dispatch_action(OpenDebugConfigurations);
        cx.run_until_parked();
        let written = std::fs::read_to_string(folder.path(".geckon/debug.json")).unwrap();
        assert_eq!(written, crate::debugger::TEMPLATE);
        assert!(tabs(window, &mut cx).contains(&"[debug.json]".to_string()));

        // The next launch has the breakpoint where it was.
        let again = cx.update(|_, cx| {
            let (path, session_file) = (folder.root.clone(), Some(session_file.clone()));
            cx.open_window(Default::default(), |window, cx| cx.new(|cx| Workspace::with_session(Some(path), session_file, window, cx))).unwrap()
        });
        cx.run_until_parked();
        again.update(&mut cx, |workspace, window, cx| workspace.open_path(&main, window, cx)).unwrap();
        cx.run_until_parked();
        let (lines, terms, stops) = again
            .update(&mut cx, |workspace, _, cx| {
                let editor = workspace.active_editor(cx).unwrap();
                let editor = editor.read(cx);
                (editor.breakpoint_lines(), editor.breakpoint_terms(), workspace.debugger.read(cx).stops_on_errors())
            })
            .unwrap();
        assert_eq!((lines, terms, stops), (vec![1, 2], vec![(2, often)], false));
    }

    #[gpui::test]
    fn the_signature_of_a_call_is_shown_above_the_cursor(cx: &mut TestAppContext) {
        let folder = TempProject::new(&[("a.txt", "one\ntwo\nadd(1, )\n")]);
        let window = open(&folder.root, cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        window.update(&mut cx, |workspace, window, cx| workspace.open_path(&folder.path("a.txt"), window, cx)).unwrap();
        cx.run_until_parked();
        let editor = window.update(&mut cx, |workspace, _, cx| workspace.active_editor(cx).unwrap()).unwrap();
        editor.update(&mut cx, |editor, cx| {
            editor.go_to(3, 8, cx);
            let cursor = editor.cursor();
            let signature = crate::editor::Signature { label: "fn add(left: i32, right: i32)".into(), parameter: Some(18..28) };
            editor.set_signature(cursor, Some(signature), cx);
            // An answer for where the cursor no longer is changes nothing.
            editor.set_signature(cursor + 1, None, cx);
        });
        cx.run_until_parked();
        let popup = cx.debug_bounds("signature").expect("the signature is not on show");
        let origin = editor.read_with(&cx, |editor, _| editor.signature_view().unwrap().0);
        let near = |one: Pixels, other: Pixels| (one - other).abs() < px(1.);
        assert!(near(popup.left(), origin.x) && near(popup.bottom(), origin.y) && popup.top() > px(0.), "{popup:?} over {origin:?}");
        // Escape takes it away.
        cx.simulate_keystrokes("escape");
        assert!(editor.read_with(&cx, |editor, _| editor.signature_view().is_none()));
    }

    #[gpui::test]
    fn tabs_are_reached_by_number_and_closed_in_bulk(cx: &mut TestAppContext) {
        let folder = TempProject::new(&[("a", ""), ("b", ""), ("c", ""), ("d", "")]);
        let state = TempProject::new(&[]);
        cx.update(|cx| cx.set_global(SettingsFile(state.path("settings.json"))));
        let window = open(&folder.root, cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        window
            .update(&mut cx, |workspace, window, cx| {
                for name in ["a", "b", "c", "d"] {
                    workspace.open_path(&folder.path(name), window, cx);
                }
            })
            .unwrap();
        cx.simulate_keystrokes("cmd-2");
        assert_eq!(tabs(window, &mut cx), ["a", "[b]", "c", "d"]);
        cx.simulate_keystrokes("cmd-9");
        assert_eq!(tabs(window, &mut cx), ["a", "b", "c", "[d]"]);
        // A number past the end is the last tab too.
        cx.simulate_keystrokes("cmd-1 cmd-8");
        assert_eq!(tabs(window, &mut cx), ["a", "b", "c", "[d]"]);

        // Closing the others keeps the chosen tab, and any with unsaved work.
        cx.simulate_keystrokes("cmd-1");
        cx.simulate_input("x");
        window
            .update(&mut cx, |workspace, window, cx| {
                let keep = workspace.project.read(cx).tabs()[2].clone();
                workspace.close_tabs_except(Some(&keep), window, cx);
            })
            .unwrap();
        assert_eq!(tabs(window, &mut cx), ["a*", "[c]"]);
        window
            .update(&mut cx, |workspace, window, cx| workspace.close_tabs_except(None, window, cx))
            .unwrap();
        assert_eq!(tabs(window, &mut cx), ["[a*]"]);

        // The text size steps up and down, is kept in the settings, and
        // goes back to the usual one on request.
        let size = |cx: &mut VisualTestContext| cx.update(|_, cx| Settings::get(cx).font_size);
        let usual = Settings::default().font_size;
        cx.simulate_keystrokes("cmd-= cmd-=");
        assert_eq!(size(&mut cx), usual + 2.);
        assert_eq!(Settings::load(&state.path("settings.json")).0.font_size, usual + 2.);
        cx.simulate_keystrokes("cmd--");
        assert_eq!(size(&mut cx), usual + 1.);
        cx.simulate_keystrokes("cmd-0");
        assert_eq!(size(&mut cx), usual);

        // Switch Theme lists the themes, "auto" first, on the one in force;
        // each shows as the keys reach it, Escape puts back the one there
        // was, and Enter keeps one in the settings.
        use crate::theme::{self, Choice, Role, Theme};
        let in_force = |cx: &mut VisualTestContext| (cx.update(|_, cx| Settings::get(cx).theme), theme::current());
        assert_eq!((theme::current(), theme::rgb(Role::Background)), (Theme::DARK, gpui::rgb(0x1e1f22)));
        cx.dispatch_action(SwitchTheme);
        cx.run_until_parked();
        cx.simulate_keystrokes("down");
        assert_eq!(in_force(&mut cx), (Choice::Fixed(Theme::DARK), Theme::LIGHT));
        assert_eq!(theme::rgb(Role::Background), gpui::rgb(0xfafafa));
        cx.simulate_keystrokes("escape");
        assert_eq!(in_force(&mut cx), (Choice::Fixed(Theme::DARK), Theme::DARK));
        cx.dispatch_action(SwitchTheme);
        cx.run_until_parked();
        cx.simulate_input("graphite");
        let graphite = Theme::named("graphite").unwrap();
        assert_eq!(theme::current(), graphite);
        cx.simulate_keystrokes("enter");
        assert_eq!(in_force(&mut cx), (Choice::Fixed(graphite), graphite));
        assert_eq!(Settings::load(&state.path("settings.json")).0.theme, Choice::Fixed(graphite));
        // The list opens on the one in force; up from it is light, then
        // dark, then auto.
        cx.dispatch_action(SwitchTheme);
        cx.run_until_parked();
        cx.simulate_keystrokes("up up up enter");
        // Auto follows the system, which a test window says is light.
        assert_eq!(in_force(&mut cx), (Choice::Auto, Theme::LIGHT));
        cx.dispatch_action(SwitchTheme);
        cx.run_until_parked();
        cx.simulate_keystrokes("down enter");
        assert_eq!(in_force(&mut cx), (Choice::Fixed(Theme::DARK), Theme::DARK));
        // Wrapping long lines is switched the same way.
        cx.simulate_keystrokes("alt-z");
        assert!(cx.update(|_, cx| Settings::get(cx).soft_wrap));
        assert!(Settings::load(&state.path("settings.json")).0.soft_wrap);
        cx.simulate_keystrokes("alt-z");
        assert!(!cx.update(|_, cx| Settings::get(cx).soft_wrap));
        // And so are the hints of the language servers, which are on to begin with.
        cx.dispatch_action(ToggleInlayHints);
        assert!(!cx.update(|_, cx| Settings::get(cx).inlay_hints));
        assert!(!Settings::load(&state.path("settings.json")).0.inlay_hints);
        cx.dispatch_action(ToggleInlayHints);
        assert!(cx.update(|_, cx| Settings::get(cx).inlay_hints));

        // The file of MCP servers is kept beside the settings. It starts as
        // an example that is switched off, and is read again when saved.
        let mcp_lines = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            window.update(cx, |workspace, _, cx| workspace.ai_panel.read(cx).mcp_lines()).unwrap()
        };
        assert_eq!(mcp_lines(&mut cx), [] as [&str; 0]);
        cx.dispatch_action(OpenMcpServers);
        assert_eq!(std::fs::read_to_string(state.path("mcp.json")).unwrap(), crate::mcp::TEMPLATE);
        assert_eq!(tabs(window, &mut cx).last().unwrap(), "[mcp.json]");
        let editor = window.update(&mut cx, |workspace, _, cx| workspace.active_editor(cx).unwrap()).unwrap();
        assert_eq!(editor.read_with(&cx, |editor, _| editor.text()), crate::mcp::TEMPLATE);
        editor.update(&mut cx, |editor, cx| {
            let all = 0..editor.text().len();
            editor.replace(all, r#"{"mcpServers": {"notes": {"url": "https://example.com"}, "off": {"command": "x", "disabled": true}}}"#, cx);
        });
        cx.simulate_keystrokes("cmd-s");
        assert_eq!(mcp_lines(&mut cx), ["notes: servers reached at an address are not supported, only those started by a command"]);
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
        assert_eq!(folder.read("a.rs"), "xone\n");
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
        assert_eq!((folder.read("a.rs"), folder.read("b.rs")), ("2a\n".into(), "1b\n".into()));
    }

    #[gpui::test]
    fn saving_tidies_a_file_unless_the_settings_say_not_to(cx: &mut TestAppContext) {
        let untidy = "fn a() {  \n    1  \n}\n\n\n";
        let folder = TempProject::new(&[("a.rs", untidy), ("notes.md", "one  \ntwo"), ("b.rs", "b  ")]);
        let window = open(&folder.root, cx);
        let show = |name: &str, cx: &mut VisualTestContext| {
            window
                .update(cx, |workspace, window, cx| workspace.open_path(&folder.path(name), window, cx))
                .unwrap();
        };
        let mut cx = VisualTestContext::from_window(window.into(), cx);

        // Blanks at line ends and the empty lines at the end go, and what
        // was selected still is.
        show("a.rs", &mut cx);
        window
            .update(&mut cx, |workspace, _, cx| {
                workspace.active_editor(cx).unwrap().update(cx, |editor, cx| editor.select_range(15..16, cx));
            })
            .unwrap();
        cx.simulate_keystrokes("cmd-s");
        assert_eq!(folder.read("a.rs"), "fn a() {\n    1\n}\n");
        assert_eq!(file_text(window, &mut cx), "fn a() {\n    1\n}\n");
        assert_eq!(selection(window, &mut cx), 13..14);
        assert_eq!(tabs(window, &mut cx), ["[a.rs]"]);
        // It is one step to take back.
        cx.simulate_keystrokes("cmd-z");
        assert_eq!(file_text(window, &mut cx), untidy);
        assert_eq!(tabs(window, &mut cx), ["[a.rs*]"]);

        // Markdown breaks a line with two blanks, so there they stay.
        show("notes.md", &mut cx);
        cx.simulate_keystrokes("cmd-s");
        assert_eq!(folder.read("notes.md"), "one  \ntwo\n");

        cx.update(|_, cx| cx.set_global(Settings { tidy_on_save: false, ..Settings::default() }));
        show("b.rs", &mut cx);
        cx.simulate_input("x");
        cx.simulate_keystrokes("cmd-s");
        assert_eq!(folder.read("b.rs"), "xb  ");
    }

    /// Lets the time between two looks at the unsaved text and the disk pass.
    fn a_moment_passes(cx: &mut TestAppContext) {
        cx.executor().advance_clock(HOUSEKEEPING);
        cx.run_until_parked();
    }

    fn error_of(window: WindowHandle<Workspace>, cx: &mut TestAppContext) -> Option<String> {
        window.update(cx, |workspace, _, _| workspace.error.clone()).unwrap().map(|error| error.to_string())
    }

    #[gpui::test]
    fn unsaved_text_comes_back_after_a_run_that_was_killed(cx: &mut TestAppContext) {
        let folder = TempProject::new(&[("a.rs", "fn a() {}\n"), ("b.rs", "fn b() {}\n"), ("gone.rs", "")]);
        let state = TempProject::new(&[]);
        let session_file = state.path("session.json");
        let launch = |path: Option<PathBuf>, cx: &mut TestAppContext| {
            cx.update(crate::keys::bind_usual);
            let session_file = Some(session_file.clone());
            let window = cx.add_window(|window, cx| Workspace::with_session(path, session_file, window, cx));
            cx.run_until_parked();
            window
        };
        let records = || std::fs::read_dir(state.path("unsaved")).map(|records| records.count()).unwrap_or(0);

        let first = launch(Some(folder.root.clone()), cx);
        {
            let mut cx = VisualTestContext::from_window(first.into(), cx);
            for name in ["b.rs", "gone.rs", "a.rs"] {
                first.update(&mut cx, |workspace, window, cx| workspace.open_path(&folder.path(name), window, cx)).unwrap();
                cx.simulate_input("// kept\n");
            }
            // What is saved has no need of a record.
            first.update(&mut cx, |workspace, window, cx| workspace.open_path(&folder.path("b.rs"), window, cx)).unwrap();
            cx.simulate_keystrokes("cmd-s");
            cx.simulate_keystrokes("cmd-n");
            cx.simulate_input("notes with \"quotes\"");
            assert_eq!(tabs(first, &mut cx), ["b.rs", "gone.rs*", "a.rs*", "[untitled*]"]);
            // A save looks after the other tabs while it is at it; what is
            // typed is otherwise written down a moment later, not at the
            // keystroke.
            assert_eq!(records(), 2);
            a_moment_passes(&mut cx);
            assert_eq!(records(), 3);
            // A record follows its text.
            cx.simulate_input("!");
            a_moment_passes(&mut cx);
            assert_eq!(records(), 3);
            // A file may have gone by the time its text is brought back.
            std::fs::remove_file(folder.path("gone.rs")).unwrap();
            // The run ends without a question asked or an answer given.
            first.update(&mut cx, |_, window, _| window.remove_window()).unwrap();
            cx.run_until_parked();
        }
        assert_eq!(folder.read("a.rs"), "fn a() {}\n");

        // The next run has the text again, each in its tab, still unsaved.
        let second = launch(None, cx);
        {
            let mut cx = VisualTestContext::from_window(second.into(), cx);
            assert_eq!(tabs(second, &mut cx), ["b.rs", "a.rs*", "gone.rs*", "[untitled*]"]);
            assert_eq!(file_text(second, &mut cx), "notes with \"quotes\"!");
            assert_eq!(error_of(second, &mut cx).unwrap(), "geckon did not close as it should have last time. The unsaved text of 3 tabs has been brought back.");
            second.update(&mut cx, |workspace, window, cx| workspace.open_path(&folder.path("a.rs"), window, cx)).unwrap();
            assert_eq!(file_text(second, &mut cx), "// kept\nfn a() {}\n");
            // It is kept aside by this run from the start, in place of the
            // records it was found in.
            assert_eq!(records(), 3);
            // Undoing what was brought back gives the file as it is on disk.
            cx.simulate_keystrokes("cmd-z");
            assert_eq!(file_text(second, &mut cx), "fn a() {}\n");
            assert_eq!(tabs(second, &mut cx), ["b.rs", "[a.rs]", "gone.rs*", "untitled*"]);
            cx.simulate_keystrokes("cmd-shift-z");
            // Saved text and text given up leave no record.
            cx.simulate_keystrokes("cmd-s");
            assert_eq!(folder.read("a.rs"), "// kept\nfn a() {}\n");
            assert_eq!(records(), 2);
            second.update(&mut cx, |workspace, _, cx| workspace.project.update(cx, |project, cx| project.activate(3, cx))).unwrap();
            cx.simulate_keystrokes("cmd-w");
            cx.simulate_prompt_answer("Discard");
            cx.run_until_parked();
            assert_eq!(tabs(second, &mut cx), ["b.rs", "a.rs", "[gone.rs*]"]);
            a_moment_passes(&mut cx);
            assert_eq!(records(), 1);
            // Giving up everything that is unsaved gives up its records.
            second.update(&mut cx, |workspace, window, cx| workspace.confirm_discard_all(window, cx, |_, window, _| window.remove_window())).unwrap();
            cx.simulate_prompt_answer("Discard");
            cx.run_until_parked();
            assert_eq!(records(), 0);
        }

        // A run that ended as it should have leaves nothing to bring back.
        let third = launch(None, cx);
        assert_eq!(tabs(third, cx), ["b.rs", "[a.rs]"]);
        assert_eq!(error_of(third, cx), None);
    }

    #[gpui::test]
    fn files_changed_on_disk_are_read_again_and_unsaved_ones_ask(cx: &mut TestAppContext) {
        let folder = TempProject::new(&[("a.rs", "fn a() {}\n"), ("b.rs", "fn b() {}\n"), ("sub/c.rs", "")]);
        let window = open(&folder.root, cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let revision = |cx: &mut VisualTestContext| window.update(cx, |workspace, _, cx| workspace.project.read(cx).revision()).unwrap();
        let files = |cx: &mut VisualTestContext| {
            let files = window.update(cx, |workspace, _, cx| workspace.project.read(cx).files()).unwrap();
            files.iter().map(|file| file.display().to_string()).collect::<Vec<String>>()
        };
        for name in ["b.rs", "a.rs"] {
            window.update(&mut cx, |workspace, window, cx| workspace.open_path(&folder.path(name), window, cx)).unwrap();
        }
        window.update(&mut cx, |_, window, _| window.activate_window()).unwrap();
        cx.run_until_parked();
        a_moment_passes(&mut cx);

        // With nothing changed, looking at the disk changes nothing.
        let before = revision(&mut cx);
        a_moment_passes(&mut cx);
        a_moment_passes(&mut cx);
        assert_eq!(revision(&mut cx), before);

        // A file written to by something else is read again within a moment.
        folder.write("a.rs", "fn changed() {}\n");
        a_moment_passes(&mut cx);
        assert_eq!(file_text(window, &mut cx), "fn changed() {}\n");
        assert_eq!(tabs(window, &mut cx), ["b.rs", "[a.rs]"]);
        // A file written to with what it already said is taken note of
        // once, not read again every time.
        a_moment_passes(&mut cx);
        folder.write("a.rs", "fn changed() {}\n");
        let before = revision(&mut cx);
        a_moment_passes(&mut cx);
        let after = revision(&mut cx);
        assert!(after > before);
        a_moment_passes(&mut cx);
        a_moment_passes(&mut cx);
        assert_eq!(revision(&mut cx), after);

        // A file made in a folder shows up in the list of files, and so
        // does one that is removed.
        folder.write("sub/d.rs", "");
        a_moment_passes(&mut cx);
        assert_eq!(files(&mut cx), ["a.rs", "b.rs", "sub/c.rs", "sub/d.rs"]);
        a_moment_passes(&mut cx);
        a_moment_passes(&mut cx);
        a_moment_passes(&mut cx);
        std::fs::remove_file(folder.path("sub/c.rs")).unwrap();
        a_moment_passes(&mut cx);
        assert_eq!(files(&mut cx), ["a.rs", "b.rs", "sub/d.rs"]);

        // Unsaved changes are never replaced by what is on disk: the user
        // is told, once, and asked when the file is saved.
        cx.simulate_input("mine ");
        folder.write("a.rs", "theirs\n");
        a_moment_passes(&mut cx);
        assert_eq!(file_text(window, &mut cx), "mine fn changed() {}\n");
        assert_eq!(error_of(window, &mut cx).unwrap(), "a.rs has changed on disk while it has unsaved changes here. Saving it will ask which to keep.");
        window.update(&mut cx, |workspace, _, _| workspace.error = None).unwrap();
        a_moment_passes(&mut cx);
        assert_eq!(error_of(window, &mut cx), None);
        // Saving everything leaves that file for its own question.
        let saved = window.update(&mut cx, |workspace, _, cx| workspace.save_all_tabs(cx)).unwrap();
        assert!(!saved);
        assert!(error_of(window, &mut cx).unwrap().ends_with("a.rs has changed on disk: save it on its own to say which text to keep."));
        assert_eq!(folder.read("a.rs"), "theirs\n");
        cx.simulate_keystrokes("cmd-s");
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        assert_eq!(folder.read("a.rs"), "theirs\n");
        assert_eq!(tabs(window, &mut cx), ["b.rs", "[a.rs*]"]);
        cx.simulate_keystrokes("cmd-s");
        cx.simulate_prompt_answer("Overwrite");
        cx.run_until_parked();
        assert_eq!(folder.read("a.rs"), "mine fn changed() {}\n");
        assert_eq!(tabs(window, &mut cx), ["b.rs", "[a.rs]"]);
        // What was saved here is not a change by something else.
        a_moment_passes(&mut cx);
        cx.simulate_input("more ");
        cx.simulate_keystrokes("cmd-s");
        assert!(!cx.has_pending_prompt());
        assert_eq!(folder.read("a.rs"), "mine more fn changed() {}\n");

        // The other answer takes the file as it is on disk.
        cx.simulate_input("mine ");
        folder.write("a.rs", "theirs again\n");
        cx.simulate_keystrokes("cmd-s");
        cx.simulate_prompt_answer("Reload from Disk");
        cx.run_until_parked();
        assert_eq!(file_text(window, &mut cx), "theirs again\n");
        assert_eq!(tabs(window, &mut cx), ["b.rs", "[a.rs]"]);
        assert_eq!(folder.read("a.rs"), "theirs again\n");

        // A window that is not the one in front leaves the disk alone
        // until it comes to the front again.
        cx.deactivate_window();
        folder.write("a.rs", "while away\n");
        a_moment_passes(&mut cx);
        assert_eq!(file_text(window, &mut cx), "theirs again\n");
        window.update(&mut cx, |_, window, _| window.activate_window()).unwrap();
        cx.run_until_parked();
        assert_eq!(file_text(window, &mut cx), "while away\n");
    }

    #[gpui::test]
    fn files_are_saved_on_their_own_when_that_is_asked_for(cx: &mut TestAppContext) {
        let folder = TempProject::new(&[("a.rs", ""), ("b.rs", "")]);
        let state = TempProject::new(&[("settings.json", "{}")]);
        let window = open(&folder.root, cx);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|_, cx| cx.set_global(SettingsFile(state.path("settings.json"))));
        window.update(&mut cx, |workspace, window, cx| workspace.open_path(&folder.path("a.rs"), window, cx)).unwrap();
        window.update(&mut cx, |_, window, _| window.activate_window()).unwrap();
        cx.run_until_parked();

        // Not unless it is asked for.
        cx.simulate_input("a  ");
        a_moment_passes(&mut cx);
        a_moment_passes(&mut cx);
        assert_eq!((folder.read("a.rs").as_str(), tabs(window, &mut cx)), ("", vec!["[a.rs*]".to_string()]));

        cx.update(|_, cx| cx.set_global(Settings { auto_save: true, ..Settings::default() }));
        // A text still being typed is left alone; one left alone for a
        // moment is written as it is, blanks at the ends of lines and all.
        cx.simulate_input("b  ");
        a_moment_passes(&mut cx);
        assert_eq!(folder.read("a.rs"), "");
        a_moment_passes(&mut cx);
        assert_eq!(folder.read("a.rs"), "a  b  ");
        assert_eq!(tabs(window, &mut cx), ["[a.rs]"]);
        // A save that is asked for tidies as before.
        cx.simulate_input("c  ");
        cx.simulate_keystrokes("cmd-s");
        assert_eq!(folder.read("a.rs"), "a  b  c\n");
        // Turning to another window saves at once: what is run there is to
        // find the file as it is here.
        cx.simulate_input("d ");
        cx.deactivate_window();
        assert_eq!(folder.read("a.rs"), "a  b  c\nd ");
        assert_eq!(tabs(window, &mut cx), ["[a.rs]"]);
        window.update(&mut cx, |_, window, _| window.activate_window()).unwrap();
        cx.run_until_parked();

        // A file changed by something else is not written over, a tab
        // without a name has nowhere to go, and the settings take effect
        // only when they are saved by hand.
        cx.simulate_input("mine ");
        folder.write("a.rs", "theirs\n");
        cx.simulate_keystrokes("cmd-n");
        cx.simulate_input("notes");
        window.update(&mut cx, |workspace, window, cx| workspace.open_path(&state.path("settings.json"), window, cx)).unwrap();
        cx.simulate_input(" ");
        for _ in 0..3 {
            a_moment_passes(&mut cx);
        }
        assert_eq!(tabs(window, &mut cx), ["a.rs*", "untitled*", "[settings.json*]"]);
        assert_eq!((folder.read("a.rs"), state.read("settings.json")), ("theirs\n".to_string(), "{}".to_string()));
    }
}
