//! geckon: a fast, AI-first code editor built on GPUI.
//!
//! Usage: `geckon [FILE | FOLDER]`.

mod ai;
mod ai_completion;
mod ai_panel;
mod bench;
mod buffer;
mod changes_panel;
mod command;
mod crash;
mod debug_panel;
mod debugger;
mod diff_view;
mod display;
mod editor;
mod edits;
mod file_tree;
mod find_bar;
mod frame_log;
mod git;
mod graph;
mod graph_view;
mod inline_edit;
mod keychain;
mod keys;
mod language_servers;
mod lsp;
mod mcp;
#[cfg(test)]
mod measure;
mod palette;
mod picker;
mod problems_panel;
mod tests_panel;
mod pictures;
mod project;
mod rebase_view;
mod recovery;
mod rules;
mod search;
mod search_panel;
mod session;
mod settings;
mod snippets;
mod settings_view;
mod startup_log;
mod syntax;
mod terminal;
mod test_runs;
mod theme;
mod timing;
mod tidy;
mod tools;
mod watcher;
mod workspace;

use std::path::{Path, PathBuf};

use futures::StreamExt;

use gpui::{
    App, Application, Bounds, Menu, MenuItem, TitlebarOptions, WindowBounds, WindowOptions,
    prelude::*, px, size,
};

use workspace::Workspace;

fn main() {
    startup_log::start();
    frame_log::start();
    // Before anything that could go wrong: a crash is worth a line in the log.
    if let Some(session) = session::default_file() {
        crash::install(crash::log_beside(&session));
    }
    let path = std::env::args_os().nth(1).map(PathBuf::from);
    warm_syntax(path.as_deref());

    // Files and folders opened from the Finder, or dropped on the Dock icon,
    // arrive as addresses rather than as arguments, possibly before the
    // window exists. They wait in a queue for it.
    let (opened, mut to_open) = futures::channel::mpsc::unbounded::<Vec<String>>();
    let app = Application::new();
    startup_log::mark("app made");
    warm_fonts(&app);
    app.on_open_urls(move |urls| {
        opened.unbounded_send(urls).ok();
    });

    app.run(move |cx: &mut App| {
        startup_log::mark("app launched");
        keys::bind_usual(cx);
        // The workspace handles Quit first so it can ask about unsaved changes;
        // this handler is the fallback when no window is open.
        cx.on_action(|_: &workspace::Quit, cx| cx.quit());
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.set_menus(menus());
        startup_log::mark("menus set");
        if let Some(file) = settings::default_file() {
            // A settings file that cannot be read leaves the defaults in force;
            // opening it from the menu shows what is wrong with it.
            let (settings, _) = settings::Settings::load(&file);
            settings.apply(cx);
            startup_log::mark("settings and theme");
            // The user's own keys are beside the settings. What is wrong
            // with them shows when the file is opened and saved.
            let file = settings::SettingsFile(file);
            keys::load(&file.keys(), cx);
            snippets::load(&file.snippets(), cx);
            cx.set_global(file);
            startup_log::mark("keys read");
        }

        // A trial of the assistant has no window: it works through its
        // jobs, writes its report and quits.
        if let Some(folder) = ai_panel::trial::asked() {
            ai_panel::trial::start(folder, cx);
            return;
        }

        let window_size = bench::window_size().unwrap_or(size(px(1100.), px(720.)));
        let bounds = Bounds::centered(None, window_size, cx);
        startup_log::mark("window opening");
        let window = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("geckon".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            |window, cx| {
                startup_log::mark("window made");
                cx.new(|cx| {
                    let mut workspace = Workspace::with_session(path, session::default_file(), window, cx);
                    bench::start(&mut workspace, window, cx);
                    startup_log::mark("workspace made");
                    workspace
                })
            },
        )
        .expect("failed to open the main window");
        startup_log::mark("first frame laid out");
        // The file in front has taken its tree, if it was the file parsed.
        syntax::stop_parsing_ahead();
        startup_log::finish_when_shown(cx);
        cx.activate(true);
        cx.spawn(async move |cx| {
            while let Some(urls) = to_open.next().await {
                let paths: Vec<PathBuf> = urls.iter().filter_map(|url| lsp::uri_to_path(url)).collect();
                let shown = window.update(cx, |workspace, window, cx| {
                    for path in &paths {
                        workspace.open_from_outside(path, window, cx);
                    }
                    cx.activate(true);
                });
                if shown.is_err() {
                    break;
                }
            }
        })
        .detach();
    });
}

/// Loads the fonts the first frame is drawn with on a thread of its own,
/// while AppKit gets the application going on the main thread. Loading them
/// there, in the middle of laying out the first frame, took 3 to 4 ms of the
/// launch. Each is then used once to lay out and draw the printable ASCII
/// characters, the drawings thrown away, which reads the rest of what the
/// system needs of the font: that took another 1 to 2 ms of the first
/// frame. The code's font is the one the settings name, read here again
/// because the main thread reads them only later.
fn warm_fonts(app: &Application) {
    let text_system = app.text_system();
    let settings = settings::default_file().map(|file| settings::Settings::load(&file).0);
    let code_font = settings.as_ref().map(|settings| settings.font_family.clone());
    let code_size = settings.map_or(13., |settings| settings.font_size);
    std::thread::Builder::new()
        .name("fonts".into())
        .spawn(move || {
            let families = fonts_of_first_frame(code_font);
            for family in &families {
                text_system.resolve_font(&gpui::font(family.clone()));
            }
            startup_log::mark("fonts loaded");
            // The panels' text is 12 and 13 points. A Retina display draws
            // at twice the points; another scale costs only what it did.
            let mut sizes = vec![12., 13.];
            if !sizes.contains(&code_size) {
                sizes.push(code_size);
            }
            for family in &families {
                for &size in &sizes {
                    text_system.warm_up(&gpui::font(family.clone()), gpui::px(size), 2., WARM_TEXT);
                }
            }
            startup_log::mark("fonts warmed");
        })
        .ok();
}

/// The printable ASCII characters, which most of the first frame is.
const WARM_TEXT: &str = " !\"#$%&'()*+,-./0123456789:;<=>?@ABCDEFGHIJKLMNOPQRSTUVWXYZ[\\]^_`abcdefghijklmnopqrstuvwxyz{|}~";

/// Gets the syntax of the files the window opens with ready on a thread of
/// its own, while AppKit gets the application going on the main thread:
/// the one asked for, or else the tabs the session brings back. The file in
/// front is parsed here, for its buffer to take the tree, and the highlight
/// query of each file's language compiled. The main thread would otherwise
/// do both in the middle of making the first frame, some 20 ms for a file of
/// several thousand lines and 8 ms for Rust's query. A query that is being
/// compiled here when it is wanted there is waited for, not compiled twice;
/// a tree not ready in time is parsed there again.
fn warm_syntax(path: Option<&Path>) {
    let path = path.map(Path::to_path_buf);
    let session = session::default_file();
    std::thread::Builder::new()
        .name("syntax".into())
        .spawn(move || {
            let (front, rest) = match path {
                Some(path) => (Some(path), Vec::new()),
                None => match session.as_deref().and_then(session::Session::load) {
                    Some(session) => (session.active, session.tabs.into_iter().chain(session.beside).collect()),
                    None => (None, Vec::new()),
                },
            };
            if front.as_deref().is_some_and(syntax::parse_ahead) {
                startup_log::mark("front file parsed");
            }
            for file in rest {
                if let Some(language) = syntax::Language::for_path(&file) {
                    language.load_ahead();
                }
            }
            startup_log::mark("languages loaded");
        })
        .ok();
}

/// The families the first frame is drawn with: GPUI's own for the panels,
/// Menlo for the panels' code, and the code font the settings name.
fn fonts_of_first_frame(code_font: Option<String>) -> Vec<String> {
    let mut families = vec![".SystemUIFont".to_string(), "Menlo".to_string()];
    if let Some(family) = code_font.filter(|family| !families.contains(family)) {
        families.push(family);
    }
    families
}

fn menus() -> Vec<Menu> {
    vec![
        Menu {
            name: "geckon".into(),
            items: vec![
                MenuItem::action("Settings…", workspace::OpenSettings),
                MenuItem::action("Keyboard Shortcuts…", workspace::OpenKeys),
                MenuItem::action("Snippets…", workspace::OpenSnippets),
                MenuItem::action("MCP Servers…", workspace::OpenMcpServers),
                MenuItem::separator(),
                MenuItem::action("Quit geckon", workspace::Quit),
            ],
        },
        Menu {
            name: "File".into(),
            items: vec![
                MenuItem::action("New File", workspace::NewFile),
                MenuItem::action("Open…", workspace::OpenFile),
                MenuItem::action("Open Folder…", workspace::OpenFolder),
                MenuItem::action("Open Recent…", workspace::OpenRecent),
                MenuItem::separator(),
                MenuItem::action("Save", workspace::Save),
                MenuItem::action("Save As…", workspace::SaveAs),
                MenuItem::action("Save All", workspace::SaveAll),
                MenuItem::separator(),
                MenuItem::action("Close Tab", workspace::CloseTab),
            ],
        },
        Menu {
            name: "Edit".into(),
            items: vec![
                MenuItem::action("Undo", editor::Undo),
                MenuItem::action("Redo", editor::Redo),
                MenuItem::separator(),
                MenuItem::action("Cut", editor::Cut),
                MenuItem::action("Copy", editor::Copy),
                MenuItem::action("Paste", editor::Paste),
                MenuItem::action("Select All", editor::SelectAll),
                MenuItem::action("Select Next Occurrence", editor::SelectNextOccurrence),
                MenuItem::action("Select All Occurrences", editor::SelectAllOccurrences),
                MenuItem::action("Add Cursor Above", editor::AddCursorAbove),
                MenuItem::action("Add Cursor Below", editor::AddCursorBelow),
                MenuItem::separator(),
                MenuItem::action("Fold", editor::Fold),
                MenuItem::action("Unfold", editor::Unfold),
                MenuItem::action("Fold All", editor::FoldAll),
                MenuItem::action("Unfold All", editor::UnfoldAll),
                MenuItem::separator(),
                MenuItem::action("Edit with AI…", workspace::InlineEdit),
                MenuItem::action("Quick Fix…", workspace::QuickFix),
                MenuItem::action("Fix Problem with AI", workspace::FixWithAi),
                MenuItem::action("Rename Symbol…", workspace::RenameSymbol),
                MenuItem::action("Format Document", editor::FormatDocument),
                MenuItem::separator(),
                MenuItem::action("Toggle Comment", editor::ToggleComment),
                MenuItem::action("Duplicate Line", editor::DuplicateLine),
                MenuItem::action("Delete Line", editor::DeleteLine),
                MenuItem::action("Move Line Up", editor::MoveLineUp),
                MenuItem::action("Move Line Down", editor::MoveLineDown),
                MenuItem::separator(),
                MenuItem::action("Find…", workspace::Find),
                MenuItem::action("Find and Replace…", workspace::FindAndReplace),
                MenuItem::action("Find Next", workspace::FindNext),
                MenuItem::action("Find Previous", workspace::FindPrevious),
                MenuItem::action("Find in Files…", workspace::FindInFiles),
            ],
        },
        Menu {
            name: "View".into(),
            items: vec![
                MenuItem::action("Bigger Text", workspace::ZoomIn),
                MenuItem::action("Smaller Text", workspace::ZoomOut),
                MenuItem::action("Usual Text Size", workspace::ZoomReset),
                MenuItem::action("Wrap Long Lines", workspace::ToggleSoftWrap),
                MenuItem::action("Show or Hide Inlay Hints", workspace::ToggleInlayHints),
                MenuItem::action("Switch Theme", workspace::SwitchTheme),
                MenuItem::separator(),
                MenuItem::action("Command Palette…", workspace::CommandPalette),
                MenuItem::separator(),
                MenuItem::action("File Tree", workspace::ToggleFileTree),
                MenuItem::action("AI Panel", workspace::ToggleAiPanel),
                MenuItem::action("Terminal", workspace::ToggleTerminal),
                MenuItem::action("Source Control", workspace::ShowChanges),
                MenuItem::action("Problems", workspace::ShowProblems),
                MenuItem::action("Tests", workspace::ShowTests),
                MenuItem::separator(),
                MenuItem::action("Move Tab to Other Pane", workspace::MoveTabToOtherPane),
                MenuItem::action("Focus Other Pane", workspace::FocusOtherPane),
                MenuItem::action("Join Panes", workspace::JoinPanes),
                MenuItem::separator(),
                MenuItem::action("Go to File…", workspace::QuickOpen),
                MenuItem::action("Go to Line…", workspace::GoToLine),
                MenuItem::action("Go to Symbol in File…", workspace::GoToSymbol),
                MenuItem::action("Go to Symbol in Project…", workspace::FindSymbol),
                MenuItem::action("Go to Definition", editor::GoToDefinition),
                MenuItem::action("Find References", workspace::FindReferences),
                MenuItem::action("Go Back", workspace::GoBack),
                MenuItem::action("Next Problem", editor::NextProblem),
                MenuItem::action("Previous Problem", editor::PreviousProblem),
                MenuItem::separator(),
                MenuItem::action("Next Tab", workspace::NextTab),
                MenuItem::action("Previous Tab", workspace::PreviousTab),
            ],
        },
        Menu {
            name: "Git".into(),
            items: vec![
                MenuItem::action("Show Source Control", workspace::ShowChanges),
                MenuItem::action("Show Changes in File", workspace::ShowFileChanges),
                MenuItem::separator(),
                MenuItem::action("Switch Branch…", workspace::SwitchBranch),
                MenuItem::action("New Branch…", workspace::NewBranch),
                MenuItem::separator(),
                MenuItem::action("Branch Graph", workspace::ShowGraph),
                MenuItem::action("Rebase onto Branch…", workspace::RebaseOntoBranch),
                MenuItem::action("Interactive Rebase…", workspace::InteractiveRebase),
                MenuItem::action("Continue Rebase", workspace::ContinueRebase),
                MenuItem::action("Give Up Rebase", workspace::AbortRebase),
                MenuItem::separator(),
                MenuItem::action("Pull", workspace::GitPull),
                MenuItem::action("Push", workspace::GitPush),
                MenuItem::action("Fetch", workspace::GitFetch),
            ],
        },
        Menu {
            name: "Debug".into(),
            items: vec![
                MenuItem::action("Start or Continue", workspace::StartDebugging),
                MenuItem::action("Pause", workspace::PauseDebugging),
                MenuItem::action("Restart", workspace::RestartDebugging),
                MenuItem::action("Stop", workspace::StopDebugging),
                MenuItem::separator(),
                MenuItem::action("Step Over", workspace::StepOver),
                MenuItem::action("Step Into", workspace::StepInto),
                MenuItem::action("Step Out", workspace::StepOut),
                MenuItem::action("Run to Cursor", workspace::RunToCursor),
                MenuItem::separator(),
                MenuItem::action("Toggle Breakpoint", workspace::ToggleBreakpoint),
                MenuItem::action("Breakpoint Condition…", workspace::EditBreakpointCondition),
                MenuItem::action("Breakpoint Hit Count…", workspace::EditBreakpointHits),
                MenuItem::action("Stop on Panics and Errors", workspace::ToggleStopOnErrors),
                MenuItem::separator(),
                MenuItem::action("Choose What to Debug…", workspace::ChooseDebugTarget),
                MenuItem::action("Configurations…", workspace::OpenDebugConfigurations),
                MenuItem::action("Show Debugger", workspace::ShowDebug),
                MenuItem::separator(),
                MenuItem::action("Run Tests", workspace::RunTests),
                MenuItem::action("Run Test at Cursor", workspace::RunTestAtCursor),
                MenuItem::action("Stop Tests", workspace::StopTests),
            ],
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fonts_warmed_are_those_of_the_panels_and_the_code() {
        assert_eq!(fonts_of_first_frame(None), [".SystemUIFont", "Menlo"]);
        assert_eq!(fonts_of_first_frame(Some("Menlo".into())), [".SystemUIFont", "Menlo"]);
        assert_eq!(fonts_of_first_frame(Some("Iosevka".into())), [".SystemUIFont", "Menlo", "Iosevka"]);
    }
}
