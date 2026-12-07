//! The tools the model can call, and the parts of running them that need no
//! editor: which files it may touch, and how results are worded for it.

use std::fs;
use std::path::{Path, PathBuf};

use ignore::Match;
use ignore::gitignore::Gitignore;
use serde_json::{Value, json};

use crate::search::FileMatches;

pub const EDIT_FILE: &str = "edit_file";
pub const CREATE_FILE: &str = "create_file";
pub const READ_FILE: &str = "read_file";
pub const LIST_FILES: &str = "list_files";
pub const SEARCH_FILES: &str = "search_files";
pub const RUN_COMMAND: &str = "run_command";
pub const PROBLEMS: &str = "problems";
pub const FIND_DEFINITION: &str = "find_definition";
pub const FIND_REFERENCES: &str = "find_references";
pub const DEBUG: &str = "debug";
pub const SAVE_FILES: &str = "save_files";
pub const RUN_TESTS: &str = "run_tests";
pub const MEASURE: &str = "measure";

/// The largest file handed to the model whole. Beyond this one read would
/// cost tens of thousands of tokens.
pub const MAX_READ_BYTES: usize = 300_000;
/// How many paths `list_files` returns at most.
const MAX_LISTED_FILES: usize = 1000;
/// How many matches `search_files` asks for.
pub const MAX_SEARCH_MATCHES: usize = 200;
/// How many problems the model is told of at once.
pub const MAX_TOLD_PROBLEMS: usize = 100;
/// How many lines of a definition are handed over with where it is.
const DEFINITION_LINES: usize = 30;

/// The tool definitions, as the API expects them. Without an open folder
/// there is only the file on screen to work on.
pub fn definitions(has_folder: bool) -> Vec<Value> {
    let edit = json!({
        "name": EDIT_FILE,
        "description": "Replace one passage of a file with new text. Call this when the user \
            asks you to change, fix, refactor, add to or write code; do not call it to answer \
            a question about the code. The edit is applied in the editor right away and the \
            user sees it as a diff they can undo. old_text must match exactly one place in \
            the current file, character for character, indentation included; add \
            neighbouring lines until it is unique. To insert, put a neighbouring line in \
            old_text and repeat it in new_text next to the addition. To delete, leave the \
            lines out of new_text. Make one call per separate change. If the file is empty, \
            pass an empty old_text to write its first contents.",
        "input_schema": {
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "The file to edit, relative to the project root. Leave it \
                        out to edit the file on the user's screen."
                },
                "old_text": {
                    "type": "string",
                    "description": "The exact text to replace, copied from the current file."
                },
                "new_text": {
                    "type": "string",
                    "description": "The text that takes its place."
                }
            },
            "required": ["old_text", "new_text"],
            "additionalProperties": false
        }
    });
    if !has_folder {
        return vec![edit];
    }
    vec![
        edit,
        json!({
            "name": CREATE_FILE,
            "description": "Create a new file in the project with the given content. It \
                opens in a tab, unsaved, and the user sees it as a diff they can undo. Call \
                this only for a file that does not exist yet; change existing files with \
                edit_file.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Where the file goes, relative to the project root."
                    },
                    "content": {
                        "type": "string",
                        "description": "The full text of the new file."
                    }
                },
                "required": ["path", "content"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": READ_FILE,
            "description": "Read a file of the project. Returns its current text as the \
                editor has it, including changes not saved yet. The file on the user's \
                screen is already attached to their message, so call this for other files: \
                before editing one, or when the answer depends on code you have not seen.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "The file to read, relative to the project root."
                    }
                },
                "required": ["path"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": LIST_FILES,
            "description": "List the files of the project, as paths relative to its root. \
                Files that .gitignore excludes are left out. Call this to learn how the \
                project is laid out or to find a file by name.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "folder": {
                        "type": "string",
                        "description": "List only the files under this folder, relative to \
                            the project root. Leave it out to list the whole project."
                    }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": SEARCH_FILES,
            "description": "Find text across the files of the project. The query is plain \
                text, not a pattern; it ignores case unless it contains a capital letter. \
                Returns the matching lines as path:line: text. Call this to find where \
                something is defined or used.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "The text to look for, at least two characters."
                    }
                },
                "required": ["query"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": RUN_COMMAND,
            "description": "Run a shell command in the project folder and get what it \
                prints and its exit code. Call this to build the project, run its tests, \
                or look at it with tools such as git. The user is asked to allow every \
                command before it runs, so choose one command that does the job rather \
                than many small ones, and do not run anything that deletes files, changes \
                things outside the project or reaches the network unless the user asked \
                for exactly that. The command gets no input and is stopped after two \
                minutes, so it must not wait for a prompt or keep running like a server. \
                It sees the files as they are on disk: the files you changed in this turn \
                are saved first, and the answer says which; changes the user has not saved \
                in other files are not there.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "command": {
                        "type": "string",
                        "description": "The command line, as it would be typed in a shell \
                            in the project root."
                    }
                },
                "required": ["command"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": PROBLEMS,
            "description": "List the errors and warnings the language servers of the editor \
                report right now, as path:line: severity: message. They are found in the \
                text as it is in the editor, unsaved changes included, without building \
                anything, so this is the quick way to check your own edits and to see what \
                is broken before you start. After each of your edits the new problems are \
                handed to you with the result anyway; call this to see all of them, or \
                those of one file. A server looks most closely at files that are open in \
                the editor, and some checks only run in a full build: an empty list is a \
                good sign, not a proof.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Only the problems of this file or folder, relative \
                            to the project root. Leave it out for the whole project."
                    }
                },
                "additionalProperties": false
            }
        }),
        symbol_tool(
            FIND_DEFINITION,
            "Find where a function, type, variable or other name is defined, by asking the \
             language server, which knows what the name refers to at that place: it tells \
             apart two things of the same name, and follows imports and methods, which a \
             text search cannot. Returns the file and line of the definition with the \
             lines that follow it. Point at any place where the name is used. If no \
             language server covers the file, the answer says so; fall back on \
             search_files then.",
        ),
        symbol_tool(
            FIND_REFERENCES,
            "Find every place a function, type, variable or other name is used, by asking \
             the language server: the real uses of that one thing, not other things that \
             happen to share its name, and not mentions in comments or strings. Returns \
             path:line: text for each use, the definition included. Call this before you \
             change what a function takes or returns, or rename or remove something, so \
             that every caller can be brought in line. If no language server covers the \
             file, the answer says so; fall back on search_files then.",
        ),
        json!({
            "name": SAVE_FILES,
            "description": "Write files you changed to disk. run_command, run_tests, \
                measure and the debugger's start do this themselves before they run, so \
                call it when you have changed files and there is nothing to run. Without \
                paths it saves every file you changed in this turn. The user still sees each change and can undo it in the editor; saving \
                does not take that away. A file that something else has changed on disk \
                since it was opened is not saved, and the answer says so: ask the user \
                about it.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "paths": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "The files to save, relative to the project root, if \
                            not all you changed in this turn."
                    }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": RUN_TESTS,
            "description": "Run the project's tests and get the ones that failed, each with \
                where it failed and what it said, or the compiler's errors if the code does \
                not build. Cargo, Go, pytest and npm projects are known; of npm projects, \
                those that test with Jest or node --test are read test by test, and the \
                others' output is handed back as it is. It runs the files on \
                disk; the files you changed in this turn are saved first, and the answer \
                says which. The user is asked before \
                the first run unless they have allowed it for good. Pass a filter to run \
                only the tests whose names contain it, which is quicker while you work on \
                one failure; run them all before you say you are done.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "filter": {
                        "type": "string",
                        "description": "Run only the tests whose names contain this."
                    }
                },
                "additionalProperties": false
            }
        }),
        measure_tool(),
        debug_tool(),
    ]
}

/// The tool that times a command over several runs and compares it with
/// an earlier measurement or with another command.
fn measure_tool() -> Value {
    json!({
        "name": MEASURE,
        "description": "Time a shell command in the project folder: it is run several times, \
            and you get the median and the range of the time it took, of the processor time \
            it used and of the peak memory of its largest process. Use this instead of \
            judging by eye whenever speed or memory is the point: to check that a change \
            made something faster, or that it did not make it slower. One run with `time` \
            proves nothing, because runs differ among themselves. To compare before and \
            after an edit, measure first with save_as, make the change, build if \
            the program is built (your edits are saved before the build runs), then measure again with compare_to: the answer says for \
            each number whether the difference is shown, that is, larger than chance \
            would make it, or not shown. When the old and the new can both be run (the old \
            program kept under another name, a flag, another script), give the other as \
            compare_command instead: the two are run in turn, which is the surest \
            comparison, since both see the machine in the same state. Build with \
            run_command first and measure the built program, so that building is not part \
            of the time. One more run is made first and not counted. The user sees the \
            command and allows it once for all its runs; each run is stopped after two \
            minutes, and fewer runs are made if all of them would take more than ten.",
        "input_schema": {
            "type": "object",
            "properties": {
                "command": {
                    "type": "string",
                    "description": "The command line to time, as it would be typed in a shell \
                        in the project root. It must end by itself and succeed."
                },
                "runs": {
                    "type": "integer",
                    "minimum": 4,
                    "maximum": 20,
                    "description": "How many runs to count; 5 if left out. More runs can \
                        show a smaller difference."
                },
                "save_as": {
                    "type": "string",
                    "description": "A name to keep this measurement under for the rest of \
                        the conversation, such as \"before\"."
                },
                "compare_to": {
                    "type": "string",
                    "description": "The name of a measurement kept earlier with save_as: \
                        the answer says how this one stands against it."
                },
                "compare_command": {
                    "type": "string",
                    "description": "Another command to run in turn with this one, such as \
                        the old version of the program: the answer says how command stands \
                        against it. Not together with compare_to."
                }
            },
            "required": ["command"],
            "additionalProperties": false
        }
    })
}

/// The tool that runs the project's program under the debugger.
fn debug_tool() -> Value {
    json!({
        "name": DEBUG,
        "description": "Run the project's program under the debugger and look into it where it \
            stops, instead of guessing or adding prints. Use it when a program or a test \
            gives a wrong result or crashes and reading the code has not shown why. \
            action start builds the program and runs it with the breakpoints you give; the \
            user is asked to allow that first, as with run_command. Every action returns \
            once the program stops or ends, and says where it stopped, the code around \
            that line, the calls that led there, the local variables, and what it printed. \
            Then continue, step_over, step_into and step_out let it go on to the next stop; \
            evaluate works out an expression where it stands, such as a field, an element, \
            a length or a call; wait waits longer for a program that has not stopped yet; \
            pause stops it where it is; stop ends the session and takes away the \
            breakpoints you set, so call it when you are done. Breakpoints can be given \
            with any action. A panic or an uncaught error stops the program where it \
            happens. The user watches all of it in the debug panel. What is debugged comes \
            from .geckon/debug.json, or in a Cargo project from its programs; where there \
            are several, name one in configuration (the answer lists them if you do not). \
            The program is built from the files on disk: your edits are not in it until \
            the user saves them.",
        "input_schema": {
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["start", "continue", "step_over", "step_into", "step_out", "evaluate", "wait", "pause", "stop"]
                },
                "breakpoints": {
                    "type": "array",
                    "description": "Lines to stop at, added to those already set.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "path": {
                                "type": "string",
                                "description": "The file, relative to the project root."
                            },
                            "line": {
                                "type": "integer",
                                "description": "The line, counted from one. Choose a line with code on it."
                            },
                            "condition": {
                                "type": "string",
                                "description": "Stop only when this expression, in the program's language, is true there."
                            }
                        },
                        "required": ["path", "line"],
                        "additionalProperties": false
                    }
                },
                "configuration": {
                    "type": "string",
                    "description": "For start: the name of what to debug, where there are several."
                },
                "expression": {
                    "type": "string",
                    "description": "For evaluate: the expression to work out."
                }
            },
            "required": ["action"],
            "additionalProperties": false
        }
    })
}

/// The definition of a tool that asks about a name at a place in a file.
fn symbol_tool(name: &str, description: &str) -> Value {
    json!({
        "name": name,
        "description": description,
        "input_schema": {
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "A file in which the name appears, relative to the project root."
                },
                "name": {
                    "type": "string",
                    "description": "The name itself, as written in the code, without \
                        brackets or arguments: parse_header, not parse_header(input)."
                },
                "line": {
                    "type": "integer",
                    "description": "The line of that file the name appears on, counted \
                        from one. Leave it out to take the first place the name appears \
                        in the file."
                }
            },
            "required": ["path", "name"],
            "additionalProperties": false
        }
    })
}

/// Where in `text` the name the model pointed at begins: on the line it
/// gave, or on the nearest line that has the name if that line does not,
/// since line numbers are easily off by one or two; or at the name's first
/// appearance if no line was given.
pub fn place_of_name(text: &str, name: &str, line: Option<usize>, shown_as: &str) -> Result<usize, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("The name is empty.".to_string());
    }
    let is_part_of_name = |character: char| character.is_alphanumeric() || character == '_';
    // The places the name stands as a whole word.
    let places: Vec<usize> = text
        .match_indices(name)
        .filter(|(at, _)| {
            let before = text[..*at].chars().next_back();
            let after = text[at + name.len()..].chars().next();
            !before.is_some_and(is_part_of_name) && !after.is_some_and(is_part_of_name)
        })
        .map(|(at, _)| at)
        .collect();
    let Some(first) = places.first().copied() else {
        return Err(format!("{name} does not appear in {shown_as}."));
    };
    let Some(line) = line else {
        return Ok(first);
    };
    let line_of = |at: usize| text[..at].matches('\n').count() + 1;
    let nearest = places.iter().copied().min_by_key(|at| line_of(*at).abs_diff(line)).unwrap_or(first);
    if line_of(nearest).abs_diff(line) > 3 {
        let lines: Vec<String> = places.iter().take(8).map(|at| line_of(*at).to_string()).collect();
        return Err(format!("{name} is not on line {line} of {shown_as}, nor near it. It appears on line {}.", lines.join(", ")));
    }
    Ok(nearest)
}

/// The result of `problems`: one line per problem, the errors of each file
/// before its warnings left as they come, down the file.
pub fn problems_listing(problems: &[(String, usize, &str, String)], scope: Option<&str>) -> String {
    if problems.is_empty() {
        return match scope {
            Some(scope) => format!("No problems are reported in {scope}."),
            None => "No problems are reported.".to_string(),
        };
    }
    let mut result = String::new();
    for (path, line, severity, message) in problems.iter().take(MAX_TOLD_PROBLEMS) {
        // A message of several lines is told as one.
        let message: Vec<&str> = message.lines().map(str::trim).filter(|line| !line.is_empty()).collect();
        result.push_str(&format!("{path}:{line}: {severity}: {}\n", message.join(" / ")));
    }
    if problems.len() > MAX_TOLD_PROBLEMS {
        result.push_str(&format!("({} more are not shown. Pass a path to see those of one file or folder.)\n", problems.len() - MAX_TOLD_PROBLEMS));
    }
    result
}

/// What the model is told of a definition: where it is, and the lines of
/// the file from there on, numbered.
pub fn definition_excerpt(shown_as: &str, line: usize, text: &str) -> String {
    let mut result = format!("{shown_as}:{line}\n");
    for (index, content) in text.lines().enumerate().skip(line.saturating_sub(1)).take(DEFINITION_LINES) {
        result.push_str(&format!("{:>5}  {content}\n", index + 1));
    }
    result
}

/// Whether `path`, a file under `root`, is excluded by a `.gitignore` in
/// `root` or in a folder on the way down to it, or is part of `.git` itself.
/// The model is kept away from such files: they tend to be build output or
/// secrets, which the user has not asked to share.
pub fn is_ignored(root: &Path, path: &Path) -> bool {
    let Ok(relative) = path.strip_prefix(root) else {
        return true;
    };
    if relative.components().any(|part| part.as_os_str() == ".git") {
        return true;
    }
    let mut ignored = false;
    let mut folder = root.to_path_buf();
    let mut parts = relative.components().peekable();
    loop {
        let rules = folder.join(".gitignore");
        if rules.is_file() {
            // Rules that fail to parse are skipped; the rest still apply.
            let (rules, _) = Gitignore::new(&rules);
            // A folder further down has the last word, as in git.
            match rules.matched_path_or_any_parents(path, false) {
                Match::Ignore(_) => ignored = true,
                Match::Whitelist(_) => ignored = false,
                Match::None => {}
            }
        }
        match parts.next() {
            Some(part) if parts.peek().is_some() => folder.push(part),
            _ => break,
        }
    }
    ignored
}

/// The text of a file on disk for the model, or why it cannot have it.
pub fn read_from_disk(path: &Path, shown_as: &str) -> Result<String, String> {
    let size = fs::metadata(path)
        .map_err(|cause| format!("Could not read {shown_as}: {cause}."))?
        .len() as usize;
    check_size(size, shown_as)?;
    let bytes = fs::read(path).map_err(|cause| format!("Could not read {shown_as}: {cause}."))?;
    String::from_utf8(bytes).map_err(|_| format!("{shown_as} is not a text file."))
}

/// Refuses text too large to hand over whole.
pub fn check_size(bytes: usize, shown_as: &str) -> Result<(), String> {
    if bytes > MAX_READ_BYTES {
        return Err(format!(
            "{shown_as} is {} KB, over the {} KB that can be read at once. Use search_files \
             to find the part you need.",
            bytes / 1000,
            MAX_READ_BYTES / 1000
        ));
    }
    Ok(())
}

/// The result of `list_files`: the paths under `folder`, one per line.
pub fn list_files(files: &[PathBuf], folder: Option<&str>) -> String {
    let folder = folder.map(|folder| Path::new(folder.trim().trim_matches('/')));
    let listed: Vec<&PathBuf> = files
        .iter()
        .filter(|path| folder.is_none_or(|folder| path.starts_with(folder)))
        .collect();
    if listed.is_empty() {
        return match folder {
            Some(folder) => format!("There are no files under {}.", folder.display()),
            None => "The project has no files.".to_string(),
        };
    }
    let mut result: String = listed
        .iter()
        .take(MAX_LISTED_FILES)
        .map(|path| format!("{}\n", path.display()))
        .collect();
    if listed.len() > MAX_LISTED_FILES {
        result.push_str(&format!(
            "({} more files are not shown. Pass a folder to list part of the project.)\n",
            listed.len() - MAX_LISTED_FILES
        ));
    }
    result
}

/// The result of `search_files`: one line per match.
pub fn search_results(found: &FileMatches) -> String {
    if found.matches.is_empty() {
        return "No matches.".to_string();
    }
    let mut result: String = found
        .matches
        .iter()
        .map(|found| format!("{}:{}: {}\n", found.path.display(), found.line, found.text))
        .collect();
    if found.truncated {
        result.push_str("(There are more matches than shown. Narrow the query to see the rest.)\n");
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::testing::TempProject;

    #[test]
    fn the_whole_toolbox_needs_a_folder() {
        let names = |has_folder| -> Vec<String> {
            let tools = definitions(has_folder);
            tools.iter().map(|tool| tool["name"].as_str().unwrap().to_string()).collect()
        };
        assert_eq!(names(false), [EDIT_FILE]);
        assert_eq!(
            names(true),
            [EDIT_FILE, CREATE_FILE, READ_FILE, LIST_FILES, SEARCH_FILES, RUN_COMMAND, PROBLEMS, FIND_DEFINITION, FIND_REFERENCES, SAVE_FILES, RUN_TESTS, MEASURE, DEBUG]
        );
    }

    #[test]
    fn a_name_is_found_where_the_model_points() {
        let text = "fn area(w: u32) -> u32 {\n    w\n}\n\nfn main() {\n    let areas = 1;\n    area(2);\n}\n";
        let at = |line| place_of_name(text, "area", line, "a.rs");
        // Without a line, where the name first stands as a word of its own.
        assert_eq!(at(None), Ok(3));
        let call = text.find("area(2)").unwrap();
        assert_eq!(at(Some(7)), Ok(call));
        // A line that is a little off still finds the nearest one; `areas`
        // is another name.
        assert_eq!(at(Some(6)), Ok(call));
        assert_eq!(at(Some(2)), Ok(3));
        assert_eq!(place_of_name(text, " area ", Some(1), "a.rs"), Ok(3));
        // Far off, the model is told where the name is.
        let far = "x\n".repeat(20) + text;
        assert_eq!(
            place_of_name(&far, "area", Some(3), "a.rs"),
            Err("area is not on line 3 of a.rs, nor near it. It appears on line 21, 27.".to_string())
        );
        assert_eq!(place_of_name(text, "volume", None, "a.rs"), Err("volume does not appear in a.rs.".to_string()));
        assert_eq!(place_of_name(text, "  ", None, "a.rs"), Err("The name is empty.".to_string()));
    }

    #[test]
    fn problems_and_definitions_are_worded_for_the_model() {
        assert_eq!(problems_listing(&[], None), "No problems are reported.");
        assert_eq!(problems_listing(&[], Some("src")), "No problems are reported in src.");
        let problems = vec![
            ("src/a.rs".to_string(), 3, "error", "mismatched types\n  expected u32\n\n  found &str".to_string()),
            ("src/b.rs".to_string(), 10, "warning", "unused variable: x".to_string()),
        ];
        assert_eq!(
            problems_listing(&problems, None),
            "src/a.rs:3: error: mismatched types / expected u32 / found &str\nsrc/b.rs:10: warning: unused variable: x\n"
        );
        let many: Vec<(String, usize, &str, String)> = (0..MAX_TOLD_PROBLEMS + 2).map(|line| ("a.rs".to_string(), line, "error", "no".to_string())).collect();
        let listing = problems_listing(&many, None);
        assert_eq!(listing.lines().count(), MAX_TOLD_PROBLEMS + 1);
        assert!(listing.ends_with("(2 more are not shown. Pass a path to see those of one file or folder.)\n"));

        let text: String = (1..=50).map(|line| format!("line {line}\n")).collect();
        let excerpt = definition_excerpt("src/a.rs", 12, &text);
        assert!(excerpt.starts_with("src/a.rs:12\n   12  line 12\n   13  line 13\n"));
        assert_eq!(excerpt.lines().count(), 1 + DEFINITION_LINES);
        assert_eq!(definition_excerpt("a.rs", 50, &text), "a.rs:50\n   50  line 50\n");
    }

    #[test]
    fn ignored_files_are_recognized_at_any_depth() {
        let folder = TempProject::new(&[
            (".gitignore", "target/\n*.log\n.env\n"),
            ("src/main.rs", ""),
            ("target/debug/app", ""),
            ("build.log", ""),
            (".env", "SECRET=1"),
            ("web/.gitignore", "dist/\n!keep.log\n"),
            ("web/dist/app.js", ""),
            ("web/keep.log", ""),
            ("web/src/app.ts", ""),
            (".git/config", ""),
        ]);
        let ignored = |path: &str| is_ignored(&folder.root, &folder.path(path));
        assert!(!ignored("src/main.rs"));
        assert!(!ignored("web/src/app.ts"));
        assert!(!ignored("src/not_created_yet.rs"));
        assert!(ignored("target/debug/app"));
        assert!(ignored("build.log"));
        assert!(ignored(".env"));
        assert!(ignored("web/dist/app.js"));
        assert!(ignored(".git/config"));
        // A rule in a folder below overrides one from above.
        assert!(!ignored("web/keep.log"));
        // A path that is not in the folder at all is never fair game.
        assert!(is_ignored(&folder.root, Path::new("/etc/hosts")));
    }

    #[test]
    fn a_file_list_can_be_narrowed_to_a_folder() {
        let files: Vec<PathBuf> = ["Cargo.toml", "src/a.rs", "src/ui/b.rs", "srcs/c.rs"]
            .iter()
            .map(PathBuf::from)
            .collect();
        assert_eq!(list_files(&files, None).lines().count(), 4);
        assert_eq!(list_files(&files, Some("src/")), "src/a.rs\nsrc/ui/b.rs\n");
        assert_eq!(list_files(&files, Some("docs")), "There are no files under docs.");

        let many: Vec<PathBuf> = (0..1500).map(|n| PathBuf::from(format!("f{n}"))).collect();
        let listed = list_files(&many, None);
        assert_eq!(listed.lines().count(), MAX_LISTED_FILES + 1);
        assert!(listed.ends_with("(500 more files are not shown. Pass a folder to list part of the project.)\n"));
    }

    #[test]
    fn large_and_binary_files_are_not_read() {
        let folder = TempProject::new(&[("a.txt", "hello"), ("big.txt", &"x".repeat(MAX_READ_BYTES + 1))]);
        std::fs::write(folder.path("image.png"), [0xff, 0xd8, 0x00]).unwrap();
        assert_eq!(read_from_disk(&folder.path("a.txt"), "a.txt"), Ok("hello".into()));
        assert!(read_from_disk(&folder.path("big.txt"), "big.txt").unwrap_err().contains("300 KB"));
        assert!(read_from_disk(&folder.path("image.png"), "image.png").unwrap_err().contains("not a text file"));
        assert!(read_from_disk(&folder.path("none"), "none").unwrap_err().contains("Could not read none"));
    }
}
