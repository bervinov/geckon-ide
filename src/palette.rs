//! The command palette (Cmd-Shift-P): everything geckon can be told to do,
//! found by a few letters of its name and shown with the keys that do the
//! same, so that a command need not be remembered to be used, and its keys
//! are learnt along the way.

use gpui::{Action, App, Keystroke};

use crate::{editor, workspace};

/// Something geckon can be told to do.
pub struct Command {
    /// What the palette calls it.
    pub name: &'static str,
    make: fn() -> Box<dyn Action>,
}

impl Command {
    /// The action that carries the command out, to be given to the window.
    pub fn action(&self) -> Box<dyn Action> {
        (self.make)()
    }

    /// The keys that do the same, as a Mac writes them, or nothing if the
    /// command has none.
    pub fn keys(&self, cx: &App) -> String {
        keys_for(self.action().as_ref(), cx)
    }
}

/// The keys bound to `action`, as a Mac writes them, or nothing.
pub fn keys_for(action: &dyn Action, cx: &App) -> String {
    let keymap = cx.key_bindings();
    let keymap = keymap.borrow();
    // The binding given first is the one the menus show.
    let Some(binding) = keymap.bindings_for_action(action).next() else {
        return String::new();
    };
    let keys: Vec<String> = binding.keystrokes().iter().map(|keys| keys_label(keys.inner())).collect();
    keys.join(" ")
}

/// A keystroke as a Mac writes it: the modifiers in the order Control,
/// Option, Shift, Command, then the key.
pub fn keys_label(keystroke: &Keystroke) -> String {
    let mut label = String::new();
    let modifiers = [
        (keystroke.modifiers.control, '⌃'),
        (keystroke.modifiers.alt, '⌥'),
        (keystroke.modifiers.shift, '⇧'),
        (keystroke.modifiers.platform, '⌘'),
    ];
    label.extend(modifiers.into_iter().filter(|(held, _)| *held).map(|(_, sign)| sign));
    label.push_str(&match keystroke.key.as_str() {
        "enter" => "↩".to_string(),
        "escape" => "⎋".to_string(),
        "tab" => "⇥".to_string(),
        "backspace" => "⌫".to_string(),
        "delete" => "⌦".to_string(),
        "space" => "Space".to_string(),
        "left" => "←".to_string(),
        "right" => "→".to_string(),
        "up" => "↑".to_string(),
        "down" => "↓".to_string(),
        "pageup" => "⇞".to_string(),
        "pagedown" => "⇟".to_string(),
        "home" => "↖".to_string(),
        "end" => "↘".to_string(),
        key => key.to_uppercase(),
    });
    label
}

/// Every command, in the order the palette lists them before anything is
/// typed: by what they are about, as the menus are.
pub fn commands() -> Vec<Command> {
    macro_rules! commands {
        ($($name:literal => $action:expr,)*) => {
            vec![$(Command { name: $name, make: || Box::new($action) }),*]
        };
    }
    commands![
        "New File" => workspace::NewFile,
        "Open File…" => workspace::OpenFile,
        "Open Folder…" => workspace::OpenFolder,
        "Open Recent Folder…" => workspace::OpenRecent,
        "Save" => workspace::Save,
        "Save As…" => workspace::SaveAs,
        "Save All" => workspace::SaveAll,
        "Close Tab" => workspace::CloseTab,
        "Move Tab to Other Pane" => workspace::MoveTabToOtherPane,
        "Focus Other Pane" => workspace::FocusOtherPane,
        "Join Panes" => workspace::JoinPanes,
        "Next Tab" => workspace::NextTab,
        "Previous Tab" => workspace::PreviousTab,
        "Go to File…" => workspace::QuickOpen,
        "Go to Line…" => workspace::GoToLine,
        "Go to Symbol in File…" => workspace::GoToSymbol,
        "Review Assistant's Changes" => workspace::ReviewChanges,
        "Go to Symbol in Project…" => workspace::FindSymbol,
        "Go to Definition" => editor::GoToDefinition,
        "Find References" => workspace::FindReferences,
        "Go Back" => workspace::GoBack,
        "Find…" => workspace::Find,
        "Find and Replace…" => workspace::FindAndReplace,
        "Find Next" => workspace::FindNext,
        "Find Previous" => workspace::FindPrevious,
        "Find in Files…" => workspace::FindInFiles,
        "Edit with AI…" => workspace::InlineEdit,
        "Fix Problem with AI" => workspace::FixWithAi,
        "Quick Fix…" => workspace::QuickFix,
        "Rename Symbol…" => workspace::RenameSymbol,
        "Format Document" => editor::FormatDocument,
        "Show Completions" => editor::ShowCompletions,
        "Show Documentation" => editor::ShowHover,
        "Next Problem" => editor::NextProblem,
        "Previous Problem" => editor::PreviousProblem,
        "Toggle Comment" => editor::ToggleComment,
        "Duplicate Line" => editor::DuplicateLine,
        "Delete Line" => editor::DeleteLine,
        "Move Line Up" => editor::MoveLineUp,
        "Move Line Down" => editor::MoveLineDown,
        "Select All" => editor::SelectAll,
        "Select Next Occurrence" => editor::SelectNextOccurrence,
        "Select All Occurrences" => editor::SelectAllOccurrences,
        "Add Cursor Above" => editor::AddCursorAbove,
        "Add Cursor Below" => editor::AddCursorBelow,
        "Fold" => editor::Fold,
        "Unfold" => editor::Unfold,
        "Fold All" => editor::FoldAll,
        "Unfold All" => editor::UnfoldAll,
        "Undo" => editor::Undo,
        "Redo" => editor::Redo,
        "Next Change" => editor::NextChange,
        "Previous Change" => editor::PreviousChange,
        "Show Change" => editor::PeekChange,
        "Revert Change" => editor::RevertChange,
        "Show Source Control" => workspace::ShowChanges,
        "Show Problems" => workspace::ShowProblems,
        "Show Tests" => workspace::ShowTests,
        "Run Tests" => workspace::RunTests,
        "Run Test at Cursor" => workspace::RunTestAtCursor,
        "Stop Tests" => workspace::StopTests,
        "Git: Show Changes in File" => workspace::ShowFileChanges,
        "Git: Switch Branch" => workspace::SwitchBranch,
        "Git: New Branch" => workspace::NewBranch,
        "Git: Pull" => workspace::GitPull,
        "Git: Push" => workspace::GitPush,
        "Git: Fetch" => workspace::GitFetch,
        "Git: Branch History" => workspace::ShowHistory,
        "Git: Branch Graph" => workspace::ShowGraph,
        "Git: Rebase onto Branch" => workspace::RebaseOntoBranch,
        "Git: Interactive Rebase" => workspace::InteractiveRebase,
        "Git: Continue Rebase" => workspace::ContinueRebase,
        "Git: Abort Rebase" => workspace::AbortRebase,
        "Git: File History" => workspace::ShowFileHistory,
        "Git: Stash Changes" => workspace::StashChanges,
        "Git: Unstash" => workspace::Unstash,
        "Git: Next Conflict" => workspace::NextConflict,
        "Git: Take Ours" => workspace::TakeOurs,
        "Git: Take Theirs" => workspace::TakeTheirs,
        "Git: Take Both" => workspace::TakeBoth,
        "Git: Abort Merge" => workspace::AbortMerge,
        "Debug: Show Debugger" => workspace::ShowDebug,
        "Debug: Start or Continue" => workspace::StartDebugging,
        "Debug: Pause" => workspace::PauseDebugging,
        "Debug: Restart" => workspace::RestartDebugging,
        "Debug: Stop" => workspace::StopDebugging,
        "Debug: Step Over" => workspace::StepOver,
        "Debug: Step Into" => workspace::StepInto,
        "Debug: Step Out" => workspace::StepOut,
        "Debug: Run to Cursor" => workspace::RunToCursor,
        "Debug: Toggle Breakpoint" => workspace::ToggleBreakpoint,
        "Debug: Breakpoint Condition" => workspace::EditBreakpointCondition,
        "Debug: Breakpoint Hit Count" => workspace::EditBreakpointHits,
        "Debug: Stop on Panics and Errors (On or Off)" => workspace::ToggleStopOnErrors,
        "Debug: Choose What to Debug" => workspace::ChooseDebugTarget,
        "Debug: Open Configurations" => workspace::OpenDebugConfigurations,
        "Toggle File Tree" => workspace::ToggleFileTree,
        "Toggle AI Panel" => workspace::ToggleAiPanel,
        "Toggle Terminal" => workspace::ToggleTerminal,
        "Bigger Text" => workspace::ZoomIn,
        "Smaller Text" => workspace::ZoomOut,
        "Usual Text Size" => workspace::ZoomReset,
        "Toggle Line Wrap" => workspace::ToggleSoftWrap,
        "Toggle Inlay Hints" => workspace::ToggleInlayHints,
        "Switch Theme" => workspace::SwitchTheme,
        "Open Settings" => workspace::OpenSettings,
        "Open Settings File" => workspace::OpenSettingsFile,
        "Open Keyboard Shortcuts" => workspace::OpenKeys,
        "Open Snippets" => workspace::OpenSnippets,
        "Open MCP Servers" => workspace::OpenMcpServers,
        "Open Crash Log" => workspace::OpenCrashLog,
        "Quit geckon" => workspace::Quit,
    ]
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn keys_are_written_as_a_mac_writes_them() {
        let label = |keys: &str| keys_label(&Keystroke::parse(keys).unwrap());
        assert_eq!(label("cmd-shift-p"), "⇧⌘P");
        assert_eq!(label("ctrl-alt-shift-cmd-left"), "⌃⌥⇧⌘←");
        assert_eq!(label("f12"), "F12");
        assert_eq!(label("cmd-,"), "⌘,");
        assert_eq!(label("shift-enter"), "⇧↩");
    }

    #[test]
    fn every_command_has_a_name_of_its_own() {
        let commands = commands();
        let names: HashSet<&str> = commands.iter().map(|command| command.name).collect();
        assert_eq!(names.len(), commands.len());
        assert!(names.iter().all(|name| !name.trim().is_empty()));
    }
}
