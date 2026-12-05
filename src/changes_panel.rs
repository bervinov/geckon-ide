//! Source control in the side bar: what has changed since the last commit,
//! and a place to commit it from.
//!
//! A commit takes the files that are ticked, which to begin with is all of
//! them: new, changed and removed alike. The message can be written by hand
//! or drafted by the model from the diff. From here the branch is switched
//! too, and commits are sent to and brought from wherever it follows.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use futures::StreamExt;
use gpui::{
    App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, SharedString, Task,
    Window, div, prelude::*, px, uniform_list,
};
use crate::theme::{Role, rgb};
use serde_json::json;

use crate::ai::{Client, StreamEvent};
use crate::buffer::Buffer;
use crate::editor::{Editor, EditorEvent};
use crate::git::{self, FileStatus};
use crate::project::Project;
use crate::rules;

const BACKGROUND: Role = Role::Panel;
const BORDER: Role = Role::Border;
const INPUT: Role = Role::Input;
const TEXT: Role = Role::SoftText;
const BRIGHT: Role = Role::Text;
const DIM: Role = Role::Dim;
const HOVER: Role = Role::Hover;
const ACCENT: Role = Role::Accent;
const ERROR: Role = Role::Error;

/// What is said when a pull stops at conflicts.
const MERGE_STOPPED: &str = "The pull stopped at conflicts in {files}. In each, take a side of every \
     conflict (the status bar offers it when the cursor is in one), save, then commit the merge here. \
     \"Git: Abort Merge\" gives it up.";
const MODIFIED: Role = Role::Modified;
const ADDED: Role = Role::Added;

const ROW_HEIGHT: f32 = 22.;
/// How much of the diff the model is shown when it drafts a message.
const MAX_DIFF_BYTES: usize = 80_000;

const SYSTEM_PROMPT: &str = "\
You write git commit messages. You are given the diff of everything that is about to be \
committed. Reply with the commit message and nothing else: no preamble, no quotes, no code \
fence. Start with a subject line of at most 72 characters, in the imperative mood, that says \
what the change does. If the change needs explaining, follow it with a blank line and a short \
body that says why it was made and anything a reader of the history should know; leave the body \
out when the subject says it all. Write in English unless the code's own comments and earlier \
text in the diff are in another language. If the diff is preceded by a <project_instructions> \
block, that is what the project asks of assistants: where it says how commit messages are \
written here, write this one that way.";

pub enum ChangesEvent {
    /// A changed file was clicked: what changed in it is to be shown.
    Diff(PathBuf),
    /// The changes to a file are to be thrown away, once the user is sure.
    Discard(PathBuf, FileStatus),
    /// The branch was clicked: the others are to be offered.
    Branches,
    /// A commit was made: what is compared with the last one has changed.
    Committed,
    /// Escape: back to the file.
    Dismissed,
}

pub struct ChangesPanel {
    project: Entity<Project>,
    message: Entity<Editor>,
    /// What the last commit or draft came to, and whether that is an error.
    status: Option<(SharedString, bool)>,
    /// A commit or a draft under way.
    work: Option<Task<()>>,
    /// The changed files that are not to go into the next commit.
    left_out: HashSet<PathBuf>,
    /// The files only part of which goes into the next commit, and the
    /// changes to them that stay out of it.
    parts: HashMap<PathBuf, Vec<git::HunkText>>,
    /// Makes the API client for a draft; tests point it at a local server.
    connect: Box<dyn Fn() -> Option<Client>>,
}

impl ChangesPanel {
    pub fn new(project: Entity<Project>, cx: &mut Context<Self>) -> Self {
        let message = cx.new(|cx| Editor::prompt("Commit message. Enter commits everything.", cx));
        cx.subscribe(&message, |this, _, event, cx| match event {
            EditorEvent::Submitted => this.commit(cx),
            EditorEvent::Escaped => cx.emit(ChangesEvent::Dismissed),
            _ => {}
        })
        .detach();
        // The list follows the project, which reads git afresh when files
        // change. Typing in a tab changes nothing that is shown here.
        let mut seen = project.read(cx).revision();
        cx.observe(&project, move |this, project, cx| {
            let revision = project.read(cx).revision();
            if revision != seen {
                seen = revision;
                // A file that is no longer changed is no longer left out
                // of anything.
                if !this.left_out.is_empty() || !this.parts.is_empty() {
                    let changed: HashSet<PathBuf> = project.read(cx).git_changes().into_iter().map(|(path, _)| path).collect();
                    this.left_out.retain(|path| changed.contains(path));
                    this.parts.retain(|path, _| changed.contains(path));
                }
                cx.notify();
            }
        })
        .detach();
        Self {
            project,
            message,
            status: None,
            work: None,
            left_out: HashSet::new(),
            parts: HashMap::new(),
            connect: Box::new(Client::connect),
        }
    }

    #[cfg(test)]
    pub fn connect_with(&mut self, connect: impl Fn() -> Option<Client> + 'static) {
        self.connect = Box::new(connect);
    }

    fn set_status(&mut self, text: impl Into<SharedString>, is_error: bool, cx: &mut Context<Self>) {
        self.status = Some((text.into(), is_error));
        cx.notify();
    }

    /// Whether something is being done with git just now.
    #[cfg(test)]
    pub fn is_busy(&self) -> bool {
        self.work.is_some()
    }

    /// The changed files that are ticked, and how many there are in all.
    fn chosen(&self, cx: &App) -> (Vec<PathBuf>, usize) {
        let changes = self.project.read(cx).git_changes();
        let chosen = changes.iter().filter(|(path, _)| !self.left_out.contains(path)).map(|(path, _)| path.clone()).collect();
        (chosen, changes.len())
    }

    /// Ticks a file for the next commit, or leaves it out. A file that
    /// goes in part is ticked whole.
    fn toggle_file(&mut self, path: &Path, cx: &mut Context<Self>) {
        let was_out = self.left_out.remove(path);
        let was_part = self.parts.remove(path).is_some();
        if !was_out && !was_part {
            self.left_out.insert(path.to_path_buf());
        }
        cx.notify();
    }

    /// Ticks every file whole, or, if all are, none.
    fn toggle_all(&mut self, cx: &mut Context<Self>) {
        let changes = self.project.read(cx).git_changes();
        let all = self.parts.is_empty() && changes.iter().all(|(path, _)| !self.left_out.contains(path));
        self.left_out = if all { changes.into_iter().map(|(path, _)| path).collect() } else { HashSet::new() };
        self.parts.clear();
        cx.notify();
    }

    /// How much of a file's changes goes into the next commit.
    pub fn share_of(&self, path: &Path) -> git::Share {
        match self.parts.get(path) {
            _ if self.left_out.contains(path) => git::Share::None,
            Some(left_out) => git::Share::AllBut(left_out.clone()),
            None => git::Share::All,
        }
    }

    /// Says how much of a file's changes is to go into the next commit.
    pub fn set_share(&mut self, path: &Path, share: git::Share, cx: &mut Context<Self>) {
        self.left_out.remove(path);
        self.parts.remove(path);
        match share {
            git::Share::All => {}
            git::Share::None => {
                self.left_out.insert(path.to_path_buf());
            }
            git::Share::AllBut(left_out) => {
                self.parts.insert(path.to_path_buf(), left_out);
            }
        }
        cx.notify();
    }

    /// What the link that commits says.
    fn commit_label(&self, cx: &App) -> String {
        if self.project.read(cx).git_rebasing().is_some() {
            return "Continue rebase".to_string();
        }
        if self.project.read(cx).git_merging() {
            return "Commit merge".to_string();
        }
        let (chosen, total) = self.chosen(cx);
        let in_part = chosen.iter().filter(|path| self.parts.contains_key(*path)).count();
        match in_part {
            0 if chosen.len() == total => "Commit all".to_string(),
            0 => format!("Commit {} of {total}", chosen.len()),
            _ => format!("Commit {} of {total}, {in_part} in part", chosen.len()),
        }
    }

    /// What the panel says, line by line, for tests to read.
    #[cfg(test)]
    pub fn lines(&self, cx: &App) -> Vec<String> {
        let mut lines = vec![self.heading(cx), self.commit_label(cx)];
        lines.extend(self.status.as_ref().map(|(text, _)| text.to_string()));
        let project = self.project.read(cx);
        for (path, status) in project.git_changes() {
            let tick = match self.share_of(&path) {
                git::Share::All => "x",
                git::Share::None => " ",
                git::Share::AllBut(_) => "-",
            };
            lines.push(format!("[{tick}] {status:?} {}", project.display_path(&path)));
        }
        lines
    }

    /// The branch, how far it is from the one it follows, and how much
    /// has changed.
    fn heading(&self, cx: &App) -> String {
        let project = self.project.read(cx);
        let Some(branch) = project.branch() else {
            return "This folder is not a git repository".to_string();
        };
        // In a rebase git is on no branch: the one being rebased is named.
        let branch = project.git_rebasing().filter(|rebased| !rebased.is_empty()).unwrap_or(branch);
        let far = match project.git_ahead_behind() {
            Some((0, 0)) | None => String::new(),
            Some((ahead, 0)) => format!(" ↑{ahead}"),
            Some((0, behind)) => format!(" ↓{behind}"),
            Some((ahead, behind)) => format!(" ↑{ahead} ↓{behind}"),
        };
        let conflicted = project.git_changes().iter().filter(|(_, status)| *status == FileStatus::Conflicted).count();
        let doing = match (project.git_merging(), project.git_rebasing().is_some()) {
            (_, true) => Some("rebasing"),
            (true, false) => Some("merging"),
            (false, false) => None,
        };
        let merging = match (doing, conflicted) {
            (None, _) => String::new(),
            (Some(doing), 0) => format!("  ·  {doing}"),
            (Some(doing), 1) => format!("  ·  {doing}, 1 file with conflicts"),
            (Some(doing), count) => format!("  ·  {doing}, {count} files with conflicts"),
        };
        match project.git_change_count() {
            0 => format!("{branch}{far}{merging}  ·  nothing to commit"),
            1 => format!("{branch}{far}{merging}  ·  1 changed file"),
            count => format!("{branch}{far}{merging}  ·  {count} changed files"),
        }
    }

    /// Does something with git that takes a while, off the main thread,
    /// and says how it went. The files are looked at afresh afterwards.
    fn run(&mut self, doing: &'static str, work: impl FnOnce(&Path) -> Result<String, String> + Send + 'static, cx: &mut Context<Self>) {
        let Some(root) = self.project.read(cx).root().map(Path::to_path_buf) else {
            return;
        };
        if self.work.is_some() {
            return;
        }
        let working = cx.background_spawn(async move { work(&root) });
        self.set_status(doing, false, cx);
        self.work = Some(cx.spawn(async move |this, cx| {
            let outcome = working.await;
            this.update(cx, |this, cx| {
                this.work = None;
                match outcome {
                    Ok(said) => this.set_status(said, false, cx),
                    Err(reason) => this.set_status(reason, true, cx),
                }
                // Even a failure may have changed something on the way.
                this.project.update(cx, |project, cx| project.files_changed(cx));
            })
            .ok();
        }));
    }

    /// Brings in what the branch this one follows has that it has not.
    /// A pull that stops at conflicts says what to do about them.
    pub fn pull(&mut self, cx: &mut Context<Self>) {
        self.run(
            "Pulling…",
            |root| match git::pull(root) {
                Err(said) => {
                    let seen = git::snapshot(root);
                    let conflicted = seen.files.values().filter(|status| **status == FileStatus::Conflicted).count();
                    match (seen.merging, conflicted) {
                        (false, _) => Err(said),
                        (true, 1) => Err(MERGE_STOPPED.replace("{files}", "1 file")),
                        (true, count) => Err(MERGE_STOPPED.replace("{files}", &format!("{count} files"))),
                    }
                }
                pulled => pulled,
            },
            cx,
        );
    }

    /// Sends the commits of this branch to the one it follows.
    pub fn push(&mut self, cx: &mut Context<Self>) {
        self.run("Pushing…", git::push, cx);
    }

    /// Asks the other side what is new, without changing any file.
    pub fn fetch(&mut self, cx: &mut Context<Self>) {
        self.run("Asking what is new…", git::fetch, cx);
    }

    /// Asks the other side what is new without a word about it, unless
    /// something else is under way. What it finds shows in the branch's
    /// counts; a failure is not worth a word either.
    pub fn fetch_quietly(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.project.read(cx).root().map(Path::to_path_buf) else {
            return;
        };
        if self.work.is_some() || self.project.read(cx).branch().is_none() {
            return;
        }
        let fetching = cx.background_spawn(async move { git::fetch(&root) });
        self.work = Some(cx.spawn(async move |this, cx| {
            let fetched = fetching.await;
            this.update(cx, |this, cx| {
                this.work = None;
                if fetched.is_ok() {
                    this.project.update(cx, |project, cx| project.files_changed(cx));
                }
            })
            .ok();
        }));
    }

    /// Gives up a merge that stopped at conflicts.
    pub fn abort_merge(&mut self, cx: &mut Context<Self>) {
        self.run("Giving up the merge…", git::abort_merge, cx);
    }

    /// Gives up a rebase that stopped at conflicts.
    pub fn abort_rebase(&mut self, cx: &mut Context<Self>) {
        self.run("Giving up the rebase…", git::abort_rebase, cx);
    }

    /// Goes on with a rebase that stopped at conflicts, once those resolved
    /// in tabs are saved.
    pub fn continue_rebase(&mut self, cx: &mut Context<Self>) {
        let project = self.project.read(cx);
        let unsaved: Vec<String> = project
            .git_changes()
            .into_iter()
            .filter(|(path, status)| *status == FileStatus::Conflicted && project.tab_for_path(path, cx).is_some_and(|tab| project.tabs()[tab].read(cx).buffer().is_dirty()))
            .map(|(path, _)| project.display_path(&path))
            .collect();
        if !unsaved.is_empty() {
            self.set_status(format!("Save {} first: git takes what is on disk.", unsaved.join(", ")), true, cx);
            return;
        }
        self.run("Continuing the rebase…", git::continue_rebase, cx);
    }

    /// Puts every change aside under `message`.
    pub fn stash(&mut self, message: String, cx: &mut Context<Self>) {
        self.run("Putting the changes aside…", move |root| git::stash(root, &message), cx);
    }

    /// Brings changes put aside back.
    pub fn unstash(&mut self, stashed: git::Stashed, cx: &mut Context<Self>) {
        self.run("Bringing the changes back…", move |root| git::unstash(root, &stashed), cx);
    }

    /// Switches the folder to another branch.
    pub fn switch_to(&mut self, branch: git::Branch, cx: &mut Context<Self>) {
        // What is in a tab and not saved is not git's to move: it stays.
        let unsaved = self.project.read(cx).unsaved_tabs(cx).len();
        let switch = move |root: &Path| {
            git::switch_branch(root, &branch)?;
            let name = branch.name.split_once('/').filter(|_| branch.remote).map_or(branch.name.as_str(), |(_, name)| name);
            Ok(match unsaved {
                0 => format!("Now on {name}."),
                _ => format!("Now on {name}. What was not saved in open files is as it was."),
            })
        };
        self.run("Switching…", switch, cx);
    }

    /// Starts a new branch where the folder is now and switches to it.
    pub fn start_branch(&mut self, name: String, cx: &mut Context<Self>) {
        let start = move |root: &Path| {
            git::create_branch(root, &name)?;
            Ok(format!("Started {} and switched to it.", name.trim()))
        };
        self.run("Starting a branch…", start, cx);
    }

    /// Says how something done to the changes elsewhere went.
    pub fn report(&mut self, outcome: Result<String, String>, cx: &mut Context<Self>) {
        match outcome {
            Ok(said) => self.set_status(said, false, cx),
            Err(reason) => self.set_status(reason, true, cx),
        }
    }

    /// Commits the ticked changes under the message in the field.
    fn commit(&mut self, cx: &mut Context<Self>) {
        if self.project.read(cx).git_rebasing().is_some() {
            self.continue_rebase(cx);
            return;
        }
        if self.project.read(cx).git_merging() {
            self.commit_merge(cx);
            return;
        }
        let message = self.message.read(cx).text();
        let (chosen, total) = self.chosen(cx);
        let project = self.project.read(cx);
        let Some(root) = project.root().map(Path::to_path_buf) else {
            return;
        };
        if message.trim().is_empty() {
            self.set_status("Write a message first, or have one drafted.", true, cx);
            return;
        }
        if chosen.is_empty() && total > 0 {
            self.set_status("Tick at least one file to commit.", true, cx);
            return;
        }
        // Git commits what is on disk, which is not what is in an unsaved tab.
        let unsaved = project.unsaved_tabs(cx).len();
        let (in_part, whole): (Vec<PathBuf>, Vec<PathBuf>) = chosen.iter().cloned().partition(|path| self.parts.contains_key(path));
        let parts: Vec<(PathBuf, Vec<git::HunkText>)> = in_part.into_iter().map(|path| (path.clone(), self.parts[&path].clone())).collect();
        let committing = cx.background_spawn(async move {
            match (parts.is_empty(), chosen.len() == total) {
                // With every file ticked it is a commit of all there is, which
                // takes in what changed since the list was made as well.
                (true, true) => git::commit_all(&root, &message),
                (true, false) => git::commit_files(&root, &message, &chosen),
                (false, _) => git::commit_parts(&root, &message, &whole, &parts),
            }
        });
        self.finish_commit(committing, unsaved, cx);
    }

    /// Ends a merge with a commit of everything, once no file has a
    /// conflict left in it. Without a message of its own the commit says
    /// what git has ready, as in "Merge branch 'feature'".
    fn commit_merge(&mut self, cx: &mut Context<Self>) {
        let message = self.message.read(cx).text();
        let project = self.project.read(cx);
        let Some(root) = project.root().map(Path::to_path_buf) else {
            return;
        };
        let conflicted: Vec<PathBuf> = project.git_changes().into_iter().filter(|(_, status)| *status == FileStatus::Conflicted).map(|(path, _)| path).collect();
        // A conflict resolved in a tab is resolved once it is saved.
        let unsaved_conflicts: Vec<String> = conflicted.iter().filter(|path| project.tab_for_path(path, cx).is_some_and(|tab| project.tabs()[tab].read(cx).buffer().is_dirty())).map(|path| project.display_path(path)).collect();
        if !unsaved_conflicts.is_empty() {
            self.set_status(format!("Save {} first: git commits what is on disk.", unsaved_conflicts.join(", ")), true, cx);
            return;
        }
        let unsaved = project.unsaved_tabs(cx).len();
        let shown: Vec<(PathBuf, String)> = conflicted.iter().map(|path| (path.clone(), project.display_path(path))).collect();
        let committing = cx.background_spawn(async move {
            let left: Vec<&str> = shown.iter().filter(|(path, _)| std::fs::read_to_string(path).is_ok_and(|text| !git::conflicts(&text).is_empty())).map(|(_, name)| name.as_str()).collect();
            if !left.is_empty() {
                return Err(format!("{} still has conflicts: take a side in each (the status bar offers it), save, and commit.", left.join(", ")));
            }
            let message = match message.trim() {
                "" => git::merge_message(&root).unwrap_or_else(|| "Merge".to_string()),
                message => message.to_string(),
            };
            git::commit_all(&root, &message)
        });
        self.finish_commit(committing, unsaved, cx);
    }

    /// Waits for a commit under way and says how it went.
    fn finish_commit(&mut self, committing: Task<Result<String, String>>, unsaved: usize, cx: &mut Context<Self>) {
        self.set_status("Committing…", false, cx);
        self.work = Some(cx.spawn(async move |this, cx| {
            let outcome = committing.await;
            this.update(cx, |this, cx| {
                this.work = None;
                match outcome {
                    Ok(made) => {
                        let note = match unsaved {
                            0 => String::new(),
                            1 => " One file has unsaved changes that are not in it.".to_string(),
                            count => format!(" {count} files have unsaved changes that are not in it."),
                        };
                        this.set_status(format!("Committed {made}.{note}"), false, cx);
                        // What was left out of a file is what has changed
                        // in it now, and is ticked like any change.
                        this.parts.clear();
                        cx.emit(ChangesEvent::Committed);
                        this.message
                            .update(cx, |message, cx| message.set_buffer(Buffer::new(), cx));
                        this.project
                            .update(cx, |project, cx| project.files_changed(cx));
                    }
                    Err(reason) => this.set_status(reason, true, cx),
                }
            })
            .ok();
        }));
    }

    /// Has the model draft a message from the diff of what would be committed.
    fn draft_message(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.project.read(cx).root().map(Path::to_path_buf) else {
            return;
        };
        let Some(client) = (self.connect)() else {
            self.set_status("There is no API key yet. Send a message in the AI panel to set one.", true, cx);
            return;
        };
        // The draft is of what would be committed: the ticked files, and
        // of a file that goes in part, the part.
        let (chosen, total) = self.chosen(cx);
        let (in_part, whole): (Vec<PathBuf>, Vec<PathBuf>) = chosen.into_iter().partition(|path| self.parts.contains_key(path));
        let parts: Vec<(PathBuf, Vec<git::HunkText>)> = in_part.into_iter().map(|path| (path.clone(), self.parts[&path].clone())).collect();
        let reading = cx.background_spawn(async move {
            let only = (whole.len() < total).then_some(whole.as_slice());
            let diff = git::pending_diff(&root, only, &parts, MAX_DIFF_BYTES)?;
            // The project may say how its commit messages are written.
            Some(match rules::read(&root) {
                Some(rules) if !diff.trim().is_empty() => format!("{}\n\n{diff}", rules.block()),
                _ => diff,
            })
        });
        self.set_status("Reading the changes…", false, cx);
        self.work = Some(cx.spawn(async move |this, cx| {
            let diff = reading.await.filter(|diff| !diff.trim().is_empty());
            let Some(diff) = diff else {
                this.update(cx, |this, cx| {
                    this.work = None;
                    this.set_status("There is nothing to commit.", false, cx);
                })
                .ok();
                return;
            };
            let messages = [json!({"role": "user", "content": diff})];
            let mut events = client.stream(SYSTEM_PROMPT, &[], &messages);
            this.update(cx, |this, cx| this.set_status("Drafting a message…", false, cx)).ok();
            let mut draft = String::new();
            let mut failure = None;
            while let Some(event) = events.next().await {
                match event {
                    StreamEvent::Text(text) => {
                        draft.push_str(&text);
                        // The draft appears in the field as it is written.
                        let shown = this.update(cx, |this, cx| {
                            let text = draft.trim_start().to_string();
                            this.message
                                .update(cx, |message, cx| message.set_buffer(Buffer::from_text(&text), cx));
                        });
                        if shown.is_err() {
                            return;
                        }
                    }
                    StreamEvent::Failed(message) => failure = Some(message),
                    StreamEvent::Done(response) if !response.is_complete() => {
                        failure = Some("The model did not finish the message.".to_string());
                    }
                    StreamEvent::Done(_) | StreamEvent::Thinking | StreamEvent::CallingTool => {}
                }
            }
            this.update(cx, |this, cx| {
                this.work = None;
                match failure {
                    Some(reason) => this.set_status(reason, true, cx),
                    None => {
                        let text = draft.trim().to_string();
                        this.message
                            .update(cx, |message, cx| message.set_buffer(Buffer::from_text(&text), cx));
                        this.set_status("Drafted. Edit it if you like; Enter commits.", false, cx);
                    }
                }
            })
            .ok();
        }));
    }

    fn render_row(&self, path: &Path, status: FileStatus, index: usize, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let (letter, color) = match status {
            FileStatus::Modified => ("M", MODIFIED),
            FileStatus::Added => ("A", ADDED),
            FileStatus::Deleted => ("D", ERROR),
            FileStatus::Conflicted => ("!", ERROR),
        };
        let shown = self.project.read(cx).display_path(path);
        let ticked = !self.left_out.contains(path);
        let in_part = self.parts.contains_key(path);
        let (toggled, discarded, opened) = (path.to_path_buf(), path.to_path_buf(), path.to_path_buf());
        div()
            .id(index)
            .debug_selector(move || format!("change-{index}"))
            .w_full()
            .h(px(ROW_HEIGHT))
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .cursor_pointer()
            .hover(|style| style.bg(rgb(HOVER)))
            .when(status == FileStatus::Deleted, |row| row.text_color(rgb(DIM)))
            .child(
                // Whether the file goes into the next commit.
                div()
                    .id(("tick", index))
                    .debug_selector(move || format!("tick-{index}"))
                    .flex_none()
                    .size(px(12.))
                    .rounded_sm()
                    .border_1()
                    .border_color(rgb(if ticked { ACCENT } else { DIM }))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(9.))
                    .text_color(rgb(ACCENT))
                    .children(match (ticked, in_part) {
                        (true, true) => Some("–"),
                        (true, false) => Some("✓"),
                        (false, _) => None,
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.toggle_file(&toggled, cx);
                    })),
            )
            .child(div().flex_none().w(px(10.)).text_color(rgb(color)).child(letter))
            .child(div().flex_1().truncate().child(shown))
            .child(
                div()
                    .id(("discard", index))
                    .debug_selector(move || format!("discard-{index}"))
                    .flex_none()
                    .px_1()
                    .text_color(rgb(DIM))
                    .hover(|style| style.text_color(rgb(BRIGHT)))
                    .child("↶")
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        cx.emit(ChangesEvent::Discard(discarded.clone(), status));
                    })),
            )
            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| cx.emit(ChangesEvent::Diff(opened.clone()))))
    }
}

impl EventEmitter<ChangesEvent> for ChangesPanel {}

impl Focusable for ChangesPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.message.focus_handle(cx)
    }
}

impl Render for ChangesPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let heading = self.heading(cx);
        let commit_label = self.commit_label(cx);
        let project = self.project.read(cx);
        let branch = project.branch().map(str::to_string);
        let changes = project.git_changes();
        // The branch leads the heading and can be clicked to change it.
        let rest: SharedString = branch.as_ref().and_then(|branch| heading.strip_prefix(branch.as_str())).unwrap_or(&heading).to_string().into();
        let busy = self.work.is_some();
        let link = |id: &'static str, label: SharedString| {
            div()
                .id(id)
                .debug_selector(move || id.to_string())
                .flex_none()
                .cursor_pointer()
                .text_color(rgb(ACCENT))
                .hover(|style| style.text_color(rgb(BRIGHT)))
                .child(label)
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .border_r_1()
            .border_color(rgb(BORDER))
            .bg(rgb(BACKGROUND))
            .text_size(px(12.))
            .text_color(rgb(TEXT))
            .child(
                div()
                    .h(px(32.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .px_3()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .text_color(rgb(DIM))
                    .children(branch.clone().map(|branch| {
                        div()
                            .id("branch")
                            .debug_selector(|| "branch".to_string())
                            .flex_none()
                            .cursor_pointer()
                            .text_color(rgb(TEXT))
                            .hover(|style| style.text_color(rgb(BRIGHT)))
                            .child(format!("⎇ {branch}"))
                            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(ChangesEvent::Branches)))
                    }))
                    .child(div().truncate().child(rest)),
            )
            .when(branch.is_some(), |this| {
                this.child(
                    div()
                        .flex_none()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .p_2()
                        .border_b_1()
                        .border_color(rgb(BORDER))
                        .child(
                            div()
                                .h(px(88.))
                                .p_2()
                                .rounded_sm()
                                .border_1()
                                .border_color(rgb(BORDER))
                                .bg(rgb(INPUT))
                                .text_color(rgb(BRIGHT))
                                .child(self.message.clone()),
                        )
                        .when(!busy, |this| {
                            this.child(
                                div()
                                    .flex()
                                    .gap_4()
                                    .flex_wrap()
                                    .gap_y_1()
                                    .child(link("commit-all", commit_label.into()).on_click(
                                        cx.listener(|this, _: &ClickEvent, _, cx| this.commit(cx)),
                                    ))
                                    .child(link("draft-message", "Draft message with AI".into()).on_click(
                                        cx.listener(|this, _: &ClickEvent, _, cx| this.draft_message(cx)),
                                    )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap_4()
                                    .child(link("git-pull", "Pull".into()).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.pull(cx))))
                                    .child(link("git-push", "Push".into()).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.push(cx))))
                                    .child(link("git-fetch", "Fetch".into()).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.fetch(cx))))
                                    .when(changes.len() > 1, |this| {
                                        this.child(link("tick-all", "Tick all or none".into()).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_all(cx))))
                                    }),
                            )
                        })
                        .children(self.status.clone().map(|(text, is_error)| {
                            div().text_color(rgb(if is_error { ERROR } else { DIM })).child(text)
                        })),
                )
            })
            .child(
                uniform_list(
                    "changed-files",
                    changes.len(),
                    cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                        range
                            .map(|index| this.render_row(&changes[index].0, changes[index].1, index, cx))
                            .collect::<Vec<_>>()
                    }),
                )
                .flex_1(),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gpui::TestAppContext;

    use super::*;
    use crate::ai::testing::{serve, test_client, text_response};
    use crate::project::testing::TempProject;

    fn wait_until(cx: &mut TestAppContext, mut done: impl FnMut(&mut TestAppContext) -> bool) {
        for _ in 0..500 {
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out");
    }

    #[gpui::test]
    fn changes_are_listed_a_message_is_drafted_and_all_is_committed(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let folder = TempProject::new(&[("src/a.rs", "fn a() {}\n"), ("old.txt", "old\n")]);
        crate::git::testing::init_repo(&folder);
        crate::git::testing::set_author(&folder);
        folder.write("src/a.rs", "fn a() { b() }\n");
        folder.write("src/b.rs", "fn b() {}\n");
        std::fs::remove_file(folder.path("old.txt")).unwrap();

        let (url, server) = serve(vec![text_response("\nCall b from a\n\nAnd add b itself.\n")]);
        let project = cx.new(|_| Project::new());
        project.update(cx, |project, cx| project.set_root(&folder.root, cx).unwrap());
        cx.run_until_parked();
        let panel = cx.new(|cx| {
            let mut panel = ChangesPanel::new(project.clone(), cx);
            panel.connect_with(move || Some(test_client(url.clone())));
            panel
        });
        let listed = |cx: &mut TestAppContext| -> Vec<String> {
            project.read_with(cx, |project, _| {
                let changes = project.git_changes();
                changes
                    .iter()
                    .map(|(path, status)| format!("{status:?} {}", project.display_path(path)))
                    .collect()
            })
        };
        assert_eq!(listed(cx), ["Deleted old.txt", "Modified src/a.rs", "Added src/b.rs"]);

        // Nothing is committed without a message.
        panel.update(cx, |panel, cx| panel.commit(cx));
        assert!(panel.read_with(cx, |panel, _| panel.status.as_ref().unwrap().1));

        // The model drafts one from the diff, and it lands in the field.
        panel.update(cx, |panel, cx| panel.draft_message(cx));
        wait_until(cx, |cx| panel.read_with(cx, |panel, _| panel.work.is_none()));
        let message = panel.read_with(cx, |panel, cx| panel.message.read(cx).text());
        assert_eq!(message, "Call b from a\n\nAnd add b itself.");
        let request = server.join().unwrap().remove(0);
        let body: serde_json::Value = serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
        let diff = body["messages"][0]["content"].as_str().unwrap();
        assert!(diff.contains("+fn a() { b() }") && diff.contains("src/b.rs"), "{diff}");

        // Committing takes everything, and the list is empty afterwards.
        panel.update(cx, |panel, cx| panel.commit(cx));
        wait_until(cx, |cx| panel.read_with(cx, |panel, _| panel.work.is_none()));
        cx.run_until_parked();
        panel.read_with(cx, |panel, cx| {
            let (status, is_error) = panel.status.clone().unwrap();
            assert!(!is_error && status.contains("Call b from a"), "{status}");
            assert_eq!(panel.message.read(cx).text(), "");
        });
        wait_until(cx, |cx| listed(cx).is_empty());
    }

    #[gpui::test]
    fn a_file_goes_into_a_commit_in_part(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let folder = TempProject::new(&[("a.rs", "one\ntwo\nthree\nfour\nfive\n"), ("b.rs", "b\n")]);
        crate::git::testing::init_repo(&folder);
        crate::git::testing::set_author(&folder);
        folder.write("a.rs", "one\nTWO\nthree\nfour\nFIVE\n");
        folder.write("b.rs", "B\n");
        let project = cx.new(|_| Project::new());
        project.update(cx, |project, cx| project.set_root(&folder.root, cx).unwrap());
        let (url, server) = serve(vec![text_response("The end of a\n")]);
        let panel = cx.new(|cx| {
            let mut panel = ChangesPanel::new(project.clone(), cx);
            panel.connect_with(move || Some(test_client(url.clone())));
            panel
        });
        let settled = |cx: &mut TestAppContext, heading: &str| {
            for _ in 0..500 {
                cx.run_until_parked();
                if panel.read_with(cx, |panel, cx| !panel.is_busy() && panel.lines(cx)[0] == heading) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("the panel never said {heading:?}: {:?}", panel.read_with(cx, |panel, cx| panel.lines(cx)));
        };
        settled(cx, "trunk  ·  2 changed files");
        let a = folder.path("a.rs");
        let changes = git::hunk_texts("one\ntwo\nthree\nfour\nfive\n", "one\nTWO\nthree\nfour\nFIVE\n");
        panel.update(cx, |panel, cx| {
            assert_eq!(panel.share_of(&a), git::Share::All);
            // A file with some of its changes left out is ticked in part.
            panel.set_share(&a, git::Share::AllBut(changes[..1].to_vec()), cx);
            assert_eq!(panel.share_of(&a), git::Share::AllBut(changes[..1].to_vec()));
            assert_eq!(panel.lines(cx)[1..], ["Commit 2 of 2, 1 in part", "[-] Modified a.rs", "[x] Modified b.rs"]);
            // Its tick in the list makes it whole again, and then leaves
            // it out; so does saying that none of it is to go.
            panel.toggle_file(&a, cx);
            assert_eq!(panel.lines(cx)[1..], ["Commit all", "[x] Modified a.rs", "[x] Modified b.rs"]);
            panel.set_share(&a, git::Share::None, cx);
            assert_eq!(panel.lines(cx)[1..], ["Commit 1 of 2", "[ ] Modified a.rs", "[x] Modified b.rs"]);
            panel.set_share(&a, git::Share::AllBut(changes[..1].to_vec()), cx);
            // Ticking all takes parts to be less than all.
            panel.toggle_all(cx);
            assert_eq!(panel.lines(cx)[1..], ["Commit all", "[x] Modified a.rs", "[x] Modified b.rs"]);

            // What is left out stays out of the commit, with a whole file
            // that is left out too.
            panel.set_share(&a, git::Share::AllBut(changes[..1].to_vec()), cx);
            panel.toggle_file(&folder.path("b.rs"), cx);
            assert_eq!(panel.commit_label(cx), "Commit 1 of 2, 1 in part");
            panel.draft_message(cx);
        });
        wait_until(cx, |cx| panel.read_with(cx, |panel, _| panel.work.is_none()));
        panel.update(cx, |panel, cx| {
            assert_eq!(panel.message.read(cx).text(), "The end of a");
            panel.commit(cx);
        });
        settled(cx, "trunk  ·  2 changed files");
        let said = panel.read_with(cx, |panel, cx| panel.lines(cx));
        assert!(said[2].starts_with("Committed ") && said[2].ends_with(" The end of a."), "{said:?}");
        // The model was shown what went into it and nothing else.
        let request = server.join().unwrap().remove(0);
        let body: serde_json::Value = serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
        let diff = body["messages"][0]["content"].as_str().unwrap();
        assert!(diff.contains("--- a/a.rs") && diff.contains("-five\n+FIVE"), "{diff}");
        assert!(!diff.contains("TWO") && !diff.contains("b.rs"), "{diff}");
        assert_eq!(said[3..], ["[x] Modified a.rs", "[ ] Modified b.rs"]);
        assert_eq!(git::head_text(&a).unwrap(), "one\ntwo\nthree\nfour\nFIVE\n");
        assert_eq!(git::head_text(&folder.path("b.rs")).unwrap(), "b\n");

        // A choice made on a file that has changed since is not acted on.
        folder.write("a.rs", "one\n2\nthree\nfour\nFIVE\n");
        panel.update(cx, |panel, cx| {
            panel.set_share(&a, git::Share::AllBut(changes[..1].to_vec()), cx);
            panel.message.update(cx, |message, cx| message.set_text("Stale", cx));
            panel.commit(cx);
        });
        settled(cx, "trunk  ·  2 changed files");
        assert_eq!(panel.read_with(cx, |panel, _| panel.status.clone().unwrap()), ("a.rs has changed since its changes were chosen: look at them again.".into(), true));
        assert_eq!(git::head_text(&a).unwrap(), "one\ntwo\nthree\nfour\nFIVE\n");
    }

    #[gpui::test]
    fn some_files_are_committed_branches_change_and_commits_travel(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let folder = TempProject::new(&[("a.rs", "one\n"), ("b.rs", "two\n")]);
        let elsewhere = TempProject::new(&[]);
        crate::git::testing::init_repo(&folder);
        crate::git::testing::set_author(&folder);
        folder.write("a.rs", "one\nmore\n");
        folder.write("b.rs", "TWO\n");
        folder.write("c.rs", "new\n");
        let project = cx.new(|_| Project::new());
        project.update(cx, |project, cx| project.set_root(&folder.root, cx).unwrap());
        let panel = cx.new(|cx| ChangesPanel::new(project.clone(), cx));
        let lines = |cx: &mut TestAppContext| panel.read_with(cx, |panel, cx| panel.lines(cx));
        // Waits for what was begun to be over and for the panel to say this.
        let settled = |cx: &mut TestAppContext, heading: &str| {
            let done = |cx: &mut TestAppContext| panel.read_with(cx, |panel, cx| !panel.is_busy() && panel.lines(cx)[0] == heading);
            for _ in 0..500 {
                cx.run_until_parked();
                if done(cx) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("the panel never said {heading:?}: {:?}", panel.read_with(cx, |panel, cx| panel.lines(cx)));
        };
        let git = |folder: &Path, args: &[&str]| {
            let done = std::process::Command::new("git").arg("-C").arg(folder).args(args).output().unwrap();
            assert!(done.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&done.stderr));
        };
        settled(cx, "trunk  ·  3 changed files");
        assert_eq!(lines(cx)[1..], ["Commit all", "[x] Modified a.rs", "[x] Modified b.rs", "[x] Added c.rs"]);

        // A file that is not ticked stays out of the commit.
        panel.update(cx, |panel, cx| {
            panel.toggle_file(&folder.path("b.rs"), cx);
            assert_eq!(panel.commit_label(cx), "Commit 2 of 3");
            panel.message.update(cx, |message, cx| message.set_text("Two files", cx));
            panel.commit(cx);
        });
        settled(cx, "trunk  ·  1 changed file");
        let said = lines(cx);
        assert!(said[2].starts_with("Committed ") && said[2].ends_with(" Two files."), "{said:?}");
        assert_eq!(said[3..], ["[ ] Modified b.rs"]);
        // With none ticked there is nothing to commit; all can be ticked
        // or unticked at once.
        panel.update(cx, |panel, cx| {
            panel.message.update(cx, |message, cx| message.set_text("None", cx));
            panel.commit(cx);
            assert_eq!(panel.status.clone().unwrap(), ("Tick at least one file to commit.".into(), true));
            panel.toggle_all(cx);
            assert_eq!(panel.commit_label(cx), "Commit all");
            panel.toggle_all(cx);
            assert_eq!(panel.commit_label(cx), "Commit 0 of 1");
        });

        // A branch is started with the changes still there, and left again.
        panel.update(cx, |panel, cx| panel.start_branch(" feature ".to_string(), cx));
        settled(cx, "feature  ·  1 changed file");
        assert_eq!(lines(cx)[2], "Started feature and switched to it.");
        panel.update(cx, |panel, cx| panel.switch_to(git::Branch { name: "trunk".to_string(), current: false, remote: false }, cx));
        settled(cx, "trunk  ·  1 changed file");
        assert_eq!(lines(cx)[2], "Now on trunk.");
        panel.update(cx, |panel, cx| panel.switch_to(git::Branch { name: "nowhere".to_string(), current: false, remote: false }, cx));
        settled(cx, "trunk  ·  1 changed file");
        assert!(panel.read_with(cx, |panel, _| panel.status.clone().unwrap().1));

        // Commits go to another side, which here is a folder next door,
        // and the heading says how many have not gone yet.
        let far = elsewhere.root.join("far.git");
        git(&elsewhere.root, &["init", "-q", "--bare", "-b", "trunk", far.to_str().unwrap()]);
        panel.update(cx, |panel, cx| panel.push(cx));
        settled(cx, "trunk  ·  1 changed file");
        assert!(lines(cx)[2].contains("no other side"), "{:?}", lines(cx));
        git(&folder.root, &["remote", "add", "origin", far.to_str().unwrap()]);
        panel.update(cx, |panel, cx| panel.push(cx));
        settled(cx, "trunk  ·  1 changed file");
        assert_eq!(lines(cx)[2], "Pushed, and the branch now follows origin.");
        panel.update(cx, |panel, cx| {
            panel.toggle_all(cx);
            panel.message.update(cx, |message, cx| message.set_text("The other one", cx));
            panel.commit(cx);
        });
        settled(cx, "trunk ↑1  ·  nothing to commit");
        panel.update(cx, |panel, cx| panel.push(cx));
        settled(cx, "trunk  ·  nothing to commit");
        assert_eq!(lines(cx)[2], "Pushed.");

        // What somebody else sent there is told of, and brought.
        let other = elsewhere.root.join("other");
        git(&elsewhere.root, &["clone", "-q", far.to_str().unwrap(), other.to_str().unwrap()]);
        std::fs::write(other.join("theirs.rs"), "theirs\n").unwrap();
        git(&other, &["add", "-A"]);
        git(&other, &["-c", "user.name=other", "-c", "user.email=other@example.com", "commit", "-q", "-m", "Theirs"]);
        git(&other, &["push", "-q", "origin", "trunk"]);
        panel.update(cx, |panel, cx| panel.fetch(cx));
        settled(cx, "trunk ↓1  ·  nothing to commit");
        panel.update(cx, |panel, cx| panel.pull(cx));
        settled(cx, "trunk  ·  nothing to commit");
        assert!(folder.path("theirs.rs").is_file());
    }
}
