//! What git knows about the open folder: the branch, which files have
//! changed, and what a file looked like at the last commit.
//!
//! Everything here shells out to `git` and is meant to run off the main
//! thread. A folder that is not a repository simply has nothing to report.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Files larger than this get no change marks: comparing them line by line
/// on every edit would be felt.
const MAX_COMPARED_BYTES: usize = 1024 * 1024;
/// Past this many line pairs a changed region is not aligned line by line.
const MAX_COMPARISONS: usize = 4_000_000;

/// How a file differs from the last commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileStatus {
    Modified,
    /// New: either staged for the first time or not tracked at all.
    Added,
}

/// How a line differs from the last commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineChange {
    Added,
    Modified,
    /// Lines that used to be just above this one are gone.
    RemovedAbove,
}

#[derive(Debug, Default, PartialEq)]
pub struct Snapshot {
    pub branch: Option<String>,
    /// The changed files, by absolute path.
    pub files: HashMap<PathBuf, FileStatus>,
}

/// Runs git in `folder` and returns what it printed, if it succeeded.
fn git(folder: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(folder)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    output.status.success().then_some(output.stdout)
}

/// The branch and the changed files of the repository `folder` is in.
pub fn snapshot(folder: &Path) -> Snapshot {
    // The name of the branch, also before its first commit.
    let branch = git(folder, &["symbolic-ref", "--short", "HEAD"])
        .or_else(|| git(folder, &["rev-parse", "--short", "HEAD"]))
        .map(|name| String::from_utf8_lossy(&name).trim().to_string())
        .filter(|name| !name.is_empty());
    let mut files = HashMap::new();
    let top = git(folder, &["rev-parse", "--show-toplevel"])
        .map(|top| PathBuf::from(String::from_utf8_lossy(&top).trim()));
    let status = git(folder, &["status", "--porcelain=v1", "-z", "--untracked-files=all"]);
    if let (Some(top), Some(status)) = (top, status) {
        let mut entries = status.split(|byte| *byte == 0);
        while let Some(entry) = entries.next() {
            if entry.len() < 4 {
                continue;
            }
            let (state, path) = (&entry[..2], String::from_utf8_lossy(&entry[3..]));
            // A rename is followed by the old name, which is not a file any more.
            if state.contains(&b'R') || state.contains(&b'C') {
                entries.next();
            }
            let status = if state == b"??" || state.contains(&b'A') {
                FileStatus::Added
            } else {
                FileStatus::Modified
            };
            files.insert(top.join(path.as_ref()), status);
        }
    }
    Snapshot { branch, files }
}

/// The text of a file as of the last commit. An empty text for a file git
/// does not have yet; `None` if the file is not in a repository, is ignored
/// by it, or was not text.
pub fn head_text(path: &Path) -> Option<String> {
    let folder = path.parent()?;
    let name = path.file_name()?.to_str()?;
    git(folder, &["rev-parse", "--is-inside-work-tree"])?;
    if git(folder, &["check-ignore", "-q", name]).is_some() {
        return None;
    }
    match git(folder, &["show", &format!("HEAD:./{name}")]) {
        Some(text) => String::from_utf8(text).ok(),
        None => Some(String::new()),
    }
}

/// The lines of `current` that differ from `base`, as zero-based line
/// numbers in order.
pub fn changed_lines(base: &str, current: &str) -> Vec<(usize, LineChange)> {
    if base.len() > MAX_COMPARED_BYTES || current.len() > MAX_COMPARED_BYTES {
        return Vec::new();
    }
    let old: Vec<&str> = base.lines().collect();
    let new: Vec<&str> = current.lines().collect();
    let prefix = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let old = &old[prefix..old.len() - suffix];
    let new_middle = &new[prefix..new.len() - suffix];

    // Walk the two sides along their longest common subsequence, gathering
    // each run of differing lines into a hunk.
    let common = common_lengths(old, new_middle);
    let width = new_middle.len() + 1;
    let mut changes = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < old.len() || j < new_middle.len() {
        let (hunk_i, hunk_j) = (i, j);
        while i < old.len() || j < new_middle.len() {
            let same = i < old.len() && j < new_middle.len() && old[i] == new_middle[j];
            if same {
                break;
            }
            let take_old = match &common {
                // Without a table the whole middle is one hunk.
                None => i < old.len(),
                Some(common) => {
                    j == new_middle.len()
                        || (i < old.len() && common[(i + 1) * width + j] >= common[i * width + j + 1])
                }
            };
            if take_old {
                i += 1;
            } else {
                j += 1;
            }
        }
        let (removed, added) = (i - hunk_i, j - hunk_j);
        // Lines that replace old ones count as modified, extra ones as added.
        for offset in 0..added {
            let change = if offset < removed { LineChange::Modified } else { LineChange::Added };
            changes.push((prefix + hunk_j + offset, change));
        }
        // A pure deletion leaves its mark on the line that follows it.
        if removed > 0 && added == 0 && !new.is_empty() {
            changes.push(((prefix + hunk_j).min(new.len() - 1), LineChange::RemovedAbove));
        }
        // Step over the line the two sides share.
        if i < old.len() && j < new_middle.len() {
            i += 1;
            j += 1;
        }
    }
    changes
}

/// `table[i * (new.len() + 1) + j]` is the length of the longest common
/// subsequence of `old[i..]` and `new[j..]`. `None` if the table would be
/// too large to be worth it.
fn common_lengths(old: &[&str], new: &[&str]) -> Option<Vec<u32>> {
    if old.len() * new.len() > MAX_COMPARISONS {
        return None;
    }
    let width = new.len() + 1;
    let mut table = vec![0u32; (old.len() + 1) * width];
    for i in (0..old.len()).rev() {
        for j in (0..new.len()).rev() {
            table[i * width + j] = if old[i] == new[j] {
                table[(i + 1) * width + j + 1] + 1
            } else {
                table[(i + 1) * width + j].max(table[i * width + j + 1])
            };
        }
    }
    Some(table)
}

#[cfg(test)]
pub mod testing {
    use crate::project::testing::TempProject;

    /// Makes `folder` a repository on branch `trunk` with everything in it
    /// committed.
    pub fn commit_all(folder: &TempProject) {
        for args in [
            &["init", "-q", "-b", "trunk"][..],
            &["add", "-A"],
            &["-c", "user.name=test", "-c", "user.email=test@example.com", "commit", "-q", "-m", "first"],
        ] {
            assert!(super::git(&folder.root, args).is_some(), "git {args:?} failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::commit_all;
    use super::*;
    use crate::project::testing::TempProject;

    #[test]
    fn changed_lines_are_told_apart() {
        use LineChange::*;
        let base = "a\nb\nc\nd\ne\n";
        assert_eq!(changed_lines(base, base), []);
        assert_eq!(changed_lines(base, "a\nB\nc\nd\ne\n"), [(1, Modified)]);
        assert_eq!(changed_lines(base, "a\nb\nnew\nc\nd\ne\n"), [(2, Added)]);
        assert_eq!(changed_lines(base, "a\nb\nd\ne\n"), [(2, RemovedAbove)]);
        // Two lines became three: two modified, one added.
        assert_eq!(
            changed_lines(base, "a\nx\ny\nz\nd\ne\n"),
            [(1, Modified), (2, Modified), (3, Added)]
        );
        // Changes apart from each other are separate.
        assert_eq!(changed_lines(base, "A\nb\nc\nd\nE\nf\n"), [(0, Modified), (4, Modified), (5, Added)]);
        // A file git does not have yet is new from top to bottom.
        assert_eq!(changed_lines("", "x\ny\n"), [(0, Added), (1, Added)]);
        // Removing the end marks the last line that is left.
        assert_eq!(changed_lines(base, "a\nb\n"), [(1, RemovedAbove)]);
        assert_eq!(changed_lines(base, ""), []);
    }

    #[test]
    fn a_repository_reports_its_branch_and_changes() {
        let folder = TempProject::new(&[
            ("src/a.rs", "one\n"),
            ("src/b.rs", "two\n"),
            (".gitignore", "target/\n"),
            ("target/out", "built"),
        ]);
        // Before `git init` there is nothing to say.
        assert_eq!(snapshot(&folder.root), Snapshot::default());
        assert_eq!(head_text(&folder.path("src/a.rs")), None);

        commit_all(&folder);
        folder.write("src/a.rs", "one\nmore\n");
        folder.write("src/new.rs", "fresh\n");
        let found = snapshot(&folder.root);
        assert_eq!(found.branch.as_deref(), Some("trunk"));
        let mut files: Vec<(String, FileStatus)> = found
            .files
            .iter()
            .map(|(path, status)| (path.strip_prefix(&folder.root).unwrap().display().to_string(), *status))
            .collect();
        files.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            files,
            [("src/a.rs".to_string(), FileStatus::Modified), ("src/new.rs".to_string(), FileStatus::Added)]
        );

        // The committed text is what the file is compared against.
        assert_eq!(head_text(&folder.path("src/a.rs")).as_deref(), Some("one\n"));
        assert_eq!(head_text(&folder.path("src/new.rs")).as_deref(), Some(""));
        assert_eq!(head_text(&folder.path("target/out")), None);
    }
}
