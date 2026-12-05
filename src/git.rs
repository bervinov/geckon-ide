//! What git knows about the open folder: the branch, which files have
//! changed, what a file looked like at the last commit or any other, the
//! history, a merge that stopped at conflicts, and the stash.
//!
//! Everything here shells out to `git` and is meant to run off the main
//! thread. A folder that is not a repository simply has nothing to report.

use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crate::command;

/// Files larger than this get no change marks: comparing them line by line
/// on every edit would be felt.
const MAX_COMPARED_BYTES: usize = 1024 * 1024;
/// Past this many line pairs a changed region is not aligned line by line.
const MAX_COMPARISONS: usize = 4_000_000;
/// How long git may talk to another machine before it is given up.
const NETWORK_TIMEOUT: Duration = Duration::from_secs(120);

/// How a file differs from the last commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileStatus {
    Modified,
    /// New: either staged for the first time or not tracked at all.
    Added,
    /// Gone from the folder but still in the last commit.
    Deleted,
    /// A merge left both sides of a change in it, to be chosen between.
    Conflicted,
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
    /// The branch elsewhere that this one follows, as in `origin/trunk`.
    pub upstream: Option<String>,
    /// How many commits this branch has that the one it follows has not,
    /// and the other way round, as of the last time the other was heard of.
    pub ahead: usize,
    pub behind: usize,
    /// A merge has stopped to have its conflicts resolved: the next commit
    /// ends it.
    pub merging: bool,
    /// A rebase has stopped to have its conflicts resolved: the name of the
    /// branch being rebased, which git is not on meanwhile.
    pub rebasing: Option<String>,
}

/// Runs git in `folder` and returns what it printed, if it succeeded.
fn git(folder: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(folder)
        .args(args)
        // `git status` otherwise writes the index now and then to note
        // what it found, and the watcher would take that for a change.
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    output.status.success().then_some(output.stdout)
}

/// The branch and the changed files of the repository `folder` is in.
pub fn snapshot(folder: &Path) -> Snapshot {
    // The status of a large folder takes git a long while, most of it
    // spent looking at every file, and the other questions are each worth a
    // few milliseconds of starting git. They are asked while it works.
    std::thread::scope(|scope| {
        let status = scope.spawn(|| git(folder, &["status", "--porcelain=v1", "-z", "--untracked-files=all"]));
        let mut snapshot = snapshot_without_files(folder);
        let top = git(folder, &["rev-parse", "--show-toplevel"]).map(|top| PathBuf::from(String::from_utf8_lossy(&top).trim()));
        if let (Some(top), Some(status)) = (top, status.join().ok().flatten()) {
            snapshot.files = changed_files(&top, &status);
        }
        snapshot
    })
}

/// Everything [`snapshot`] says but which files changed.
fn snapshot_without_files(folder: &Path) -> Snapshot {
    // The name of the branch, also before its first commit.
    let branch = git(folder, &["symbolic-ref", "--short", "HEAD"])
        .or_else(|| git(folder, &["rev-parse", "--short", "HEAD"]))
        .map(|name| String::from_utf8_lossy(&name).trim().to_string())
        .filter(|name| !name.is_empty());
    let said = |args: &[&str]| git(folder, args).map(|said| String::from_utf8_lossy(&said).trim().to_string());
    let upstream = said(&["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{upstream}"]).filter(|name| !name.is_empty());
    let counts = upstream.as_ref().and_then(|_| said(&["rev-list", "--left-right", "--count", "@{upstream}...HEAD"]));
    let mut counts = counts.iter().flat_map(|counts| counts.split_whitespace()).map(|count| count.parse().unwrap_or(0));
    let (behind, ahead) = (counts.next().unwrap_or(0), counts.next().unwrap_or(0));
    let merging = git(folder, &["rev-parse", "-q", "--verify", "MERGE_HEAD"]).is_some();
    let rebasing = rebased_branch(folder);
    Snapshot { branch, files: HashMap::new(), upstream, ahead, behind, merging, rebasing }
}

/// The files `git status --porcelain=v1 -z` says changed, by absolute path:
/// it names them from `top`, the top of the repository.
fn changed_files(top: &Path, status: &[u8]) -> HashMap<PathBuf, FileStatus> {
    let mut files = HashMap::new();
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
        let status = if matches!(state, b"UU" | b"AA" | b"DD" | b"AU" | b"UA" | b"DU" | b"UD") {
            FileStatus::Conflicted
        } else if state == b"??" || state.contains(&b'A') {
            FileStatus::Added
        } else if state.contains(&b'D') {
            FileStatus::Deleted
        } else {
            FileStatus::Modified
        };
        files.insert(top.join(path.as_ref()), status);
    }
    files
}

/// Runs git in `folder` for its effect. An error is what git said went wrong.
fn git_run(folder: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(folder)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|cause| format!("git could not be run: {cause}"))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).trim().to_string());
    }
    let said = String::from_utf8_lossy(&output.stderr);
    let said = if said.trim().is_empty() { String::from_utf8_lossy(&output.stdout) } else { said };
    Err(said.trim().to_string())
}

/// Commits every change in the folder: new, changed and removed files
/// alike. Returns the new commit as git names it, "abc1234 Subject".
pub fn commit_all(folder: &Path, message: &str) -> Result<String, String> {
    if message.trim().is_empty() {
        return Err("A commit needs a message.".to_string());
    }
    git_run(folder, &["add", "--all"])?;
    git_run(folder, &["commit", "--quiet", "--message", message.trim()])?;
    git_run(folder, &["log", "-1", "--format=%h %s"])
}

/// Commits the changes to these files and no others: new, changed and
/// removed ones alike. Returns the new commit as git names it.
pub fn commit_files(folder: &Path, message: &str, files: &[PathBuf]) -> Result<String, String> {
    if message.trim().is_empty() {
        return Err("A commit needs a message.".to_string());
    }
    if files.is_empty() {
        return Err("No file is chosen to commit.".to_string());
    }
    let files: Vec<&str> = files.iter().filter_map(|file| file.to_str()).collect();
    // New files are made known first; a commit of named files takes those
    // files as they are and leaves whatever else was staged alone.
    git_run(folder, &[&["add", "--all", "--"][..], &files].concat())?;
    git_run(folder, &[&["commit", "--quiet", "--message", message.trim(), "--"][..], &files].concat())?;
    git_run(folder, &["log", "-1", "--format=%h %s"])
}

/// Whether the last commit has the file at `path`.
#[cfg(test)]
pub fn is_committed(path: &Path) -> bool {
    // A file removed along with its folder is asked about from the
    // nearest folder that is still there.
    let Some(folder) = path.parent().map(existing) else {
        return false;
    };
    let inside = path.strip_prefix(&folder).ok().and_then(Path::to_str);
    inside.is_some_and(|inside| git(&folder, &["cat-file", "-e", &format!("HEAD:./{inside}")]).is_some())
}

/// Puts a file back to what the last commit has, whether it was changed
/// or removed. What it held is gone for good.
pub fn restore(path: &Path) -> Result<(), String> {
    let (Some(folder), Some(name)) = (path.parent().map(existing), path.file_name().and_then(|name| name.to_str())) else {
        return Err("That is not a file git could have.".to_string());
    };
    // A file removed along with its folder is restored from the nearest
    // folder that is still there.
    let inside = path.strip_prefix(&folder).ok().and_then(Path::to_str).unwrap_or(name);
    git_run(&folder, &["checkout", "--quiet", "HEAD", "--", &format!("./{inside}")]).map(|_| ())
}

/// The nearest folder at or above `folder` that exists.
fn existing(folder: &Path) -> PathBuf {
    folder.ancestors().find(|folder| folder.is_dir()).unwrap_or(folder).to_path_buf()
}

/// Runs git with a list of files of its own to stage in, and with `input`
/// to read if it is given some.
fn git_staging(folder: &Path, index: &Path, args: &[&str], input: Option<&str>) -> Result<String, String> {
    use std::io::Write;
    let mut command = Command::new("git");
    command.arg("-C").arg(folder).args(args).env("GIT_INDEX_FILE", index).stdout(Stdio::piped()).stderr(Stdio::piped());
    command.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() });
    let mut running = command.spawn().map_err(|cause| format!("git could not be run: {cause}"))?;
    if let (Some(input), Some(mut stdin)) = (input, running.stdin.take()) {
        // Git may stop reading early; what it then says is the error.
        stdin.write_all(input.as_bytes()).ok();
    }
    let output = running.wait_with_output().map_err(|cause| format!("git could not be run: {cause}"))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).trim().to_string());
    }
    let said = String::from_utf8_lossy(&output.stderr);
    let said = if said.trim().is_empty() { String::from_utf8_lossy(&output.stdout) } else { said };
    Err(said.trim().to_string())
}

/// Commits `whole` files as they are, and of each of the files in `parts`
/// the changes made since the last commit, all but those listed with it.
/// What is left out stays in the file, as a change still to be committed.
///
/// The commit is put together in a list of staged files of its own, so
/// that nothing staged elsewhere goes into it, and git's own list is then
/// told that those files are committed.
pub fn commit_parts(folder: &Path, message: &str, whole: &[PathBuf], parts: &[(PathBuf, Vec<HunkText>)]) -> Result<String, String> {
    if message.trim().is_empty() {
        return Err("A commit needs a message.".to_string());
    }
    if whole.is_empty() && parts.is_empty() {
        return Err("No file is chosen to commit.".to_string());
    }
    // What goes into the commit of each file that goes in part, and how
    // git names the file. Nothing is touched until all of them are known.
    let mut texts = Vec::new();
    for (path, left_out) in parts {
        let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        let base = head_text(path).ok_or_else(|| format!("{name} is not a file git can take part of."))?;
        let current = match std::fs::read(path) {
            Ok(bytes) => String::from_utf8(bytes).map_err(|_| format!("{name} is not text: it can only be committed whole."))?,
            Err(_) => String::new(),
        };
        let text = text_with(&base, &current, left_out).map_err(|reason| format!("{name} {reason}."))?;
        let parent = path.parent().filter(|parent| parent.is_dir()).ok_or_else(|| format!("{name} is gone with its folder: it can only be committed whole."))?;
        let known = git_run(parent, &["ls-files", "--full-name", "--stage", "--", &name])?;
        let (mode, inside) = match known.split_once('\t') {
            Some((entry, inside)) => (entry.split(' ').next().unwrap_or("100644").to_string(), inside.to_string()),
            // A file git has not heard of yet is named from where it is.
            None => {
                use std::os::unix::fs::PermissionsExt;
                let runs = std::fs::metadata(path).is_ok_and(|file| file.permissions().mode() & 0o111 != 0);
                (if runs { "100755" } else { "100644" }.to_string(), format!("{}{name}", git_run(parent, &["rev-parse", "--show-prefix"])?))
            }
        };
        texts.push((inside, mode, text));
    }
    let top = PathBuf::from(git_run(folder, &["rev-parse", "--show-toplevel"])?);
    let index = PathBuf::from(git_run(folder, &["rev-parse", "--absolute-git-dir"])?).join(format!("geckon-index-{}", std::process::id()));
    let staged = (|| {
        if git(folder, &["rev-parse", "--verify", "--quiet", "HEAD"]).is_some() {
            git_staging(&top, &index, &["read-tree", "HEAD"], None)?;
        }
        let files: Vec<&str> = whole.iter().filter_map(|file| file.to_str()).collect();
        if !files.is_empty() {
            git_staging(folder, &index, &[&["add", "--all", "--"][..], &files].concat(), None)?;
        }
        for (inside, mode, text) in &texts {
            let blob = git_staging(&top, &index, &["hash-object", "-w", "--path", inside, "--stdin"], Some(text))?;
            git_staging(&top, &index, &["update-index", "--add", "--cacheinfo", &format!("{mode},{blob},{inside}")], None)?;
        }
        git_staging(&top, &index, &["commit", "--quiet", "--message", message.trim()], None)
    })();
    std::fs::remove_file(&index).ok();
    staged?;
    // Git's own list still has those files as they were before.
    let mut committed: Vec<String> = whole.iter().filter_map(|file| file.to_str().map(str::to_string)).collect();
    committed.extend(texts.iter().map(|(inside, _, _)| top.join(inside).to_string_lossy().into_owned()));
    let committed: Vec<&str> = committed.iter().map(String::as_str).collect();
    git_run(folder, &[&["reset", "--quiet", "--"][..], &committed].concat())?;
    git_run(folder, &["log", "-1", "--format=%h %s"])
}

/// Has git forget a new file it was told of but that was never committed.
/// The file itself is left alone.
pub fn forget(path: &Path) -> Result<(), String> {
    let folder = path.parent().map(existing).ok_or("That is not a file git could have.")?;
    let Some(path) = path.to_str() else {
        return Ok(());
    };
    git_run(&folder, &["rm", "--quiet", "--cached", "--ignore-unmatch", "--", path]).map(|_| ())
}

/// A branch there is to switch to.
#[derive(Clone, Debug, PartialEq)]
pub struct Branch {
    /// Its name; for one that is only on another machine, with the name
    /// that machine goes by here, as in `origin/feature`.
    pub name: String,
    pub current: bool,
    /// Whether it is only elsewhere so far.
    pub remote: bool,
}

/// The branches of the repository: the one it is on, the others here by
/// name, and then those that are only elsewhere.
pub fn branches(folder: &Path) -> Vec<Branch> {
    let Some(listed) = git(folder, &["for-each-ref", "--format=%(HEAD)%09%(refname)", "refs/heads", "refs/remotes"]) else {
        return Vec::new();
    };
    let listed = String::from_utf8_lossy(&listed);
    let mut branches = Vec::new();
    for line in listed.lines() {
        let Some((head, name)) = line.split_once('\t') else {
            continue;
        };
        if let Some(name) = name.strip_prefix("refs/heads/") {
            branches.push(Branch { name: name.to_string(), current: head == "*", remote: false });
        } else if let Some(name) = name.strip_prefix("refs/remotes/") {
            // What a remote calls its own main branch is not one more.
            if !name.ends_with("/HEAD") {
                branches.push(Branch { name: name.to_string(), current: false, remote: true });
            }
        }
    }
    // One that is here as well is not listed twice.
    let here: Vec<String> = branches.iter().filter(|branch| !branch.remote).map(|branch| branch.name.clone()).collect();
    branches.retain(|branch| !branch.remote || !branch.name.split_once('/').is_some_and(|(_, name)| here.iter().any(|here| here == name)));
    branches.sort_by_key(|branch| (!branch.current, branch.remote));
    branches
}

/// Switches the folder to a branch. One that is only elsewhere is brought
/// here under its own name and follows the one it came from. Git refuses
/// if that would lose changes that are not committed.
pub fn switch_branch(folder: &Path, branch: &Branch) -> Result<(), String> {
    let args: &[&str] = if branch.remote { &["switch", "--quiet", "--track", &branch.name] } else { &["switch", "--quiet", &branch.name] };
    git_run(folder, args).map(|_| ())
}

/// Starts a new branch where the folder is now, and switches to it. The
/// changes that are not committed come along.
pub fn create_branch(folder: &Path, name: &str) -> Result<(), String> {
    let name = name.trim();
    if git(folder, &["check-ref-format", "--branch", name]).is_none() {
        return Err(format!("\"{name}\" cannot be the name of a branch."));
    }
    git_run(folder, &["switch", "--quiet", "--create", name]).map(|_| ())
}

/// Runs git where it talks to another machine: with a time limit, and
/// without anything to ask a password on, so that it fails where it would
/// have waited for an answer. Returns what it said.
fn git_far(folder: &Path, args: &str) -> Result<String, String> {
    let command = format!("GIT_TERMINAL_PROMPT=0 GIT_MERGE_AUTOEDIT=no git {args}");
    let finished = command::run(&command, folder, NETWORK_TIMEOUT, &AtomicBool::new(false)).map_err(|cause| format!("git could not be run: {cause}"))?;
    let said = finished.output.trim().to_string();
    match finished.exit_code {
        Some(0) => Ok(said),
        _ if finished.timed_out => Err("Git got no answer from the other side in two minutes.".to_string()),
        _ if said.is_empty() => Err("Git failed without saying why.".to_string()),
        _ => Err(said),
    }
}

/// The last line of what git said, which is where it sums up. A line it
/// wrote over with a carriage return, as it does to show progress, counts
/// as one of its own.
fn last_line(said: &str) -> Option<String> {
    said.split(['\n', '\r']).rev().map(str::trim).find(|line| !line.is_empty()).map(str::to_string)
}

/// Asks the other side what is new, without changing any file here.
pub fn fetch(folder: &Path) -> Result<String, String> {
    if git(folder, &["remote"]).is_none_or(|remotes| remotes.iter().all(u8::is_ascii_whitespace)) {
        return Err("This repository has no other side to ask.".to_string());
    }
    git_far(folder, "fetch --quiet").map(|_| "Asked the other side what is new.".to_string())
}

/// Brings in what the branch this one follows has that it has not.
pub fn pull(folder: &Path) -> Result<String, String> {
    if git(folder, &["rev-parse", "--abbrev-ref", "@{upstream}"]).is_none() {
        return Err("This branch follows no other, so there is nothing to pull from. Push it first.".to_string());
    }
    let said = git_far(folder, "pull")?;
    Ok(last_line(&said).unwrap_or_else(|| "Pulled.".to_string()))
}

/// Sends the commits of this branch to the one it follows. A branch that
/// follows none yet is sent to the first other side there is, under its
/// own name, and follows that from then on.
pub fn push(folder: &Path) -> Result<String, String> {
    if git(folder, &["rev-parse", "--abbrev-ref", "@{upstream}"]).is_some() {
        git_far(folder, "push")?;
        return Ok("Pushed.".to_string());
    }
    let remotes = git(folder, &["remote"]).map(|remotes| String::from_utf8_lossy(&remotes).into_owned()).unwrap_or_default();
    let remote = remotes.lines().find(|remote| *remote == "origin").or(remotes.lines().next()).map(str::trim).filter(|remote| !remote.is_empty());
    let Some(remote) = remote else {
        return Err("This repository has no other side to push to. Add one with `git remote add`.".to_string());
    };
    // The name goes through a shell.
    if !remote.chars().all(|ch| ch.is_alphanumeric() || matches!(ch, '-' | '_' | '.')) {
        return Err(format!("The remote \"{remote}\" has a name that cannot be used here."));
    }
    git_far(folder, &format!("push --set-upstream {remote} HEAD"))?;
    Ok(format!("Pushed, and the branch now follows {remote}."))
}

/// The changes from `base` to `text` as a diff for a reader, with a few
/// lines around each to say where it is. Nothing if there are none.
pub fn unified(name: &str, base: &str, text: &str) -> String {
    use std::fmt::Write;
    const AROUND: usize = 3;
    let old: Vec<&str> = base.lines().collect();
    let new: Vec<&str> = text.lines().collect();
    let hunks = hunks(base, text);
    if hunks.is_empty() {
        return String::new();
    }
    let mut diff = format!("diff --git a/{name} b/{name}\n--- a/{name}\n+++ b/{name}\n");
    // How far into the committed text the lines have been written out.
    let mut written = 0;
    for (index, hunk) in hunks.iter().enumerate() {
        // The lines around a change stop short of the change after it,
        // and are not said again after the one before.
        let from = hunk.old.start.saturating_sub(AROUND).max(written);
        let to = (hunk.old.end + AROUND).min(hunks.get(index + 1).map_or(old.len(), |after| after.old.start)).min(old.len());
        written = to;
        let (lead, trail) = (hunk.old.start - from, to - hunk.old.end);
        let lengths = (lead + hunk.old.len() + trail, lead + hunk.new.len() + trail);
        writeln!(diff, "@@ -{},{} +{},{} @@", from + 1, lengths.0, hunk.new.start - lead + 1, lengths.1).ok();
        let mut lines = |mark: char, lines: &[&str]| lines.iter().for_each(|line| writeln!(diff, "{mark}{line}").unwrap_or_default());
        lines(' ', &old[from..hunk.old.start]);
        lines('-', &old[hunk.old.clone()]);
        lines('+', &new[hunk.new.clone()]);
        lines(' ', &old[hunk.old.end..to]);
    }
    diff
}

/// What a commit would contain, as a diff for a reader: the changes to
/// tracked files, then the names of the new ones. With `only`, it is the
/// commit of those files alone; of each file in `parts`, which are not
/// among them, it is the changes to it all but those listed with it. Cut
/// off after `limit` bytes.
pub fn pending_diff(folder: &Path, only: Option<&[PathBuf]>, parts: &[(PathBuf, Vec<HunkText>)], limit: usize) -> Option<String> {
    let chosen: Vec<&str> = only.into_iter().flatten().filter_map(|file| file.to_str()).collect();
    let limited = |args: &[&'static str]| -> Vec<&str> {
        let mut args: Vec<&str> = args.to_vec();
        if only.is_some() {
            args.push("--");
            args.extend(&chosen);
        }
        args
    };
    // With no file named git would be asked about all of them.
    let whole = only.is_none() || !chosen.is_empty();
    let mut text = String::new();
    if whole {
        let diff = git(folder, &limited(&["diff", "HEAD", "--no-color", "--no-ext-diff"]))
            // Before the first commit there is no HEAD to compare with.
            .or_else(|| git(folder, &limited(&["diff", "--cached", "--no-color", "--no-ext-diff"])))?;
        text = String::from_utf8_lossy(&diff).into_owned();
    }
    for (path, left_out) in parts {
        let name = path.strip_prefix(folder).unwrap_or(path).display().to_string();
        let current = std::fs::read_to_string(path).unwrap_or_default();
        // A choice that no longer fits the file is told of when it is
        // committed; here the file is passed over.
        let part = head_text(path).and_then(|base| Some(unified(&name, &base, &text_with(&base, &current, left_out).ok()?)));
        text.push_str(&part.unwrap_or_default());
    }
    let new_files = match whole {
        true => git(folder, &limited(&["ls-files", "--others", "--exclude-standard"])),
        false => None,
    };
    let new_files = new_files
        .map(|names| String::from_utf8_lossy(&names).trim().to_string())
        .unwrap_or_default();
    if !new_files.is_empty() {
        text.push_str("\nNew files, not tracked yet:\n");
        text.push_str(&new_files);
        text.push('\n');
    }
    if text.len() > limit {
        let mut end = limit;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str("\n[The diff goes on; it was cut off here.]\n");
    }
    Some(text)
}

/// The text of a file as of the last commit. An empty text for a file git
/// does not have yet; `None` if the file is not in a repository, is ignored
/// by it, or was not text.
pub fn head_text(path: &Path) -> Option<String> {
    // A file removed along with its folder is asked about from the
    // nearest folder that is still there.
    let folder = existing(path.parent()?);
    let name = path.strip_prefix(&folder).ok()?.to_str()?;
    git(&folder, &["rev-parse", "--is-inside-work-tree"])?;
    if git(&folder, &["check-ignore", "-q", name]).is_some() {
        return None;
    }
    match git(&folder, &["show", &format!("HEAD:./{name}")]) {
        Some(text) => String::from_utf8(text).ok(),
        None => Some(String::new()),
    }
}

/// The text of a file as of the commit `revision`, as in `abc1234` or
/// `abc1234^`; `None` if the file was not there then, or was not text.
pub fn text_at(path: &Path, revision: &str) -> Option<String> {
    let folder = existing(path.parent()?);
    let name = path.strip_prefix(&folder).ok()?.to_str()?;
    git(&folder, &["show", &format!("{revision}:./{name}")]).and_then(|text| String::from_utf8(text).ok())
}

/// A commit of a history.
#[derive(Clone, Debug, PartialEq)]
pub struct Logged {
    pub id: String,
    /// The id as short as git makes it.
    pub short: String,
    pub author: String,
    /// When it was made, in seconds since 1970.
    pub time: u64,
    pub subject: String,
}

/// The last `limit` commits of the branch `folder` is on, the latest first;
/// with a `file`, only those that changed it, under the names it had.
pub fn history(folder: &Path, file: Option<&Path>, limit: usize) -> Vec<Logged> {
    let count = format!("-n{limit}");
    let mut args = vec!["log", &count, "--format=%H%x1f%h%x1f%an%x1f%at%x1f%s%x1e"];
    let (folder, name) = match file {
        Some(file) => {
            let Some(folder) = file.parent().map(existing) else {
                return Vec::new();
            };
            let Some(name) = file.strip_prefix(&folder).ok().and_then(Path::to_str).map(|name| format!("./{name}")) else {
                return Vec::new();
            };
            (folder, Some(name))
        }
        None => (folder.to_path_buf(), None),
    };
    if let Some(name) = &name {
        args.extend(["--follow", "--", name]);
    }
    let Some(told) = git(&folder, &args) else {
        return Vec::new();
    };
    String::from_utf8_lossy(&told)
        .split('\u{1e}')
        .filter_map(|entry| {
            let mut fields = entry.trim_start_matches('\n').split('\u{1f}');
            Some(Logged {
                id: fields.next().filter(|id| !id.is_empty())?.to_string(),
                short: fields.next()?.to_string(),
                author: fields.next()?.to_string(),
                time: fields.next()?.parse().unwrap_or(0),
                subject: fields.next()?.to_string(),
            })
        })
        .collect()
}

/// The files the commit `id` changed, by absolute path, compared with the
/// commit before it (the first of them, for a merge).
pub fn files_of_commit(folder: &Path, id: &str) -> Vec<(PathBuf, FileStatus)> {
    let Some(top) = git(folder, &["rev-parse", "--show-toplevel"]).map(|top| PathBuf::from(String::from_utf8_lossy(&top).trim())) else {
        return Vec::new();
    };
    let parent = format!("{id}^");
    let listed = match git(folder, &["rev-parse", "-q", "--verify", &parent]) {
        Some(_) => git(folder, &["diff", "--name-status", "-z", "--no-renames", &parent, id]),
        None => git(folder, &["diff-tree", "--root", "-r", "--name-status", "-z", "--no-renames", id]),
    };
    let Some(listed) = listed else {
        return Vec::new();
    };
    let listed = String::from_utf8_lossy(&listed);
    let mut fields = listed.split('\0').filter(|field| !field.is_empty());
    // diff-tree names the commit first.
    let mut files = Vec::new();
    while let Some(state) = fields.next() {
        if state.len() > 2 {
            continue;
        }
        let Some(path) = fields.next() else {
            break;
        };
        let status = match state {
            "A" => FileStatus::Added,
            "D" => FileStatus::Deleted,
            _ => FileStatus::Modified,
        };
        files.push((top.join(path), status));
    }
    files
}

/// A name a commit goes by.
#[derive(Clone, Debug, PartialEq)]
pub enum Label {
    /// The branch the folder is on.
    Current(String),
    /// Another branch here.
    Branch(String),
    /// A branch elsewhere, as in `origin/main`.
    Remote(String),
    Tag(String),
    /// The folder is on this commit and on no branch.
    Detached,
}

impl Label {
    /// The name as it is written.
    pub fn name(&self) -> &str {
        match self {
            Label::Current(name) | Label::Branch(name) | Label::Remote(name) | Label::Tag(name) => name,
            Label::Detached => "HEAD",
        }
    }
}

/// A commit of the graph of every branch.
#[derive(Clone, Debug, PartialEq)]
pub struct GraphCommit {
    pub logged: Logged,
    /// The ids of its parents, the first parent first.
    pub parents: Vec<String>,
    /// The branches and tags at it, and HEAD if the folder is on it.
    pub labels: Vec<Label>,
}

/// The last `limit` commits of every branch, here and elsewhere, and of
/// the tags, the latest first and each before its parents.
pub fn graph(folder: &Path, limit: usize) -> Vec<GraphCommit> {
    let count = format!("-n{limit}");
    let args = ["log", "--exclude=refs/stash", "--all", "--date-order", "--decorate=full", &count, "--format=%H%x1f%h%x1f%an%x1f%at%x1f%s%x1f%P%x1f%D%x1e"];
    let Some(told) = git(folder, &args) else {
        return Vec::new();
    };
    String::from_utf8_lossy(&told)
        .split('\u{1e}')
        .filter_map(|entry| {
            let mut fields = entry.trim_start_matches('\n').split('\u{1f}');
            let logged = Logged {
                id: fields.next().filter(|id| !id.is_empty())?.to_string(),
                short: fields.next()?.to_string(),
                author: fields.next()?.to_string(),
                time: fields.next()?.parse().unwrap_or(0),
                subject: fields.next()?.to_string(),
            };
            let parents = fields.next()?.split_whitespace().map(str::to_string).collect();
            let labels = fields.next().unwrap_or_default().split(", ").filter_map(label).collect();
            Some(GraphCommit { logged, parents, labels })
        })
        .collect()
}

/// A name as `git log --decorate=full` writes it, if it is one to show.
fn label(written: &str) -> Option<Label> {
    let written = written.trim();
    if written == "HEAD" {
        return Some(Label::Detached);
    }
    if let Some(name) = written.strip_prefix("HEAD -> refs/heads/") {
        return Some(Label::Current(name.to_string()));
    }
    if let Some(name) = written.strip_prefix("tag: refs/tags/") {
        return Some(Label::Tag(name.to_string()));
    }
    if let Some(name) = written.strip_prefix("refs/heads/") {
        return Some(Label::Branch(name.to_string()));
    }
    // What a remote calls its own main branch is not one more.
    written.strip_prefix("refs/remotes/").filter(|name| !name.ends_with("/HEAD")).map(|name| Label::Remote(name.to_string()))
}

/// Runs git for a rebase: one that would ask for a message is given the
/// one it has.
fn git_rebase(folder: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(folder)
        .args(args)
        .env("GIT_EDITOR", "true")
        .stdin(Stdio::null())
        .output()
        .map_err(|cause| format!("git could not be run: {cause}"))?;
    let said = format!("{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    match output.status.success() {
        true => Ok(said.trim().to_string()),
        false => Err(said.trim().to_string()),
    }
}

/// The branch a rebase that has stopped is rebasing, if one has: its name,
/// or the commit it began on when it was on no branch.
fn rebased_branch(folder: &Path) -> Option<String> {
    ["rebase-merge", "rebase-apply"].iter().find_map(|state| {
        let path = git(folder, &["rev-parse", "--git-path", state])?;
        let path = folder.join(String::from_utf8_lossy(&path).trim());
        if !path.is_dir() {
            return None;
        }
        let head = std::fs::read_to_string(path.join("head-name")).unwrap_or_default();
        let head = head.trim();
        Some(head.strip_prefix("refs/heads/").unwrap_or(head).to_string())
    })
}

/// How a rebase that stopped is told: where, and what to do.
fn stopped_at_conflicts(folder: &Path) -> String {
    let count = unmerged(folder).len();
    let files = if count == 1 { "1 file".to_string() } else { format!("{count} files") };
    format!("The rebase stopped at a conflict in {files}. Resolve them and Continue rebase, or Give up rebase.")
}

/// The files with conflicts left to resolve, by absolute path.
fn unmerged(folder: &Path) -> Vec<PathBuf> {
    let Some(top) = git(folder, &["rev-parse", "--show-toplevel"]).map(|top| PathBuf::from(String::from_utf8_lossy(&top).trim())) else {
        return Vec::new();
    };
    let listed = git(folder, &["diff", "--name-only", "-z", "--diff-filter=U"]).unwrap_or_default();
    String::from_utf8_lossy(&listed).split('\0').filter(|name| !name.is_empty()).map(|name| top.join(name)).collect()
}

/// Puts the commits of the branch the folder is on that `onto` does not
/// have on top of `onto`, one by one. Changes not committed are put aside
/// first and brought back after. A conflict stops it: that is told, and
/// the rebase waits to be continued or given up.
pub fn rebase(folder: &Path, onto: &str) -> Result<String, String> {
    if onto.starts_with('-') {
        return Err(format!("\"{onto}\" is not a branch or a commit."));
    }
    if rebased_branch(folder).is_some() {
        return Err("A rebase is already under way: Continue rebase or Give up rebase first.".to_string());
    }
    match git_rebase(folder, &["rebase", "--autostash", onto]) {
        Ok(said) => Ok(last_line(&said).unwrap_or_else(|| "Rebased.".to_string())),
        Err(_) if rebased_branch(folder).is_some() => Ok(stopped_at_conflicts(folder)),
        Err(said) => Err(said),
    }
}

/// Goes on with a rebase that stopped at conflicts, once none is left in
/// its files: they are marked resolved, and the next commits are put on.
/// A commit whose change is already there, and so has nothing left to
/// change, is left out.
pub fn continue_rebase(folder: &Path) -> Result<String, String> {
    if rebased_branch(folder).is_none() {
        return Err("No rebase is under way.".to_string());
    }
    let files = unmerged(folder);
    for file in &files {
        let text = std::fs::read_to_string(file).unwrap_or_default();
        if !conflicts(&text).is_empty() {
            let name = file.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
            return Err(format!("{name} still has conflicts. Resolve them, save, then Continue rebase."));
        }
    }
    if !files.is_empty() {
        let mut args = vec!["add", "--"];
        let names: Vec<String> = files.iter().map(|file| file.to_string_lossy().into_owned()).collect();
        args.extend(names.iter().map(String::as_str));
        git_run(folder, &args)?;
    }
    let went_on = git_rebase(folder, &["rebase", "--continue"]).or_else(|said| {
        let emptied = rebased_branch(folder).is_some() && unmerged(folder).is_empty() && git(folder, &["diff", "--cached", "--quiet"]).is_some();
        if emptied { git_rebase(folder, &["rebase", "--skip"]) } else { Err(said) }
    });
    match went_on {
        Ok(said) => Ok(last_line(&said).unwrap_or_else(|| "Rebased.".to_string())),
        Err(_) if rebased_branch(folder).is_some() && !unmerged(folder).is_empty() => Ok(stopped_at_conflicts(folder)),
        Err(said) => Err(said),
    }
}

/// Gives up a rebase that stopped: the branch, and the files, go back to
/// what they were before it.
pub fn abort_rebase(folder: &Path) -> Result<String, String> {
    git_rebase(folder, &["rebase", "--abort"]).map(|_| "The rebase was given up; the branch is as it was before it.".to_string())
}

/// The short id git gives a commit, or the start of `id` if it cannot.
pub fn short_id(folder: &Path, id: &str) -> String {
    git(folder, &["rev-parse", "--short", "--end-of-options", id])
        .map(|short| String::from_utf8_lossy(&short).trim().to_string())
        .unwrap_or_else(|| id.chars().take(7).collect())
}

/// A commit an interactive rebase can redo.
#[derive(Clone, Debug, PartialEq)]
pub struct PlannedCommit {
    pub id: String,
    pub short: String,
    pub subject: String,
    /// The whole message.
    pub message: String,
}

/// What an interactive rebase does with a commit.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Keeps it as it is.
    Pick,
    /// Keeps it with this message.
    Reword(String),
    /// Joins it to the commit kept before it, with both messages.
    Squash,
    /// Joins it to the commit kept before it, whose message stays.
    Fixup,
    /// Leaves it out.
    Drop,
}

impl Action {
    /// The word git's todo file has for it.
    pub fn word(&self) -> &'static str {
        match self {
            Action::Pick => "pick",
            Action::Reword(_) => "reword",
            Action::Squash => "squash",
            Action::Fixup => "fixup",
            Action::Drop => "drop",
        }
    }
}

/// The commits of the branch the folder is on that come after `base`,
/// oldest first: what an interactive rebase from `base` redoes. Refused
/// when `base` is not among the branch's commits or a merge comes after it.
pub fn rebase_plan(folder: &Path, base: &str) -> Result<Vec<PlannedCommit>, String> {
    if base.starts_with('-') {
        return Err(format!("\"{base}\" is not a commit."));
    }
    if rebased_branch(folder).is_some() {
        return Err("A rebase is already under way: Continue rebase or Give up rebase first.".to_string());
    }
    if git(folder, &["merge-base", "--is-ancestor", base, "HEAD"]).is_none() {
        return Err("That commit is not one of this branch's: choose one under the folder's own commit.".to_string());
    }
    let range = format!("{base}..HEAD");
    let listed = git(folder, &["log", "--reverse", "--format=%H%x1f%h%x1f%P%x1f%B%x1e", &range]).ok_or("git could not list the commits.")?;
    let listed = String::from_utf8_lossy(&listed);
    let mut commits = Vec::new();
    for record in listed.split('\u{1e}').map(|record| record.trim_start_matches('\n')).filter(|record| !record.is_empty()) {
        let fields: Vec<&str> = record.splitn(4, '\u{1f}').collect();
        let [id, short, parents, message] = fields[..] else {
            continue;
        };
        if parents.split_whitespace().count() > 1 {
            return Err(format!("A merge ({short}) comes after that commit: an interactive rebase here works on a straight line of commits."));
        }
        let message = message.trim_end().to_string();
        let subject = message.lines().next().unwrap_or_default().to_string();
        commits.push(PlannedCommit { id: id.to_string(), short: short.to_string(), subject, message });
    }
    if commits.is_empty() {
        return Err("No commit of this branch comes after that one.".to_string());
    }
    Ok(commits)
}

/// What is wrong with a plan, if anything: a squash or a fixup needs a
/// commit kept before it to join.
pub fn plan_problem(steps: &[(String, Action)]) -> Option<String> {
    let first_kept = steps.iter().find(|(_, action)| *action != Action::Drop)?;
    matches!(first_kept.1, Action::Squash | Action::Fixup)
        .then(|| format!("The first commit kept cannot be a {}: there is no commit before it to join.", first_kept.1.word()))
}

/// Text quoted for the shell, whatever it holds.
fn shell_quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// Redoes the commits after `base` as `steps` say, in their order: each
/// commit's id with what to do with it. Changes not committed are put
/// aside first and brought back after. A conflict stops it as a plain
/// rebase stops; a new message given for a commit still applies once the
/// rebase is continued.
pub fn rebase_interactive(folder: &Path, base: &str, steps: &[(String, Action)]) -> Result<String, String> {
    if base.starts_with('-') || steps.iter().any(|(id, _)| id.starts_with('-') || id.contains(char::is_whitespace)) {
        return Err("Those are not commits.".to_string());
    }
    if rebased_branch(folder).is_some() {
        return Err("A rebase is already under way: Continue rebase or Give up rebase first.".to_string());
    }
    if let Some(problem) = plan_problem(steps) {
        return Err(problem);
    }
    // The todo file and the new messages are kept in git's own folder, which
    // a rebase that stops keeps too.
    let place = |name: &str| -> Result<PathBuf, String> {
        let path = git(folder, &["rev-parse", "--git-path", name]).ok_or("git could not say where its folder is.")?;
        Ok(folder.join(String::from_utf8_lossy(&path).trim()))
    };
    let todo_file = place("geckon-rebase-todo")?;
    let messages = place("geckon-rebase-messages")?;
    let _ = std::fs::remove_dir_all(&messages);
    let mut todo = String::new();
    for (index, (id, action)) in steps.iter().enumerate() {
        let word = if matches!(action, Action::Reword(_)) { "pick" } else { action.word() };
        todo.push_str(&format!("{word} {id}\n"));
        if let Action::Reword(message) = action {
            std::fs::create_dir_all(&messages).map_err(|cause| format!("Could not keep the new message: {cause}"))?;
            let file = messages.join(format!("{index}.txt"));
            std::fs::write(&file, format!("{}\n", message.trim_end())).map_err(|cause| format!("Could not keep the new message: {cause}"))?;
            let file = shell_quoted(&file.to_string_lossy());
            todo.push_str(&format!("exec git commit --amend --allow-empty --quiet --cleanup=strip -F {file}\n"));
        }
    }
    std::fs::write(&todo_file, todo).map_err(|cause| format!("Could not write the plan: {cause}"))?;
    let output = Command::new("git")
        .arg("-C")
        .arg(folder)
        .args(["rebase", "-i", "--autostash", base])
        .env("GIT_SEQUENCE_EDITOR", format!("cp {}", shell_quoted(&todo_file.to_string_lossy())))
        .env("GIT_EDITOR", "true")
        .stdin(Stdio::null())
        .output()
        .map_err(|cause| format!("git could not be run: {cause}"))?;
    let _ = std::fs::remove_file(&todo_file);
    let said = format!("{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    match output.status.success() {
        true => Ok(last_line(said.trim()).unwrap_or_else(|| "Rebased.".to_string())),
        false if rebased_branch(folder).is_some() && !unmerged(folder).is_empty() => Ok(stopped_at_conflicts(folder)),
        false => Err(said.trim().to_string()),
    }
}

/// A place where a merge left both sides of a change in a file, between a
/// `<<<<<<<` line and a `>>>>>>>` line. Byte offsets into the text; each
/// side is whole lines.
#[derive(Clone, Debug, PartialEq)]
pub struct Conflict {
    /// From the start of the first marker line to the end of the last.
    pub whole: Range<usize>,
    /// What this side had: the branch the folder is on.
    pub ours: Range<usize>,
    /// What the other side had: the one being merged in.
    pub theirs: Range<usize>,
}

/// Which side of a conflict is taken.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Side {
    Ours,
    Theirs,
    /// Ours, then theirs.
    Both,
}

/// The conflicts in a text, in order. Marker lines that do not make up a
/// whole conflict are passed over.
pub fn conflicts(text: &str) -> Vec<Conflict> {
    enum In {
        Nothing,
        Ours { start: usize, ours: usize },
        Base { start: usize, ours: Range<usize> },
        Theirs { start: usize, ours: Range<usize>, theirs: usize },
    }
    let is_marker = |line: &str, marker: &str| line.strip_prefix(marker).is_some_and(|rest| rest.is_empty() || rest.starts_with(' '));
    let mut found = Vec::new();
    let mut state = In::Nothing;
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        let (start, end) = (at, at + line.len());
        at = end;
        let bare = line.trim_end_matches(['\n', '\r']);
        state = match state {
            _ if is_marker(bare, "<<<<<<<") => In::Ours { start, ours: end },
            In::Ours { start: from, ours } if is_marker(bare, "|||||||") => In::Base { start: from, ours: ours..start },
            In::Ours { start: from, ours } if bare == "=======" => In::Theirs { start: from, ours: ours..start, theirs: end },
            In::Base { start: from, ours } if bare == "=======" => In::Theirs { start: from, ours, theirs: end },
            In::Theirs { start: from, ours, theirs } if is_marker(bare, ">>>>>>>") => {
                found.push(Conflict { whole: from..end, ours, theirs: theirs..start });
                In::Nothing
            }
            state => state,
        };
    }
    found
}

/// What a conflict is to be replaced with when `side` is taken.
pub fn resolution(text: &str, conflict: &Conflict, side: Side) -> String {
    match side {
        Side::Ours => text[conflict.ours.clone()].to_string(),
        Side::Theirs => text[conflict.theirs.clone()].to_string(),
        Side::Both => format!("{}{}", &text[conflict.ours.clone()], &text[conflict.theirs.clone()]),
    }
}

/// The message git has ready for the commit that ends a merge, as in
/// "Merge branch 'feature'".
pub fn merge_message(folder: &Path) -> Option<String> {
    let file = git(folder, &["rev-parse", "--git-path", "MERGE_MSG"])?;
    let file = folder.join(String::from_utf8_lossy(&file).trim());
    let text = std::fs::read_to_string(file).ok()?;
    let message: Vec<&str> = text.lines().filter(|line| !line.starts_with('#')).collect();
    Some(message.join("\n").trim().to_string()).filter(|message| !message.is_empty())
}

/// Gives up a merge that stopped at conflicts: the files go back to what
/// they were before it.
pub fn abort_merge(folder: &Path) -> Result<String, String> {
    git_run(folder, &["merge", "--abort"]).map(|_| "The merge was given up; the files are as they were before it.".to_string())
}

/// A set of changes put aside.
#[derive(Clone, Debug, PartialEq)]
pub struct Stashed {
    /// As git names it, `stash@{0}` for the latest.
    pub name: String,
    pub message: String,
}

/// Puts every change in the folder aside, new files included, under
/// `message`; the folder is then as the last commit has it.
pub fn stash(folder: &Path, message: &str) -> Result<String, String> {
    if snapshot(folder).files.is_empty() {
        return Err("There is nothing to put aside: no file has changed.".to_string());
    }
    let message = if message.trim().is_empty() { "geckon" } else { message.trim() };
    git_run(folder, &["stash", "push", "--quiet", "--include-untracked", "--message", message])?;
    Ok(format!("Put the changes aside as \"{message}\"."))
}

/// What has been put aside, the latest first.
pub fn stashes(folder: &Path) -> Vec<Stashed> {
    let Some(listed) = git(folder, &["stash", "list", "--format=%gd%x1f%s"]) else {
        return Vec::new();
    };
    String::from_utf8_lossy(&listed)
        .lines()
        .filter_map(|line| line.split_once('\u{1f}'))
        .map(|(name, message)| Stashed { name: name.to_string(), message: message.to_string() })
        .collect()
}

/// Brings changes put aside back into the folder, and forgets them once
/// they are back. If they clash with changes made since, they stay put
/// aside, and the files have conflicts to resolve.
pub fn unstash(folder: &Path, stashed: &Stashed) -> Result<String, String> {
    if !stashed.name.starts_with("stash@{") {
        return Err(format!("\"{}\" is not something put aside.", stashed.name));
    }
    git_run(folder, &["stash", "pop", "--quiet", &stashed.name])?;
    Ok(format!("Brought back \"{}\".", stashed.message))
}

/// A commit, as far as a line it last changed tells of it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Commit {
    pub id: String,
    pub author: String,
    /// When it was written, in seconds since 1970.
    pub time: u64,
    /// The first line of its message.
    pub summary: String,
}

/// Which commit last changed each line of a file, as the file was at the
/// last commit.
#[derive(Debug, Default, PartialEq)]
pub struct FileBlame {
    /// The commit the file was looked at in.
    pub head: String,
    commits: Vec<Commit>,
    /// For every line of the committed file, its commit among `commits`.
    lines: Vec<u32>,
}

impl FileBlame {
    /// The commit that last changed a line of the committed file.
    pub fn line(&self, line: usize) -> Option<&Commit> {
        self.commits.get(*self.lines.get(line)? as usize)
    }
}

/// The commit the repository of the file at `path` is at.
pub fn head(path: &Path) -> Option<String> {
    let head = git(path.parent()?, &["rev-parse", "HEAD"])?;
    Some(String::from_utf8_lossy(&head).trim().to_string())
}

/// Who last changed each line of the file at `path`, as of the last
/// commit. `None` if git does not have the file.
pub fn blame(path: &Path) -> Option<FileBlame> {
    let name = path.file_name()?.to_str()?;
    let head = head(path)?;
    let told = git(path.parent()?, &["blame", "--porcelain", &head, "--", &format!("./{name}")])?;
    Some(read_blame(head, &String::from_utf8_lossy(&told)))
}

/// Reads what `git blame --porcelain` printed: for each line of the file
/// the commit, then, the first time a commit comes up, what is known of
/// it, then the line itself after a tab.
fn read_blame(head: String, told: &str) -> FileBlame {
    let mut blame = FileBlame {
        head,
        ..FileBlame::default()
    };
    let mut seen: HashMap<&str, u32> = HashMap::new();
    let mut current = None;
    for line in told.lines() {
        if line.starts_with('\t') {
            continue;
        }
        let (key, value) = line.split_once(' ').unwrap_or((line, ""));
        if matches!(key.len(), 40 | 64) && key.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            let at = *seen.entry(key).or_insert_with(|| {
                blame.commits.push(Commit {
                    id: key.to_string(),
                    ..Commit::default()
                });
                blame.commits.len() as u32 - 1
            });
            blame.lines.push(at);
            current = Some(at as usize);
            continue;
        }
        let Some(commit) = current.map(|at| &mut blame.commits[at]) else {
            continue;
        };
        match key {
            "author" => commit.author = value.to_string(),
            "author-time" => commit.time = value.parse().unwrap_or_default(),
            "summary" => commit.summary = value.to_string(),
            _ => {}
        }
    }
    blame
}

/// How long before `now` something was, in words. Both are in seconds.
pub fn ago(then: u64, now: u64) -> String {
    const MINUTE: u64 = 60;
    const HOUR: u64 = 60 * MINUTE;
    const DAY: u64 = 24 * HOUR;
    let passed = now.saturating_sub(then);
    let (count, unit) = match passed {
        _ if passed < MINUTE => return "just now".to_string(),
        _ if passed < HOUR => (passed / MINUTE, "minute"),
        _ if passed < DAY => (passed / HOUR, "hour"),
        _ if passed < 30 * DAY => (passed / DAY, "day"),
        _ if passed < 365 * DAY => (passed / (30 * DAY), "month"),
        _ => (passed / (365 * DAY), "year"),
    };
    format!("{count} {unit}{} ago", if count == 1 { "" } else { "s" })
}

/// A stretch of lines that differs from the last commit: the lines that
/// are there now, and the lines of the committed text they took the place
/// of. Either can be empty, for lines that were only added or only removed.
#[derive(Clone, Debug, PartialEq)]
pub struct Hunk {
    /// Zero-based line numbers in the text as it is now.
    pub new: std::ops::Range<usize>,
    /// Zero-based line numbers in the committed text.
    pub old: std::ops::Range<usize>,
}

/// The stretches of `current` that differ from `base`, in order.
pub fn hunks(base: &str, current: &str) -> Vec<Hunk> {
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
    let new = &new[prefix..new.len() - suffix];

    // Walk the two sides along their longest common subsequence, gathering
    // each run of differing lines into a hunk.
    let common = common_lengths(old, new);
    let width = new.len() + 1;
    let mut hunks = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < old.len() || j < new.len() {
        let (hunk_i, hunk_j) = (i, j);
        while i < old.len() || j < new.len() {
            let same = i < old.len() && j < new.len() && old[i] == new[j];
            if same {
                break;
            }
            let take_old = match &common {
                // Without a table the whole middle is one hunk.
                None => i < old.len(),
                Some(common) => {
                    j == new.len() || (i < old.len() && common[(i + 1) * width + j] >= common[i * width + j + 1])
                }
            };
            if take_old {
                i += 1;
            } else {
                j += 1;
            }
        }
        if i > hunk_i || j > hunk_j {
            hunks.push(Hunk {
                new: prefix + hunk_j..prefix + j,
                old: prefix + hunk_i..prefix + i,
            });
        }
        // Step over the line the two sides share.
        if i < old.len() && j < new.len() {
            i += 1;
            j += 1;
        }
    }
    hunks
}

/// A stretch that differs from the last commit, by what it says rather
/// than by where it is: the committed lines, the lines there are now, and
/// the committed line it begins at. That is what a choice among the changes
/// of a file is remembered by, so that it is still known for what it was
/// when the choice is acted on.
#[derive(Clone, Debug, PartialEq)]
pub struct HunkText {
    /// The zero-based line of the committed text it begins at.
    pub at: usize,
    pub old: Vec<String>,
    pub new: Vec<String>,
}

/// How much of what has changed in a file goes into the next commit.
#[derive(Clone, Debug, PartialEq)]
pub enum Share {
    All,
    None,
    /// Everything but these changes.
    AllBut(Vec<HunkText>),
}

/// The stretches of `current` that differ from `base`, with their text.
pub fn hunk_texts(base: &str, current: &str) -> Vec<HunkText> {
    let old: Vec<&str> = base.lines().collect();
    let new: Vec<&str> = current.lines().collect();
    let texts = |lines: &[&str]| lines.iter().map(|line| line.to_string()).collect();
    let hunks = hunks(base, current).into_iter();
    hunks.map(|hunk| HunkText { at: hunk.old.start, old: texts(&old[hunk.old]), new: texts(&new[hunk.new]) }).collect()
}

/// The committed text with the changes made to it since, all but those
/// `left_out`: what a commit of only some of a file's changes holds. It is
/// an error if one that is to be left out is not among the changes there
/// are, for then the file is no longer what the choice was made on.
pub fn text_with(base: &str, current: &str, left_out: &[HunkText]) -> Result<String, String> {
    let changes = hunk_texts(base, current);
    if left_out.iter().any(|left| !changes.contains(left)) {
        return Err("has changed since its changes were chosen: look at them again".to_string());
    }
    // Lines are taken whole, with the ends they have in their own text.
    let old: Vec<&str> = base.split_inclusive('\n').collect();
    let new: Vec<&str> = current.split_inclusive('\n').collect();
    let mut text = String::with_capacity(current.len().max(base.len()));
    let mut add = |lines: &[&str]| {
        for line in lines {
            // Only the last line of a text can be without an end, and
            // here it may no longer be the last.
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(line);
        }
    };
    let mut done = 0;
    for (hunk, change) in hunks(base, current).into_iter().zip(&changes) {
        add(&old[done..hunk.old.start]);
        match left_out.contains(change) {
            true => add(&old[hunk.old.clone()]),
            false => add(&new[hunk.new]),
        }
        done = hunk.old.end;
    }
    add(&old[done..]);
    Ok(text)
}

/// The marks for the gutter: each changed line of the text as it is now,
/// which has `line_count` lines, and how it changed.
pub fn line_marks(hunks: &[Hunk], line_count: usize) -> Vec<(usize, LineChange)> {
    let mut marks = Vec::new();
    for hunk in hunks {
        // Lines that replace old ones count as modified, extra ones as added.
        for (offset, line) in hunk.new.clone().enumerate() {
            let change = if offset < hunk.old.len() { LineChange::Modified } else { LineChange::Added };
            marks.push((line, change));
        }
        // A pure deletion leaves its mark on the line that follows it.
        if hunk.new.is_empty() && line_count > 0 {
            marks.push((hunk.new.start.min(line_count - 1), LineChange::RemovedAbove));
        }
    }
    marks
}

/// The lines of `current` that differ from `base`, as zero-based line
/// numbers in order.
#[cfg(test)]
pub fn changed_lines(base: &str, current: &str) -> Vec<(usize, LineChange)> {
    line_marks(&hunks(base, current), current.lines().count())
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

    /// Gives the repository an author of its own, so that commits can be made
    /// in it whatever the machine's git settings are.
    pub fn set_author(folder: &TempProject) {
        for (key, value) in [("user.name", "test"), ("user.email", "test@example.com")] {
            super::git_run(&folder.root, &["config", key, value]).unwrap();
        }
    }

    /// Makes `folder` a repository on branch `trunk` with everything in it
    /// committed.
    pub fn init_repo(folder: &TempProject) {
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
    use super::testing::init_repo;
    use super::*;
    use crate::project::testing::TempProject;

    /// Commits everything in the folder with `message`.
    fn commit(folder: &TempProject, message: &str) {
        commit_all(&folder.root, message).unwrap();
    }

    /// Runs git in the folder, which must succeed.
    fn run(folder: &TempProject, args: &[&str]) {
        git_run(&folder.root, args).unwrap_or_else(|said| panic!("git {args:?}: {said}"));
    }

    #[test]
    fn the_graph_has_every_branch_with_its_parents_and_names() {
        let folder = TempProject::new(&[("a.txt", "one\n")]);
        init_repo(&folder);
        super::testing::set_author(&folder);
        run(&folder, &["switch", "-q", "-c", "feature"]);
        folder.write("b.txt", "feature\n");
        commit(&folder, "feature work");
        run(&folder, &["switch", "-q", "trunk"]);
        folder.write("a.txt", "two\n");
        commit(&folder, "trunk work");
        run(&folder, &["tag", "v1"]);
        run(&folder, &["merge", "-q", "--no-edit", "feature"]);
        run(&folder, &["stash", "list"]);

        let laid = graph(&folder.root, 100);
        let subjects: Vec<&str> = laid.iter().map(|commit| commit.logged.subject.as_str()).collect();
        assert_eq!(subjects.len(), 4, "{subjects:?}");
        assert_eq!(subjects[0], "Merge branch 'feature' into trunk");
        assert_eq!(subjects[3], "first");
        let merge = &laid[0];
        assert_eq!(merge.labels, [Label::Current("trunk".into())]);
        assert_eq!(merge.parents.len(), 2);
        let feature = laid.iter().find(|commit| commit.logged.subject == "feature work").unwrap();
        assert_eq!(feature.labels, [Label::Branch("feature".into())]);
        assert_eq!(merge.parents[1], feature.logged.id);
        assert!(laid.iter().find(|commit| commit.logged.subject == "trunk work").unwrap().labels.contains(&Label::Tag("v1".into())));
        assert!(laid[3].parents.is_empty());

        // Off any branch, HEAD is named; a branch elsewhere is, but not its HEAD.
        assert_eq!(label("HEAD"), Some(Label::Detached));
        assert_eq!(label("refs/remotes/origin/main"), Some(Label::Remote("origin/main".into())));
        assert_eq!(label("refs/remotes/origin/HEAD"), None);
        assert_eq!(graph(&folder.root, 2).len(), 2);
    }

    #[test]
    fn a_branch_is_rebased_onto_another_and_its_changes_kept() {
        let folder = TempProject::new(&[("a.txt", "one\n"), ("b.txt", "b\n")]);
        init_repo(&folder);
        super::testing::set_author(&folder);
        run(&folder, &["switch", "-q", "-c", "feature"]);
        folder.write("b.txt", "b on feature\n");
        commit(&folder, "feature work");
        run(&folder, &["switch", "-q", "trunk"]);
        folder.write("a.txt", "two\n");
        commit(&folder, "trunk work");
        run(&folder, &["switch", "-q", "feature"]);
        // A change not committed comes through.
        folder.write("c.txt", "not committed\n");
        folder.write("a.txt", "two\n");
        assert_eq!(rebase(&folder.root, "trunk").unwrap(), "Successfully rebased and updated refs/heads/feature.");
        let subjects: Vec<String> = history(&folder.root, None, 10).into_iter().map(|commit| commit.subject).collect();
        assert_eq!(subjects, ["feature work", "trunk work", "first"]);
        assert_eq!(folder.read("c.txt"), "not committed\n");
        assert_eq!(snapshot(&folder.root).rebasing, None);
        assert!(rebase(&folder.root, "--root").is_err());
        assert!(rebase(&folder.root, "nowhere").is_err());
    }

    #[test]
    fn a_rebase_that_stops_at_a_conflict_is_continued_or_given_up() {
        let folder = TempProject::new(&[("a.txt", "one\n")]);
        init_repo(&folder);
        super::testing::set_author(&folder);
        run(&folder, &["switch", "-q", "-c", "feature"]);
        folder.write("a.txt", "feature\n");
        commit(&folder, "feature changes a");
        folder.write("b.txt", "more\n");
        commit(&folder, "feature adds b");
        run(&folder, &["switch", "-q", "trunk"]);
        folder.write("a.txt", "trunk\n");
        commit(&folder, "trunk changes a");
        run(&folder, &["switch", "-q", "feature"]);

        let said = rebase(&folder.root, "trunk").unwrap();
        assert_eq!(said, "The rebase stopped at a conflict in 1 file. Resolve them and Continue rebase, or Give up rebase.");
        let seen = snapshot(&folder.root);
        assert_eq!(seen.rebasing.as_deref(), Some("feature"));
        assert_eq!(seen.files.get(&folder.path("a.txt")), Some(&FileStatus::Conflicted));
        assert!(rebase(&folder.root, "trunk").is_err());
        // Not while a conflict is left.
        assert!(continue_rebase(&folder.root).unwrap_err().contains("a.txt still has conflicts"));

        // Given up, all is as it was.
        abort_rebase(&folder.root).unwrap();
        assert_eq!(snapshot(&folder.root).rebasing, None);
        assert_eq!(folder.read("a.txt"), "feature\n");

        // Resolved, it goes on to the end.
        rebase(&folder.root, "trunk").unwrap();
        let text = folder.read("a.txt");
        let conflict = conflicts(&text)[0].clone();
        folder.write("a.txt", &text.replacen(&text[conflict.whole.clone()], "trunk and feature\n", 1));
        assert_eq!(continue_rebase(&folder.root).unwrap(), "Successfully rebased and updated refs/heads/feature.");
        let subjects: Vec<String> = history(&folder.root, None, 10).into_iter().map(|commit| commit.subject).collect();
        assert_eq!(subjects, ["feature adds b", "feature changes a", "trunk changes a", "first"]);
        assert_eq!((folder.read("a.txt"), snapshot(&folder.root).rebasing), ("trunk and feature\n".to_string(), None));
        assert!(continue_rebase(&folder.root).is_err());
    }

    #[test]
    fn a_commit_a_rebase_finds_already_there_is_left_out() {
        let folder = TempProject::new(&[("a.txt", "one\n")]);
        init_repo(&folder);
        super::testing::set_author(&folder);
        run(&folder, &["switch", "-q", "-c", "feature"]);
        folder.write("a.txt", "feature\n");
        commit(&folder, "feature changes a");
        run(&folder, &["switch", "-q", "trunk"]);
        folder.write("a.txt", "trunk\n");
        commit(&folder, "trunk changes a");
        run(&folder, &["switch", "-q", "feature"]);
        rebase(&folder.root, "trunk").unwrap();
        // Resolved by taking trunk's side, the commit changes nothing.
        folder.write("a.txt", "trunk\n");
        continue_rebase(&folder.root).unwrap();
        let subjects: Vec<String> = history(&folder.root, None, 10).into_iter().map(|commit| commit.subject).collect();
        assert_eq!(subjects, ["trunk changes a", "first"]);
        assert_eq!(snapshot(&folder.root).rebasing, None);
    }

    /// A branch with five commits after "first", each adding a file.
    fn five_commits() -> TempProject {
        let folder = TempProject::new(&[("a.txt", "one\n")]);
        init_repo(&folder);
        super::testing::set_author(&folder);
        for (file, subject) in [("b.txt", "add b"), ("c.txt", "add c"), ("d.txt", "add d"), ("e.txt", "fix b"), ("f.txt", "add f")] {
            folder.write(file, &format!("{subject}\n"));
            commit(&folder, subject);
        }
        folder
    }

    fn messages(folder: &TempProject) -> Vec<String> {
        let listed = git(&folder.root, &["log", "--format=%B%x1e"]).unwrap();
        String::from_utf8_lossy(&listed).split('\u{1e}').map(str::trim).filter(|message| !message.is_empty()).map(str::to_string).collect()
    }

    #[test]
    fn an_interactive_rebase_reorders_drops_joins_and_rewords() {
        let folder = five_commits();
        let first = history(&folder.root, None, 10).last().unwrap().id.clone();
        let plan = rebase_plan(&folder.root, &first).unwrap();
        let subjects: Vec<&str> = plan.iter().map(|commit| commit.subject.as_str()).collect();
        assert_eq!(subjects, ["add b", "add c", "add d", "fix b", "add f"]);
        let id = |subject: &str| plan.iter().find(|commit| commit.subject == subject).unwrap().id.clone();

        // A change not committed is kept through it.
        folder.write("a.txt", "not committed\n");
        let steps = vec![
            (id("add b"), Action::Reword("add b, said better\n\nWith a body.".into())),
            (id("fix b"), Action::Fixup),
            (id("add d"), Action::Pick),
            (id("add c"), Action::Squash),
            (id("add f"), Action::Drop),
        ];
        assert_eq!(rebase_interactive(&folder.root, &first, &steps).unwrap(), "Successfully rebased and updated refs/heads/trunk.");
        assert_eq!(messages(&folder), ["add d\n\nadd c", "add b, said better\n\nWith a body.", "first"]);
        assert!(folder.path("e.txt").exists() && folder.path("c.txt").exists() && !folder.path("f.txt").exists());
        assert_eq!(folder.read("a.txt"), "not committed\n");
        assert_eq!(snapshot(&folder.root).rebasing, None);
    }

    #[test]
    fn a_plan_that_cannot_work_is_refused() {
        let folder = five_commits();
        let all = history(&folder.root, None, 10);
        let (first, head) = (all.last().unwrap().id.clone(), all[0].id.clone());
        let plan = rebase_plan(&folder.root, &first).unwrap();
        let mut steps: Vec<(String, Action)> = plan.iter().map(|commit| (commit.id.clone(), Action::Pick)).collect();
        steps[0].1 = Action::Drop;
        steps[1].1 = Action::Squash;
        assert_eq!(
            rebase_interactive(&folder.root, &first, &steps).unwrap_err(),
            "The first commit kept cannot be a squash: there is no commit before it to join."
        );
        assert_eq!(history(&folder.root, None, 10)[0].id, head);
        assert_eq!(rebase_plan(&folder.root, &head).unwrap_err(), "No commit of this branch comes after that one.");
        assert!(rebase_plan(&folder.root, "--root").is_err());
        // Not a commit of this branch, and not past a merge.
        run(&folder, &["switch", "-q", "-c", "side", &first]);
        folder.write("s.txt", "side\n");
        commit(&folder, "side work");
        let side = history(&folder.root, None, 1)[0].id.clone();
        run(&folder, &["switch", "-q", "trunk"]);
        assert!(rebase_plan(&folder.root, &side).unwrap_err().starts_with("That commit is not one of this branch's"));
        run(&folder, &["merge", "-q", "--no-edit", "side"]);
        assert!(rebase_plan(&folder.root, &first).unwrap_err().starts_with("A merge ("));
        // Everything dropped leaves the branch at the base.
        let after_merge = history(&folder.root, None, 1)[0].id.clone();
        folder.write("g.txt", "g\n");
        commit(&folder, "add g");
        let steps: Vec<(String, Action)> = rebase_plan(&folder.root, &after_merge).unwrap().into_iter().map(|commit| (commit.id, Action::Drop)).collect();
        rebase_interactive(&folder.root, &after_merge, &steps).unwrap();
        assert_eq!(history(&folder.root, None, 1)[0].id, after_merge);
    }

    #[test]
    fn a_reordered_rebase_that_conflicts_is_continued_and_keeps_its_new_message() {
        let folder = TempProject::new(&[("a.txt", "one\n")]);
        init_repo(&folder);
        super::testing::set_author(&folder);
        folder.write("a.txt", "two\n");
        commit(&folder, "two");
        folder.write("a.txt", "three\n");
        commit(&folder, "three");
        let first = history(&folder.root, None, 10).last().unwrap().id.clone();
        let plan = rebase_plan(&folder.root, &first).unwrap();
        // "three" before "two" cannot apply cleanly.
        let steps = vec![(plan[1].id.clone(), Action::Reword("three, first".into())), (plan[0].id.clone(), Action::Pick)];
        let said = rebase_interactive(&folder.root, &first, &steps).unwrap();
        assert_eq!(said, "The rebase stopped at a conflict in 1 file. Resolve them and Continue rebase, or Give up rebase.");
        assert_eq!(snapshot(&folder.root).rebasing.as_deref(), Some("trunk"));
        folder.write("a.txt", "three\n");
        // "two" then meets "three" too.
        let said = continue_rebase(&folder.root).unwrap();
        assert!(said.starts_with("The rebase stopped at a conflict"), "{said}");
        folder.write("a.txt", "two after three\n");
        assert_eq!(continue_rebase(&folder.root).unwrap(), "Successfully rebased and updated refs/heads/trunk.");
        assert_eq!(messages(&folder), ["two", "three, first", "first"]);
        assert_eq!(folder.read("a.txt"), "two after three\n");
    }

    #[test]
    fn the_history_of_a_branch_and_of_a_file_is_told() {
        let folder = TempProject::new(&[("a.txt", "one\n"), ("b.txt", "b\n")]);
        init_repo(&folder);
        super::testing::set_author(&folder);
        folder.write("a.txt", "one\ntwo\n");
        commit(&folder, "Second line");
        folder.write("b.txt", "B\n");
        folder.write("c.txt", "new\n");
        std::fs::remove_file(folder.path("a.txt")).unwrap();
        commit(&folder, "Third: b, c, no a");

        let all = history(&folder.root, None, 10);
        let subjects: Vec<&str> = all.iter().map(|logged| logged.subject.as_str()).collect();
        assert_eq!(subjects, ["Third: b, c, no a", "Second line", "first"]);
        assert!(all.iter().all(|logged| logged.id.len() == 40 && logged.id.starts_with(&logged.short) && logged.author == "test" && logged.time > 0));
        assert_eq!(history(&folder.root, None, 1).len(), 1);
        // Of one file, only the commits that changed it, also once it is gone.
        let of_a: Vec<String> = history(&folder.root, Some(&folder.path("a.txt")), 10).into_iter().map(|logged| logged.subject).collect();
        assert_eq!(of_a, ["Third: b, c, no a", "Second line", "first"]);
        let of_c: Vec<String> = history(&folder.root, Some(&folder.path("c.txt")), 10).into_iter().map(|logged| logged.subject).collect();
        assert_eq!(of_c, ["Third: b, c, no a"]);

        // What a commit changed, and the texts on either side of it.
        let root = std::fs::canonicalize(&folder.root).unwrap();
        let mut files = files_of_commit(&folder.root, &all[0].id);
        files.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(files, [(root.join("a.txt"), FileStatus::Deleted), (root.join("b.txt"), FileStatus::Modified), (root.join("c.txt"), FileStatus::Added)]);
        // The first commit is compared with nothing.
        let mut first = files_of_commit(&folder.root, &all[2].id);
        first.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(first, [(root.join("a.txt"), FileStatus::Added), (root.join("b.txt"), FileStatus::Added)]);
        assert_eq!(text_at(&folder.path("a.txt"), &all[1].id).as_deref(), Some("one\ntwo\n"));
        assert_eq!(text_at(&folder.path("a.txt"), &format!("{}^", all[1].id)).as_deref(), Some("one\n"));
        assert_eq!(text_at(&folder.path("a.txt"), &all[0].id), None);
        assert_eq!(text_at(&folder.path("c.txt"), &format!("{}^", all[0].id)), None);
        // Outside a repository there is no history.
        let elsewhere = TempProject::new(&[("x.txt", "")]);
        assert_eq!(history(&elsewhere.root, None, 10), []);
    }

    #[test]
    fn conflicts_are_found_and_resolved() {
        let text = "keep\n<<<<<<< HEAD\nours 1\nours 2\n=======\ntheirs\n>>>>>>> feature\nmiddle\n<<<<<<< HEAD\nx\n||||||| base\nold\n=======\n>>>>>>> feature\nend";
        let found = conflicts(text);
        assert_eq!(found.len(), 2);
        assert_eq!(&text[found[0].ours.clone()], "ours 1\nours 2\n");
        assert_eq!(&text[found[0].theirs.clone()], "theirs\n");
        assert_eq!(&text[found[0].whole.clone()], "<<<<<<< HEAD\nours 1\nours 2\n=======\ntheirs\n>>>>>>> feature\n");
        // The common base of three-way markers is no side's.
        assert_eq!(&text[found[1].ours.clone()], "x\n");
        assert_eq!(&text[found[1].theirs.clone()], "");
        assert_eq!(resolution(text, &found[0], Side::Ours), "ours 1\nours 2\n");
        assert_eq!(resolution(text, &found[0], Side::Theirs), "theirs\n");
        assert_eq!(resolution(text, &found[0], Side::Both), "ours 1\nours 2\ntheirs\n");
        assert_eq!(resolution(text, &found[1], Side::Theirs), "");
        // Lines that only look like markers, or a conflict never closed,
        // are not conflicts.
        assert_eq!(conflicts("<<<<<<<< not\n=======\n>>>>>>>>\n"), []);
        assert_eq!(conflicts("<<<<<<< HEAD\na\n=======\nb\n"), []);
        assert_eq!(conflicts("a\r\n<<<<<<< HEAD\r\na\r\n=======\r\nb\r\n>>>>>>> x\r\n").len(), 1);
    }

    #[test]
    fn a_merge_that_stops_at_conflicts_is_seen_and_ended_by_a_commit() {
        let folder = TempProject::new(&[("a.txt", "one\ntwo\n"), ("b.txt", "b\n")]);
        init_repo(&folder);
        super::testing::set_author(&folder);
        git_run(&folder.root, &["switch", "--quiet", "--create", "feature"]).unwrap();
        folder.write("a.txt", "one\ntheirs\n");
        commit(&folder, "Theirs");
        git_run(&folder.root, &["switch", "--quiet", "trunk"]).unwrap();
        folder.write("a.txt", "one\nours\n");
        folder.write("b.txt", "B\n");
        commit(&folder, "Ours");
        assert!(git_run(&folder.root, &["merge", "--no-edit", "feature"]).is_err());

        let seen = snapshot(&folder.root);
        assert!(seen.merging);
        let root = std::fs::canonicalize(&folder.root).unwrap();
        assert_eq!(seen.files.get(&root.join("a.txt")), Some(&FileStatus::Conflicted));
        let text = folder.read("a.txt");
        let found = conflicts(&text);
        assert_eq!(found.len(), 1);
        assert_eq!(resolution(&text, &found[0], Side::Both), "ours\ntheirs\n");

        // Given up, the folder is as it was.
        abort_merge(&folder.root).unwrap();
        assert!(!snapshot(&folder.root).merging);
        assert_eq!(folder.read("a.txt"), "one\nours\n");

        // Resolved and committed, the merge is over and has both parents.
        assert!(git_run(&folder.root, &["merge", "--no-edit", "feature"]).is_err());
        folder.write("a.txt", "one\nours\ntheirs\n");
        commit(&folder, "Merge feature");
        let seen = snapshot(&folder.root);
        assert!(!seen.merging && seen.files.is_empty());
        let parents = git_run(&folder.root, &["log", "-1", "--format=%P"]).unwrap();
        assert_eq!(parents.split_whitespace().count(), 2);
    }

    #[test]
    fn changes_are_put_aside_and_brought_back() {
        let folder = TempProject::new(&[("a.txt", "one\n")]);
        init_repo(&folder);
        super::testing::set_author(&folder);
        assert_eq!(stash(&folder.root, "x"), Err("There is nothing to put aside: no file has changed.".to_string()));
        folder.write("a.txt", "one\ntwo\n");
        folder.write("new.txt", "new\n");
        assert_eq!(stash(&folder.root, "  half done "), Ok("Put the changes aside as \"half done\".".to_string()));
        assert_eq!(folder.read("a.txt"), "one\n");
        assert!(!folder.path("new.txt").exists());
        folder.write("a.txt", "one\nother\n");
        stash(&folder.root, "").unwrap();
        let listed = stashes(&folder.root);
        assert_eq!(listed.iter().map(|stashed| stashed.name.as_str()).collect::<Vec<_>>(), ["stash@{0}", "stash@{1}"]);
        assert!(listed[0].message.ends_with("geckon") && listed[1].message.ends_with("half done"), "{listed:?}");

        // The older one, by name; the newer one stays aside.
        assert_eq!(unstash(&folder.root, &listed[1]), Ok(format!("Brought back \"{}\".", listed[1].message)));
        assert_eq!((folder.read("a.txt").as_str(), folder.read("new.txt").as_str()), ("one\ntwo\n", "new\n"));
        assert_eq!(stashes(&folder.root).len(), 1);
        // One that clashes with what is in the folder now is not lost.
        assert!(unstash(&folder.root, &stashes(&folder.root)[0]).is_err());
        assert_eq!(stashes(&folder.root).len(), 1);
        assert!(unstash(&folder.root, &Stashed { name: "--all".into(), message: String::new() }).is_err());
    }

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
        // The stretches themselves say which committed lines each replaces.
        assert_eq!(hunks(base, "a\nx\ny\nz\nd\ne\n"), [Hunk { new: 1..4, old: 1..3 }]);
        assert_eq!(hunks(base, "a\nb\nd\ne\n"), [Hunk { new: 2..2, old: 2..3 }]);
        assert_eq!(hunks(base, base), []);
        // A file git does not have yet is new from top to bottom.
        assert_eq!(changed_lines("", "x\ny\n"), [(0, Added), (1, Added)]);
        // Removing the end marks the last line that is left.
        assert_eq!(changed_lines(base, "a\nb\n"), [(1, RemovedAbove)]);
        assert_eq!(changed_lines(base, ""), []);
    }

    #[test]
    fn every_line_is_traced_to_the_commit_that_last_changed_it() {
        let folder = TempProject::new(&[("a.rs", "one\ntwo\nthree\n")]);
        assert_eq!(blame(&folder.path("a.rs")), None);
        init_repo(&folder);
        folder.write("a.rs", "one\nTWO\nthree\nfour\n");
        folder.write("new.rs", "fresh\n");
        testing::set_author(&folder);
        git_run(&folder.root, &["commit", "-q", "-m", "second: two lines", "--", "a.rs"]).unwrap();

        let found = blame(&folder.path("a.rs")).expect("the file is committed");
        assert_eq!(Some(&found.head), head(&folder.path("a.rs")).as_ref());
        let summaries: Vec<&str> = (0..4).map(|line| found.line(line).unwrap().summary.as_str()).collect();
        assert_eq!(summaries, ["first", "second: two lines", "first", "second: two lines"]);
        let last = found.line(3).unwrap();
        assert_eq!((last.author.as_str(), last.id.as_str()), ("test", found.head.as_str()));
        assert!(last.time > 1_600_000_000);
        assert_eq!(found.line(4), None);
        // A file git was never given has no history.
        assert_eq!(blame(&folder.path("new.rs")), None);
    }

    #[test]
    fn some_of_the_changes_to_a_text_are_taken() {
        let base = "one\ntwo\nthree\nfour\nfive\n";
        let current = "one\nTWO\nthree\nfive\nsix\n";
        let changes = hunk_texts(base, current);
        let told: Vec<String> = changes.iter().map(|change| format!("{}: {:?} -> {:?}", change.at, change.old, change.new)).collect();
        assert_eq!(told, ["1: [\"two\"] -> [\"TWO\"]", "3: [\"four\"] -> []", "5: [] -> [\"six\"]"]);
        // With nothing left out it is the text as it is now; with all of
        // it left out, the committed one.
        assert_eq!(text_with(base, current, &[]).unwrap(), current);
        assert_eq!(text_with(base, current, &changes).unwrap(), base);
        assert_eq!(text_with(base, current, &changes[1..]).unwrap(), "one\nTWO\nthree\nfour\nfive\n");
        assert_eq!(text_with(base, current, &[changes[0].clone(), changes[2].clone()]).unwrap(), "one\ntwo\nthree\nfive\n");
        assert_eq!(text_with(base, current, &changes[..2]).unwrap(), "one\ntwo\nthree\nfour\nfive\nsix\n");
        // A change that is not there any more is not guessed at.
        let gone = HunkText { at: 1, old: vec!["two".to_string()], new: vec!["2".to_string()] };
        assert!(text_with(base, current, &[gone]).unwrap_err().starts_with("has changed since"));

        // Lines keep the ends they have, and a last line that had none
        // gets one when more follows it.
        assert_eq!(text_with("a\r\nb\r\n", "a\r\nB\r\nc\r\n", &hunk_texts("a\r\nb\r\n", "a\r\nB\r\nc\r\n")[..0]).unwrap(), "a\r\nB\r\nc\r\n");
        let (base, current) = ("a\nb", "A\nb\nc\n");
        let changes = hunk_texts(base, current);
        assert_eq!(changes.len(), 2);
        assert_eq!(text_with(base, current, &changes[..1]).unwrap(), "a\nb\nc\n");
        assert_eq!(text_with(base, current, &changes[1..]).unwrap(), "A\nb");
        // A file that is new, or gone, is one change.
        assert_eq!(text_with("", "new\n", &hunk_texts("", "new\n")).unwrap(), "");
        assert_eq!(text_with("old\n", "", &[]).unwrap(), "");
    }

    #[test]
    fn changes_are_written_out_for_a_reader() {
        let base = "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n";
        let text = "1\n2\n3\n4\nfive\n6\n7\n8\n10\n11\n12\nthirteen\n";
        assert_eq!(
            unified("src/a.rs", base, text),
            "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n\
             @@ -2,7 +2,7 @@\n 2\n 3\n 4\n-5\n+five\n 6\n 7\n 8\n\
             @@ -9,4 +9,3 @@\n-9\n 10\n 11\n 12\n\
             @@ -13,0 +12,1 @@\n+thirteen\n"
        );
        assert_eq!(unified("a.rs", "", "new\n"), "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1,0 +1,1 @@\n+new\n");
        assert_eq!(unified("a.rs", base, base), "");
    }

    #[test]
    fn what_a_commit_of_part_of_a_file_holds_can_be_read() {
        let folder = TempProject::new(&[("src/a.rs", "one\ntwo\nthree\nfour\nfive\n"), ("b.rs", "b\n")]);
        init_repo(&folder);
        folder.write("src/a.rs", "one\nTWO\nthree\nfour\nFIVE\n");
        folder.write("b.rs", "B\n");
        folder.write("new.rs", "new\n");
        let a = folder.path("src/a.rs");
        let changes = hunk_texts("one\ntwo\nthree\nfour\nfive\n", "one\nTWO\nthree\nfour\nFIVE\n");
        // Of the file that goes in part only what goes is shown, beside
        // the files that go whole.
        let diff = pending_diff(&folder.root, Some(&[folder.path("b.rs")]), &[(a.clone(), changes[1..].to_vec())], 100_000).unwrap();
        assert!(diff.contains("+B") && diff.contains("--- a/src/a.rs") && diff.contains("+TWO"), "{diff}");
        assert!(!diff.contains("FIVE") && !diff.contains("new.rs"), "{diff}");
        // With no file going whole it is the part alone.
        let diff = pending_diff(&folder.root, Some(&[]), &[(a.clone(), changes[..1].to_vec())], 100_000).unwrap();
        assert!(diff.contains("+FIVE") && !diff.contains("TWO") && !diff.contains("+B") && !diff.contains("new.rs"), "{diff}");
        // A choice that no longer fits the file shows nothing of it.
        folder.write("src/a.rs", "one\n2\nthree\nfour\nFIVE\n");
        assert_eq!(pending_diff(&folder.root, Some(&[]), &[(a, changes[..1].to_vec())], 100_000).as_deref(), Some(""));
    }

    #[test]
    fn part_of_a_file_is_committed_and_the_rest_stays_a_change() {
        let folder = TempProject::new(&[("src/a.rs", "one\ntwo\nthree\nfour\nfive\n"), ("b.rs", "b\n"), ("c.rs", "c\n")]);
        init_repo(&folder);
        testing::set_author(&folder);
        folder.write("src/a.rs", "one\nTWO\nthree\nfour\nFIVE\n");
        folder.write("b.rs", "B\n");
        folder.write("c.rs", "C\n");
        folder.write("src/new.rs", "first\nsecond\n");
        // Something staged by hand is no part of what is committed here.
        git_run(&folder.root, &["add", "c.rs"]).unwrap();
        let committed = |name: &str| String::from_utf8(git(&folder.root, &["show", &format!("HEAD:{name}")]).unwrap()).unwrap();
        let status = |folder: &TempProject| String::from_utf8(git(&folder.root, &["status", "--porcelain"]).unwrap()).unwrap();
        let a = folder.path("src/a.rs");
        let changes = hunk_texts("one\ntwo\nthree\nfour\nfive\n", "one\nTWO\nthree\nfour\nFIVE\n");
        assert_eq!(changes.len(), 2);

        assert_eq!(commit_parts(&folder.root, "Nothing", &[], &[]), Err("No file is chosen to commit.".to_string()));
        assert_eq!(commit_parts(&folder.root, " ", &[], &[(a.clone(), vec![])]), Err("A commit needs a message.".to_string()));
        // The first change of one file goes in, with another file whole.
        let made = commit_parts(&folder.root, "Part of a", &[folder.path("b.rs")], &[(a.clone(), changes[1..].to_vec())]).unwrap();
        assert!(made.ends_with(" Part of a"), "{made}");
        assert_eq!(committed("src/a.rs"), "one\nTWO\nthree\nfour\nfive\n");
        assert_eq!(committed("b.rs"), "B\n");
        assert_eq!(committed("c.rs"), "c\n");
        // The file is as it was, and the rest of it is still a change;
        // what was staged by hand is staged still.
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "one\nTWO\nthree\nfour\nFIVE\n");
        assert_eq!(status(&folder), "M  c.rs\n M src/a.rs\n?? src/new.rs\n");
        assert_eq!(hunk_texts(&head_text(&a).unwrap(), "one\nTWO\nthree\nfour\nFIVE\n"), changes[1..]);
        assert!(!folder.root.join(".git").read_dir().unwrap().any(|entry| entry.unwrap().file_name().to_string_lossy().starts_with("geckon-index")));

        // A choice made on a file that has changed since is not acted on,
        // and nothing is committed.
        let refused = commit_parts(&folder.root, "Stale", &[folder.path("c.rs")], &[(a.clone(), changes[..1].to_vec())]);
        assert_eq!(refused, Err("a.rs has changed since its changes were chosen: look at them again.".to_string()));
        assert_eq!(committed("c.rs"), "c\n");

        // Part of a file git has not heard of is committed too, asked for
        // from a folder inside the repository.
        let new = folder.path("src/new.rs");
        let of_new = hunk_texts("", "first\nsecond\n");
        commit_parts(&folder.path("src"), "Start new", &[], &[(new.clone(), vec![])]).unwrap();
        assert_eq!(committed("src/new.rs"), "first\nsecond\n");
        assert_eq!(of_new.len(), 1);
        folder.write("src/new.rs", "first\nsecond\nthird\n");
        let rest = hunk_texts("first\nsecond\n", "first\nsecond\nthird\n");
        commit_parts(&folder.root, "Rest of a", &[], &[(a.clone(), vec![]), (new.clone(), rest)]).unwrap();
        assert_eq!(committed("src/a.rs"), "one\nTWO\nthree\nfour\nFIVE\n");
        assert_eq!(committed("src/new.rs"), "first\nsecond\n");
        assert_eq!(status(&folder), "M  c.rs\n M src/new.rs\n");
    }

    #[test]
    fn chosen_files_are_committed_and_changes_are_put_back() {
        let folder = TempProject::new(&[("a.rs", "one\n"), ("b.rs", "two\n"), ("gone/c.rs", "three\n")]);
        init_repo(&folder);
        testing::set_author(&folder);
        folder.write("a.rs", "one\nmore\n");
        folder.write("b.rs", "TWO\n");
        folder.write("new.rs", "fresh\n");
        std::fs::remove_dir_all(folder.path("gone")).unwrap();
        let changed = |folder: &TempProject| {
            let mut files: Vec<String> = snapshot(&folder.root).files.keys().map(|path| path.strip_prefix(&folder.root).unwrap().display().to_string()).collect();
            files.sort();
            files
        };
        assert_eq!(changed(&folder), ["a.rs", "b.rs", "gone/c.rs", "new.rs"]);

        // A commit of some files leaves the others as they were.
        assert_eq!(commit_files(&folder.root, "Nothing", &[]), Err("No file is chosen to commit.".to_string()));
        assert_eq!(commit_files(&folder.root, " ", &[folder.path("a.rs")]), Err("A commit needs a message.".to_string()));
        let made = commit_files(&folder.root, "Two of them", &[folder.path("a.rs"), folder.path("new.rs")]).unwrap();
        assert!(made.ends_with(" Two of them"), "{made}");
        assert_eq!(changed(&folder), ["b.rs", "gone/c.rs"]);
        assert!(is_committed(&folder.path("new.rs")) && is_committed(&folder.path("gone/c.rs")));

        // A changed file and a removed one are put back as committed.
        restore(&folder.path("b.rs")).unwrap();
        restore(&folder.path("gone/c.rs")).unwrap();
        assert_eq!(std::fs::read_to_string(folder.path("b.rs")).unwrap(), "two\n");
        assert_eq!(std::fs::read_to_string(folder.path("gone/c.rs")).unwrap(), "three\n");
        assert!(changed(&folder).is_empty());
        // A removal can be committed by itself too.
        std::fs::remove_file(folder.path("b.rs")).unwrap();
        commit_files(&folder.root, "Remove b", &[folder.path("b.rs")]).unwrap();
        assert!(changed(&folder).is_empty() && !is_committed(&folder.path("b.rs")));

        // A new file git was told of is forgotten, and stays where it is.
        folder.write("later.rs", "later\n");
        assert!(!is_committed(&folder.path("later.rs")));
        assert!(restore(&folder.path("later.rs")).is_err());
        git_run(&folder.root, &["add", "later.rs"]).unwrap();
        forget(&folder.path("later.rs")).unwrap();
        assert!(folder.path("later.rs").is_file());
        assert_eq!(String::from_utf8(git(&folder.root, &["status", "--porcelain"]).unwrap()).unwrap(), "?? later.rs\n");
        forget(&folder.path("later.rs")).unwrap();
    }

    #[test]
    fn branches_are_listed_switched_and_started() {
        let folder = TempProject::new(&[("a.rs", "one\n")]);
        assert!(branches(&folder.root).is_empty());
        init_repo(&folder);
        testing::set_author(&folder);
        let names = |folder: &TempProject| branches(&folder.root).into_iter().map(|branch| format!("{}{}", if branch.current { "* " } else { "" }, branch.name)).collect::<Vec<_>>();
        assert_eq!(names(&folder), ["* trunk"]);

        // A new branch starts where the folder is, changes and all.
        folder.write("a.rs", "one\nmore\n");
        assert_eq!(create_branch(&folder.root, "bad name"), Err("\"bad name\" cannot be the name of a branch.".to_string()));
        create_branch(&folder.root, " feature/more ").unwrap();
        assert_eq!(names(&folder), ["* feature/more", "trunk"]);
        assert_eq!(snapshot(&folder.root).branch.as_deref(), Some("feature/more"));
        assert_eq!(std::fs::read_to_string(folder.path("a.rs")).unwrap(), "one\nmore\n");
        assert!(create_branch(&folder.root, "trunk").is_err());
        commit_all(&folder.root, "More").unwrap();

        // Switching changes the files to what the branch has.
        let trunk = branches(&folder.root).into_iter().find(|branch| branch.name == "trunk").unwrap();
        switch_branch(&folder.root, &trunk).unwrap();
        assert_eq!(names(&folder), ["* trunk", "feature/more"]);
        assert_eq!(std::fs::read_to_string(folder.path("a.rs")).unwrap(), "one\n");
        // Git does not switch over changes it would lose, and says so.
        folder.write("a.rs", "mine\n");
        let feature = branches(&folder.root).into_iter().find(|branch| branch.name == "feature/more").unwrap();
        let refused = switch_branch(&folder.root, &feature).unwrap_err();
        assert!(refused.contains("a.rs"), "{refused}");
        assert_eq!(snapshot(&folder.root).branch.as_deref(), Some("trunk"));
    }

    #[test]
    fn commits_go_to_another_side_and_come_from_it() {
        let folder = TempProject::new(&[("a.rs", "one\n")]);
        let elsewhere = TempProject::new(&[]);
        init_repo(&folder);
        testing::set_author(&folder);
        // With no other side there is nothing to do, and that is said.
        assert!(push(&folder.root).unwrap_err().contains("no other side"));
        assert!(pull(&folder.root).unwrap_err().contains("follows no other"));
        assert!(fetch(&folder.root).unwrap_err().contains("no other side"));

        // The other side is a bare repository in a folder next door, and a
        // second copy of the work stands for somebody else.
        let far = elsewhere.root.join("far.git");
        let other = elsewhere.root.join("other");
        git_run(&elsewhere.root, &["init", "-q", "--bare", "-b", "trunk", far.to_str().unwrap()]).unwrap();
        git_run(&folder.root, &["remote", "add", "origin", far.to_str().unwrap()]).unwrap();

        // The first push makes the branch follow the one it made there.
        assert_eq!(push(&folder.root).as_deref(), Ok("Pushed, and the branch now follows origin."));
        let found = snapshot(&folder.root);
        assert_eq!((found.upstream.as_deref(), found.ahead, found.behind), (Some("origin/trunk"), 0, 0));
        folder.write("a.rs", "one\ntwo\n");
        commit_all(&folder.root, "Two").unwrap();
        assert_eq!(snapshot(&folder.root).ahead, 1);
        assert_eq!(push(&folder.root).as_deref(), Ok("Pushed."));
        assert_eq!(snapshot(&folder.root).ahead, 0);

        // Somebody else commits; asking tells of it, and a pull brings it.
        git_run(&elsewhere.root, &["clone", "-q", far.to_str().unwrap(), other.to_str().unwrap()]).unwrap();
        std::fs::write(other.join("b.rs"), "theirs\n").unwrap();
        git_run(&other, &["add", "-A"]).unwrap();
        git_run(&other, &["-c", "user.name=other", "-c", "user.email=other@example.com", "commit", "-q", "-m", "Theirs"]).unwrap();
        git_run(&other, &["switch", "-q", "-c", "side"]).unwrap();
        git_run(&other, &["push", "-q", "origin", "trunk", "side"]).unwrap();
        assert_eq!(snapshot(&folder.root).behind, 0);
        fetch(&folder.root).unwrap();
        assert_eq!(snapshot(&folder.root).behind, 1);
        // A branch that is only there is listed after those here, and
        // switching to it brings it here under its own name.
        let listed = branches(&folder.root);
        assert_eq!(listed.iter().map(|branch| (branch.name.as_str(), branch.remote)).collect::<Vec<_>>(), [("trunk", false), ("origin/side", true)]);
        let said = pull(&folder.root).unwrap();
        assert!(!said.is_empty());
        assert_eq!(std::fs::read_to_string(folder.path("b.rs")).unwrap(), "theirs\n");
        assert_eq!(snapshot(&folder.root).behind, 0);
        assert_eq!(pull(&folder.root).as_deref(), Ok("Already up to date."));
        switch_branch(&folder.root, &listed[1]).unwrap();
        let found = snapshot(&folder.root);
        assert_eq!((found.branch.as_deref(), found.upstream.as_deref()), (Some("side"), Some("origin/side")));
        assert_eq!(branches(&folder.root).iter().map(|branch| branch.name.as_str()).collect::<Vec<_>>(), ["side", "trunk"]);

        // What git says when it fails is passed on.
        std::fs::remove_dir_all(&far).unwrap();
        assert!(!push(&folder.root).unwrap_err().is_empty());
    }

    #[test]
    fn a_time_past_is_put_in_words() {
        let now = 1_000_000_000;
        let said: Vec<String> = [5, 60, 150, 3600, 7300, 86_400, 3 * 86_400, 45 * 86_400, 400 * 86_400, 900 * 86_400]
            .iter()
            .map(|passed| ago(now - passed, now))
            .collect();
        assert_eq!(
            said,
            [
                "just now", "1 minute ago", "2 minutes ago", "1 hour ago", "2 hours ago", "1 day ago",
                "3 days ago", "1 month ago", "1 year ago", "2 years ago"
            ]
        );
        // A clock that is behind does not make the past the future.
        assert_eq!(ago(now + 10, now), "just now");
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

        init_repo(&folder);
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

        // What would be committed can be read, and then is committed.
        let diff = pending_diff(&folder.root, None, &[], 100_000).unwrap();
        assert!(diff.contains("+more") && diff.contains("src/new.rs"), "{diff}");
        assert!(pending_diff(&folder.root, None, &[], 40).unwrap().contains("cut off"));
        // Of chosen files, it is the changes to those alone.
        let diff = pending_diff(&folder.root, Some(&[folder.path("src/new.rs")]), &[], 100_000).unwrap();
        assert!(!diff.contains("+more") && diff.contains("src/new.rs"), "{diff}");
        assert_eq!(pending_diff(&folder.root, Some(&[]), &[], 100_000).as_deref(), Some(""));
        assert_eq!(commit_all(&folder.root, "  "), Err("A commit needs a message.".to_string()));
        std::fs::remove_file(folder.path("src/b.rs")).unwrap();
        assert_eq!(snapshot(&folder.root).files.get(&folder.path("src/b.rs")), Some(&FileStatus::Deleted));
        // The author comes from the user's git settings, which a test has not
        // got; it lends its own for the one commit.
        testing::set_author(&folder);
        let made = commit_all(&folder.root, "Add more\n\nAnd remove b.").unwrap();
        assert!(made.ends_with(" Add more"), "{made}");
        assert!(snapshot(&folder.root).files.is_empty());
        assert!(commit_all(&folder.root, "Nothing").is_err());
    }
}
