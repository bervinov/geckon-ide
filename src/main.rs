//! geckon: a fast, AI-first code editor built on GPUI.
//!
//! Usage: `geckon [FILE | FOLDER]`.

mod ai;
mod ai_completion;
mod ai_panel;
mod buffer;
mod command;
mod display;
mod editor;
mod edits;
mod file_tree;
mod find_bar;
mod git;
mod inline_edit;
mod keychain;
mod language_servers;
mod lsp;
mod picker;
mod project;
mod search;
mod search_panel;
mod session;
mod settings;
mod syntax;
mod terminal;
mod tools;
mod workspace;

use std::path::PathBuf;

use futures::StreamExt;

use gpui::{
    App, Application, Bounds, Menu, MenuItem, TitlebarOptions, WindowBounds, WindowOptions,
    prelude::*, px, size,
};

use workspace::Workspace;

fn main() {
    let path = std::env::args_os().nth(1).map(PathBuf::from);

    // Files and folders opened from the Finder, or dropped on the Dock icon,
    // arrive as addresses rather than as arguments, possibly before the
    // window exists. They wait in a queue for it.
    let (opened, mut to_open) = futures::channel::mpsc::unbounded::<Vec<String>>();
    let app = Application::new();
    app.on_open_urls(move |urls| {
        opened.unbounded_send(urls).ok();
    });

    app.run(move |cx: &mut App| {
        editor::bind_keys(cx);
        terminal::bind_keys(cx);
        workspace::bind_keys(cx);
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
        if let Some(file) = settings::default_file() {
            // A settings file that cannot be read leaves the defaults in force;
            // opening it from the menu shows what is wrong with it.
            let (settings, _) = settings::Settings::load(&file);
            settings.apply(cx);
            cx.set_global(settings::SettingsFile(file));
        }

        let bounds = Bounds::centered(None, size(px(1100.), px(720.)), cx);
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
                cx.new(|cx| Workspace::with_session(path, session::default_file(), window, cx))
            },
        )
        .expect("failed to open the main window");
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

fn menus() -> Vec<Menu> {
    vec![
        Menu {
            name: "geckon".into(),
            items: vec![
                MenuItem::action("Settings…", workspace::OpenSettings),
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
                MenuItem::action("File Tree", workspace::ToggleFileTree),
                MenuItem::action("AI Panel", workspace::ToggleAiPanel),
                MenuItem::action("Terminal", workspace::ToggleTerminal),
                MenuItem::separator(),
                MenuItem::action("Go to File…", workspace::QuickOpen),
                MenuItem::action("Go to Line…", workspace::GoToLine),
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
    ]
}
