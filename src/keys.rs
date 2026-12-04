//! The user's own keys: a file beside the settings that gives commands
//! other keys than the ones they come with. It is read at startup and
//! again whenever it is saved from inside the editor.
//!
//! The file is a JSON list. Each entry names a command, by the name the
//! command palette lists it under, and the keys that are to run it:
//!
//! ```json
//! [
//!   {"command": "Duplicate Line", "keys": "cmd-alt-d"},
//!   {"command": "Toggle Terminal", "keys": ""}
//! ]
//! ```
//!
//! What the file says goes. A command named in it has only the keys given
//! there, so its usual ones stop working; keys given to a command are taken
//! from whichever command had them. That way there is never a question of
//! which of two commands a key runs, and the menus and the palette show
//! the keys that work.

use std::path::Path;

use gpui::{App, DummyKeyboardMapper, KeyBinding, Keystroke};
use serde_json::Value;

use crate::palette;
use crate::{editor, terminal, workspace};

/// What the file holds when geckon writes it out for the first time.
pub const STARTER: &str = "\
// Your own keys for geckon's commands. Saving this file puts them in force.
//
// Each entry names a command, as the command palette (Cmd-Shift-P) lists it,
// and the keys that are to run it:
//
//   {\"command\": \"Duplicate Line\", \"keys\": \"cmd-alt-d\"}
//
// A command named here has only the keys given here: its usual ones stop
// working, and keys given to it are taken from whichever command had them.
// Name a command twice to give it two sets of keys; give it \"\" to leave it
// with none. Keys are written like cmd-shift-p, ctrl-alt-left or f5, and
// \"cmd-k cmd-s\" means one after the other.
[
]
";

/// One entry of the file that could be understood.
#[derive(Debug, PartialEq)]
pub struct Entry {
    /// The place of the command among `palette::commands()`.
    pub command: usize,
    /// The keys it is to have; `None` leaves it without any.
    pub keys: Option<String>,
}

/// The keys every command comes with. Of two commands with the same keys
/// the one bound last is run, so the keys of the whole window come first:
/// those of the text and of the terminal then win where they apply.
pub fn bind_usual(cx: &mut App) {
    workspace::bind_keys(cx);
    editor::bind_keys(cx);
    terminal::bind_keys(cx);
}

/// A command's name as it is compared: without regard to case, or to the
/// dots some names end in.
fn plain(name: &str) -> String {
    name.trim().trim_end_matches('…').trim_end_matches("...").trim().to_lowercase()
}

/// Whether `key` names a key there is: a single character, or one of the
/// keys that go by a word.
fn is_key(key: &str) -> bool {
    const NAMED: [&str; 15] = ["enter", "escape", "tab", "space", "backspace", "delete", "left", "right", "up", "down", "home", "end", "pageup", "pagedown", "insert"];
    let is_function = key.strip_prefix('f').and_then(|number| number.parse::<u8>().ok()).is_some_and(|number| (1..=35).contains(&number));
    key.chars().count() == 1 || NAMED.contains(&key) || is_function
}

/// Checks keys as the file writes them, and gives them back tidied; the
/// error says what is wrong with them.
fn keys_of(written: &str) -> Result<String, String> {
    let mut keys = Vec::new();
    for stroke in written.split_whitespace() {
        let parsed = Keystroke::parse(stroke).ok().filter(|keystroke| is_key(&keystroke.key));
        if parsed.is_none() {
            return Err(format!("\"{stroke}\" is not a key: keys are written like cmd-shift-p, ctrl-alt-left or f5"));
        }
        keys.push(stroke.to_lowercase());
    }
    Ok(keys.join(" "))
}

/// Reads the text of a keys file. What can be understood of it is given
/// back along with what is wrong with the rest, entry by entry, so that
/// one slip does not cost the user all their keys.
pub fn parse(text: &str) -> (Vec<Entry>, Vec<String>) {
    // Lines of comment are allowed, and blanked rather than dropped so
    // that an error still names the right line.
    let json: String = text.lines().map(|line| if line.trim_start().starts_with("//") { "" } else { line }).collect::<Vec<_>>().join("\n");
    if json.trim().is_empty() {
        return (Vec::new(), Vec::new());
    }
    let saved: Value = match serde_json::from_str(&json) {
        Ok(saved) => saved,
        Err(cause) => return (Vec::new(), vec![format!("not valid JSON: {cause}")]),
    };
    let Some(saved) = saved.as_array() else {
        return (Vec::new(), vec!["the file must be a JSON list of {\"command\", \"keys\"} entries".to_string()]);
    };
    let commands = palette::commands();
    let mut entries = Vec::new();
    let mut wrong = Vec::new();
    for (index, entry) in saved.iter().enumerate() {
        let number = index + 1;
        let Some(name) = entry["command"].as_str() else {
            wrong.push(format!("entry {number} names no \"command\""));
            continue;
        };
        let Some(command) = commands.iter().position(|command| plain(command.name) == plain(name)) else {
            wrong.push(format!("entry {number}: there is no command called \"{name}\""));
            continue;
        };
        let keys = match &entry["keys"] {
            Value::Null => Ok(String::new()),
            Value::String(written) => keys_of(written),
            _ => Err("\"keys\" must be text".to_string()),
        };
        match keys {
            Ok(keys) => entries.push(Entry { command, keys: Some(keys).filter(|keys| !keys.is_empty()) }),
            Err(reason) => wrong.push(format!("entry {number}: {reason}")),
        }
    }
    (entries, wrong)
}

/// Puts the keys in force: the usual ones, changed as the text of a keys
/// file says. Gives back what was wrong with the text, if anything was.
pub fn apply(text: &str, cx: &mut App) -> Vec<String> {
    cx.clear_key_bindings();
    bind_usual(cx);
    let (entries, mut wrong) = parse(text);
    if !entries.is_empty() {
        let usual: Vec<KeyBinding> = cx.key_bindings().borrow().bindings().cloned().collect();
        let commands = palette::commands();
        let mut named = Vec::new();
        let mut own = Vec::new();
        for entry in &entries {
            let command = &commands[entry.command];
            let action = command.action();
            // The keys work where the command's usual keys did: an
            // editing command's in the text, not in the terminal.
            let place = usual.iter().find(|binding| binding.action().partial_eq(action.as_ref())).and_then(|binding| binding.predicate());
            if let Some(keys) = &entry.keys {
                match KeyBinding::load(keys, command.action(), place, false, None, &DummyKeyboardMapper) {
                    Ok(binding) => own.push(binding),
                    Err(_) => wrong.push(format!("\"{keys}\" could not be given to \"{}\"", command.name)),
                }
            }
            named.push(action);
        }
        let kept = usual.into_iter().filter(|binding| {
            let renamed = named.iter().any(|action| binding.action().partial_eq(action.as_ref()));
            let taken = own.iter().any(|mine| mine.keystrokes() == binding.keystrokes());
            !renamed && !taken
        });
        let bindings: Vec<KeyBinding> = kept.chain(own.iter().cloned()).collect();
        cx.clear_key_bindings();
        cx.bind_keys(bindings);
    }
    // The menus show keys too.
    cx.set_menus(crate::menus());
    wrong
}

/// Reads a keys file and puts it in force. A file that is not there
/// leaves every command its usual keys.
pub fn load(file: &Path, cx: &mut App) -> Vec<String> {
    apply(&std::fs::read_to_string(file).unwrap_or_default(), cx)
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::*;

    /// The keys a command has, as the palette shows them.
    fn keys(name: &str, cx: &App) -> String {
        palette::commands().iter().find(|command| command.name == name).unwrap().keys(cx)
    }

    /// Every command a key runs, whatever part of the window has it.
    fn run_by(stroke: &str, cx: &App) -> Vec<&'static str> {
        let keymap = cx.key_bindings();
        let keymap = keymap.borrow();
        let commands = palette::commands();
        let typed = [Keystroke::parse(stroke).unwrap()];
        let bindings = keymap.all_bindings_for_input(&typed);
        bindings.iter().filter_map(|binding| commands.iter().find(|command| command.action().partial_eq(binding.action())).map(|command| command.name)).collect()
    }

    #[test]
    fn a_keys_file_is_read_entry_by_entry() {
        let name = |entry: &Entry| palette::commands()[entry.command].name;
        // Nothing, or comments alone, is no keys of one's own.
        assert_eq!(parse(""), (vec![], vec![]));
        assert_eq!(parse(STARTER), (vec![], vec![]));

        let (entries, wrong) = parse(
            "// mine\n[\n  {\"command\": \"duplicate line\", \"keys\": \"Cmd-Alt-D\"},\n  {\"command\": \"Open File\", \"keys\": \"cmd-k  cmd-o\"},\n  {\"command\": \"Toggle Terminal\", \"keys\": \"\"},\n  {\"command\": \"Quit geckon\", \"keys\": null}\n]\n",
        );
        assert_eq!(wrong, Vec::<String>::new());
        let read: Vec<(&str, Option<&str>)> = entries.iter().map(|entry| (name(entry), entry.keys.as_deref())).collect();
        assert_eq!(
            read,
            [("Duplicate Line", Some("cmd-alt-d")), ("Open File…", Some("cmd-k cmd-o")), ("Toggle Terminal", None), ("Quit geckon", None)]
        );

        // What is wrong with an entry is said, and the others still count.
        let (entries, wrong) = parse(
            "[{\"command\": \"Fly\", \"keys\": \"f1\"}, {\"keys\": \"f2\"}, {\"command\": \"Save\", \"keys\": \"cmd+s\"}, {\"command\": \"Save\", \"keys\": 5}, {\"command\": \"Save\", \"keys\": \"cmd-banana\"}, {\"command\": \"Save\", \"keys\": \"f13\"}]",
        );
        assert_eq!(entries.iter().map(|entry| (name(entry), entry.keys.as_deref())).collect::<Vec<_>>(), [("Save", Some("f13"))]);
        assert_eq!(wrong.len(), 5);
        assert_eq!(wrong[0], "entry 1: there is no command called \"Fly\"");
        assert_eq!(wrong[1], "entry 2 names no \"command\"");
        assert!(wrong[2].starts_with("entry 3: \"cmd+s\" is not a key"), "{wrong:?}");
        assert_eq!(wrong[3], "entry 4: \"keys\" must be text");
        assert!(wrong[4].starts_with("entry 5: \"cmd-banana\" is not a key"), "{wrong:?}");

        // A file that is not a list of entries says so, with the line.
        assert!(parse("// one\n// two\n[{]").1[0].starts_with("not valid JSON: "));
        assert!(parse("// one\n// two\n[{]").1[0].contains("line 3"));
        assert_eq!(parse("{}").1, ["the file must be a JSON list of {\"command\", \"keys\"} entries"]);
    }

    #[gpui::test]
    fn no_two_commands_come_with_the_same_keys_in_the_same_place(cx: &mut TestAppContext) {
        cx.update(|cx| {
            bind_usual(cx);
            let keymap = cx.key_bindings();
            let keymap = keymap.borrow();
            let bindings: Vec<&KeyBinding> = keymap.bindings().collect();
            let mut clashes = Vec::new();
            for (index, one) in bindings.iter().enumerate() {
                for other in &bindings[index + 1..] {
                    // Keys for one part of the window do not get in the
                    // way of the same keys for another part; keys for the
                    // whole window are lost wherever a part has the same.
                    let same_place = match (one.predicate(), other.predicate()) {
                        (Some(one), Some(other)) => one == other,
                        _ => true,
                    };
                    if same_place && one.keystrokes() == other.keystrokes() && !one.action().partial_eq(other.action()) {
                        let keys: Vec<String> = one.keystrokes().iter().map(|keys| palette::keys_label(keys.inner())).collect();
                        clashes.push(format!("{}: {} and {}", keys.join(" "), one.action().name(), other.action().name()));
                    }
                }
            }
            // The one that is meant: in the terminal Cmd-K clears it, and
            // everywhere else rewrites the selection by instruction.
            assert_eq!(clashes, ["⌘K: workspace::InlineEdit and terminal::Clear"]);
            let in_terminal = [gpui::KeyContext::parse("Workspace").unwrap(), gpui::KeyContext::parse("Terminal").unwrap()];
            let (run, _) = keymap.bindings_for_input(&[Keystroke::parse("cmd-k").unwrap()], &in_terminal);
            assert_eq!(run[0].action().name(), "terminal::Clear");
        });
    }

    #[gpui::test]
    fn commands_are_given_other_keys_and_get_their_own_back(cx: &mut TestAppContext) {
        cx.update(|cx| {
            assert_eq!(apply("", cx), Vec::<String>::new());
            assert_eq!(keys("Duplicate Line", cx), "⌥⇧↓");
            assert_eq!(keys("Save", cx), "⌘S");
            assert_eq!(keys("Toggle Terminal", cx), "⌃`");
            assert_eq!(run_by("cmd-s", cx), ["Save"]);
            assert_eq!(run_by("alt-shift-down", cx), ["Duplicate Line"]);

            let wrong = apply(
                "[{\"command\": \"Duplicate Line\", \"keys\": \"cmd-s\"}, {\"command\": \"Duplicate Line\", \"keys\": \"cmd-k d\"},
                  {\"command\": \"Toggle Terminal\", \"keys\": \"\"}, {\"command\": \"No Such\", \"keys\": \"f1\"}]",
                cx,
            );
            assert_eq!(wrong, ["entry 4: there is no command called \"No Such\""]);
            // The command has the keys of the file and no others; whoever
            // had those keys has lost them.
            assert_eq!(keys("Duplicate Line", cx), "⌘S");
            assert_eq!(run_by("cmd-s", cx), ["Duplicate Line"]);
            assert_eq!(run_by("alt-shift-down", cx), Vec::<&str>::new());
            assert_eq!(keys("Save", cx), "");
            assert_eq!(keys("Toggle Terminal", cx), "");
            assert_eq!(run_by("ctrl-`", cx), Vec::<&str>::new());
            // The rest are as they were.
            assert_eq!(keys("Go to File…", cx), "⌘P");

            // Applying a file anew starts from the usual keys each time.
            assert_eq!(apply(STARTER, cx), Vec::<String>::new());
            assert_eq!(keys("Duplicate Line", cx), "⌥⇧↓");
            assert_eq!(run_by("cmd-s", cx), ["Save"]);
            assert_eq!(keys("Toggle Terminal", cx), "⌃`");
        });
    }
}
