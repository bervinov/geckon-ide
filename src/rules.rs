//! The project's own instructions for the assistant: a file at the top of
//! the open folder that says how things are done here, which goes along with
//! what the user asks. `AGENTS.md` is the name shared between tools; the
//! files other tools read are taken too, so that a project already set up
//! for one of them needs nothing new.

use std::path::Path;

/// The names looked for, in order; the first that holds anything is used.
pub const NAMES: [&str; 3] = ["AGENTS.md", "CLAUDE.md", ".cursorrules"];

/// More than this is not sent: instructions that long are a document, and
/// every request would carry it.
const MAX_BYTES: usize = 32 * 1024;

#[derive(Debug, PartialEq)]
pub struct Rules {
    /// The name of the file they are from.
    pub name: &'static str,
    pub text: String,
    /// Whether the file held more than is sent.
    pub is_cut: bool,
}

impl Rules {
    /// The instructions as the model is given them.
    pub fn block(&self) -> String {
        let cut = if self.is_cut { "\n[The file is longer; this is its beginning.]" } else { "" };
        format!(
            "<project_instructions file=\"{}\">\n{}{cut}\n</project_instructions>",
            self.name,
            self.text.trim_end()
        )
    }
}

/// The instructions of the project in `root`, if it has any.
pub fn read(root: &Path) -> Option<Rules> {
    NAMES.into_iter().find_map(|name| {
        let path = root.join(name);
        // A folder or a link to elsewhere by that name is not instructions.
        if !path.symlink_metadata().ok()?.is_file() {
            return None;
        }
        let mut text = String::from_utf8(std::fs::read(path).ok()?).ok()?;
        if text.trim().is_empty() {
            return None;
        }
        let is_cut = text.len() > MAX_BYTES;
        if is_cut {
            let mut end = MAX_BYTES;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
        }
        Some(Rules { name, text, is_cut })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::testing::TempProject;

    #[test]
    fn the_first_file_that_says_something_is_the_projects_instructions() {
        let none = TempProject::new(&[("src/main.rs", "")]);
        assert_eq!(read(&none.root), None);

        let folder = TempProject::new(&[
            ("AGENTS.md", "  \n"),
            ("CLAUDE.md", "Use tabs.\n"),
            (".cursorrules", "Use spaces."),
            ("docs/AGENTS.md", "Not at the top."),
        ]);
        let rules = read(&folder.root).unwrap();
        assert_eq!((rules.name, rules.text.as_str(), rules.is_cut), ("CLAUDE.md", "Use tabs.\n", false));
        assert_eq!(
            rules.block(),
            "<project_instructions file=\"CLAUDE.md\">\nUse tabs.\n</project_instructions>"
        );

        // A very long file is sent only as far as the limit, and says so.
        let long = "é".repeat(MAX_BYTES);
        let folder = TempProject::new(&[("AGENTS.md", &long)]);
        let rules = read(&folder.root).unwrap();
        assert!(rules.is_cut && rules.text.len() <= MAX_BYTES && rules.text.chars().all(|ch| ch == 'é'));
        assert!(rules.block().ends_with("[The file is longer; this is its beginning.]\n</project_instructions>"));
    }
}
