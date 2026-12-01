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

/// The largest file handed to the model whole. Beyond this one read would
/// cost tens of thousands of tokens.
pub const MAX_READ_BYTES: usize = 300_000;
/// How many paths `list_files` returns at most.
const MAX_LISTED_FILES: usize = 1000;
/// How many matches `search_files` asks for.
pub const MAX_SEARCH_MATCHES: usize = 200;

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
                It sees the files as they are on disk: changes the user has not saved \
                are not there yet.",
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
    ]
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
            [EDIT_FILE, CREATE_FILE, READ_FILE, LIST_FILES, SEARCH_FILES, RUN_COMMAND]
        );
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
