//! Every problem the language servers know of in the folder, in the side
//! bar: file by file, errors, warnings and notes, each a click away.
//!
//! The servers report on files that are not open as well as on those that
//! are, so this is where to look for what an edit broke somewhere else.

use std::collections::HashSet;
use std::path::PathBuf;
#[cfg(test)]
use std::path::Path;

use gpui::{
    App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, KeyDownEvent, ScrollStrategy, SharedString,
    UniformListScrollHandle, Window, div, prelude::*, px, uniform_list,
};

use crate::editor::Severity;
use crate::language_servers::{LanguageServers, Problem};
use crate::project::Project;
use crate::theme::{Role, rgb};

const BACKGROUND: Role = Role::Panel;
const BORDER: Role = Role::Border;
const TEXT: Role = Role::SoftText;
const BRIGHT: Role = Role::Text;
const DIM: Role = Role::Dim;
const HOVER: Role = Role::Hover;
const SELECTED: Role = Role::Selected;
const ACCENT: Role = Role::Accent;

const ROW_HEIGHT: f32 = 22.;

pub enum ProblemsEvent {
    /// A problem was chosen: its file is to be shown, at the problem.
    Open(Problem),
    /// Escape: back to the file.
    Dismissed,
}

/// A row of the list.
enum Row {
    /// A file with problems, and how many of each kind it has.
    File { path: PathBuf, shown: SharedString, counts: [usize; 3], folded: bool },
    Problem(Problem),
}

pub struct ProblemsPanel {
    servers: Entity<LanguageServers>,
    project: Entity<Project>,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    rows: Vec<Row>,
    /// How many problems of each kind there are in all, and in how many
    /// files, whatever is listed.
    totals: ([usize; 3], usize),
    selected: usize,
    /// Leave out what is not an error.
    errors_only: bool,
    /// The files whose problems are put away under their names.
    folded: HashSet<PathBuf>,
}

/// The sign a kind of problem goes by.
fn sign(severity: Severity) -> &'static str {
    match severity {
        Severity::Error => "✕",
        Severity::Warning => "⚠",
        Severity::Info => "•",
    }
}

const KINDS: [Severity; 3] = [Severity::Error, Severity::Warning, Severity::Info];

/// How many problems of each kind there are among some.
fn counts<'a>(problems: impl Iterator<Item = &'a Problem>) -> [usize; 3] {
    let mut counts = [0; 3];
    for problem in problems {
        counts[KINDS.iter().position(|kind| *kind == problem.severity).unwrap_or(0)] += 1;
    }
    counts
}

/// "✕ 2  ⚠ 1": the kinds there are any of, with how many.
fn counts_label(counts: [usize; 3]) -> String {
    let parts: Vec<String> = KINDS.iter().zip(counts).filter(|(_, count)| *count > 0).map(|(kind, count)| format!("{} {count}", sign(*kind))).collect();
    parts.join("  ")
}

impl ProblemsPanel {
    pub fn new(servers: Entity<LanguageServers>, project: Entity<Project>, cx: &mut Context<Self>) -> Self {
        let mut seen = servers.read(cx).problems_revision();
        cx.observe(&servers, move |this, servers, cx| {
            let revision = servers.read(cx).problems_revision();
            if revision != seen {
                seen = revision;
                this.list(cx);
            }
        })
        .detach();
        let mut panel = Self {
            servers,
            project,
            focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            rows: Vec::new(),
            totals: ([0; 3], 0),
            selected: 0,
            errors_only: false,
            folded: HashSet::new(),
        };
        panel.list(cx);
        panel
    }

    /// Lays the problems out in rows afresh.
    fn list(&mut self, cx: &mut Context<Self>) {
        let problems = self.servers.read(cx).problems();
        let project = self.project.read(cx);
        let mut rows = Vec::new();
        let mut files = 0;
        for of_file in problems.chunk_by(|a, b| a.path == b.path) {
            files += 1;
            let path = &of_file[0].path;
            let listed: Vec<&Problem> = of_file.iter().filter(|problem| !self.errors_only || problem.severity == Severity::Error).collect();
            if listed.is_empty() {
                continue;
            }
            let folded = self.folded.contains(path);
            rows.push(Row::File { path: path.clone(), shown: project.display_path(path).into(), counts: counts(listed.iter().copied()), folded });
            if !folded {
                rows.extend(listed.into_iter().cloned().map(Row::Problem));
            }
        }
        self.totals = (counts(problems.iter()), files);
        self.folded.retain(|path| problems.iter().any(|problem| problem.path == *path));
        self.selected = self.selected.min(rows.len().saturating_sub(1));
        self.rows = rows;
        cx.notify();
    }

    /// Lists errors alone, or everything again.
    pub fn toggle_errors_only(&mut self, cx: &mut Context<Self>) {
        self.errors_only = !self.errors_only;
        self.list(cx);
    }

    fn heading(&self) -> String {
        let ([errors, warnings, notes], files) = self.totals;
        let some = |count: usize, one: &str, many: &str| (count > 0).then(|| format!("{count} {}", if count == 1 { one } else { many }));
        let parts: Vec<String> = [some(errors, "error", "errors"), some(warnings, "warning", "warnings"), some(notes, "note", "notes")].into_iter().flatten().collect();
        match parts.is_empty() {
            true => "No problems".to_string(),
            false => format!("{} in {files} {}", parts.join(", "), if files == 1 { "file" } else { "files" }),
        }
    }

    /// What is said in place of the list when it has nothing in it.
    fn empty_note(&self) -> Option<String> {
        if !self.rows.is_empty() {
            return None;
        }
        let ([errors, warnings, notes], _) = self.totals;
        Some(match errors + warnings + notes {
            0 => "The language servers have found nothing wrong. They look at the folder once one of its files is open.".to_string(),
            _ => "No errors. Warnings and notes are left out: \"Show all\" brings them back.".to_string(),
        })
    }

    /// What is shown, row by row, for tests to read.
    #[cfg(test)]
    pub fn lines(&self) -> Vec<String> {
        let mut lines = vec![self.heading()];
        lines.extend(self.rows.iter().map(|row| match row {
            Row::File { shown, counts, folded, .. } => format!("{shown}  {}{}", counts_label(*counts), if *folded { "  …" } else { "" }),
            Row::Problem(problem) => format!("  {} {}: {}", sign(problem.severity), problem.line, problem.message.lines().next().unwrap_or_default()),
        }));
        lines
    }

    fn select(&mut self, row: usize, cx: &mut Context<Self>) {
        self.selected = row.min(self.rows.len().saturating_sub(1));
        self.scroll.scroll_to_item(self.selected, ScrollStrategy::Center);
        cx.notify();
    }

    /// Enter or a click: a problem is gone to, a file's problems are put
    /// away or brought out again.
    fn take(&mut self, row: usize, cx: &mut Context<Self>) {
        match self.rows.get(row) {
            Some(Row::Problem(problem)) => {
                let problem = problem.clone();
                self.select(row, cx);
                cx.emit(ProblemsEvent::Open(problem));
            }
            Some(Row::File { path, folded, .. }) => {
                let (path, folded) = (path.clone(), *folded);
                self.set_folded(path, !folded, cx);
                self.select(row, cx);
            }
            None => {}
        }
    }

    fn set_folded(&mut self, path: PathBuf, folded: bool, cx: &mut Context<Self>) {
        match folded {
            true => self.folded.insert(path),
            false => self.folded.remove(&path),
        };
        self.list(cx);
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if keystroke.modifiers.platform || keystroke.modifiers.control || keystroke.modifiers.alt {
            return;
        }
        match keystroke.key.as_str() {
            "escape" => cx.emit(ProblemsEvent::Dismissed),
            "down" | "j" => self.select(self.selected + 1, cx),
            "up" | "k" => self.select(self.selected.saturating_sub(1), cx),
            "enter" => self.take(self.selected, cx),
            // Left puts a file's problems away, from the file or from any
            // of them; right brings them out.
            "left" | "right" => {
                let folded = keystroke.key == "left";
                let file = self.rows[..(self.selected + 1).min(self.rows.len())].iter().rposition(|row| matches!(row, Row::File { .. }));
                if let Some((file, Row::File { path, .. })) = file.map(|file| (file, &self.rows[file])) {
                    self.set_folded(path.clone(), folded, cx);
                    self.select(file, cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    fn render_row(&self, index: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let row = div()
            .id(index)
            .debug_selector(move || format!("problem-{index}"))
            .w_full()
            .h(px(ROW_HEIGHT))
            .flex()
            .items_center()
            .gap_2()
            .cursor_pointer()
            .hover(|style| style.bg(rgb(HOVER)))
            .when(index == self.selected, |row| row.bg(rgb(SELECTED)))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.take(index, cx)));
        match &self.rows[index] {
            Row::File { shown, counts, folded, .. } => row
                .px_3()
                .text_color(rgb(BRIGHT))
                .child(div().flex_none().w(px(8.)).text_color(rgb(DIM)).child(if *folded { "▸" } else { "▾" }))
                .child(div().flex_1().truncate().child(shown.clone()))
                .child(div().flex_none().text_color(rgb(DIM)).child(counts_label(*counts))),
            Row::Problem(problem) => row
                .pl(px(28.))
                .pr_3()
                .child(div().flex_none().w(px(10.)).text_color(rgb(problem.severity.color())).child(sign(problem.severity)))
                .child(div().flex_1().truncate().child(problem.message.lines().next().unwrap_or_default().to_string()))
                .child(div().flex_none().text_color(rgb(DIM)).child(format!("Ln {}", problem.line))),
        }
    }
}

impl EventEmitter<ProblemsEvent> for ProblemsPanel {}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use gpui::TestAppContext;

    use super::*;
    use crate::project::testing::TempProject;

    #[gpui::test]
    fn problems_are_listed_by_file_narrowed_put_away_and_gone_to(cx: &mut TestAppContext) {
        let folder = TempProject::new(&[("src/main.rs", "fn main() {}\n"), ("src/lib.rs", "\n")]);
        let project = cx.new(|_| Project::new());
        project.update(cx, |project, cx| project.set_root(&folder.root, cx).unwrap());
        let servers = cx.new(|cx| LanguageServers::new(project.clone(), cx));
        let panel = cx.new(|cx| ProblemsPanel::new(servers.clone(), project.clone(), cx));
        let opened = Rc::new(RefCell::new(Vec::new()));
        cx.update(|cx| {
            let opened = opened.clone();
            cx.subscribe(&panel, move |_, event, _| {
                if let ProblemsEvent::Open(problem) = event {
                    opened.borrow_mut().push(format!("{}:{}", problem.path.file_name().unwrap().to_string_lossy(), problem.line));
                }
            })
            .detach();
        });
        let lines = |cx: &mut TestAppContext| panel.read_with(cx, |panel, _| panel.lines());
        assert_eq!(lines(cx), ["No problems"]);
        assert!(panel.read_with(cx, |panel, _| panel.empty_note()).unwrap().contains("found nothing wrong"));

        // What the servers report shows as it comes.
        servers.update(cx, |servers, cx| {
            servers.set_problems(&folder.path("src/main.rs"), &[(4, 1, Severity::Warning, "unused variable\nnote: prefix it"), (2, 5, Severity::Error, "no such name")], cx);
            servers.set_problems(&folder.path("src/lib.rs"), &[(1, 1, Severity::Warning, "unused import")], cx);
            servers.set_problems(Path::new("/elsewhere/dep.rs"), &[(7, 1, Severity::Info, "could be shorter")], cx);
        });
        cx.run_until_parked();
        assert_eq!(
            lines(cx),
            [
                "1 error, 2 warnings, 1 note in 3 files",
                "/elsewhere/dep.rs  • 1",
                "  • 7: could be shorter",
                "src/lib.rs  ⚠ 1",
                "  ⚠ 1: unused import",
                "src/main.rs  ✕ 1  ⚠ 1",
                "  ✕ 2: no such name",
                "  ⚠ 4: unused variable",
            ]
        );
        assert_eq!(panel.read_with(cx, |panel, _| panel.empty_note()), None);

        // Errors alone can be asked for; the heading still counts it all.
        panel.update(cx, |panel, cx| panel.toggle_errors_only(cx));
        assert_eq!(lines(cx), ["1 error, 2 warnings, 1 note in 3 files", "src/main.rs  ✕ 1", "  ✕ 2: no such name"]);
        panel.update(cx, |panel, cx| panel.toggle_errors_only(cx));

        // Taking a file puts its problems away; taking a problem goes to it.
        panel.update(cx, |panel, cx| {
            panel.take(4, cx);
            assert_eq!(panel.lines()[5..], ["src/main.rs  ✕ 1  ⚠ 1  …"]);
            panel.take(4, cx);
            panel.take(6, cx);
            panel.take(1, cx);
        });
        assert_eq!(*opened.borrow(), ["main.rs:4", "dep.rs:7"]);

        // A file whose problems are all mended leaves the list.
        servers.update(cx, |servers, cx| {
            servers.set_problems(&folder.path("src/main.rs"), &[], cx);
            servers.set_problems(Path::new("/elsewhere/dep.rs"), &[], cx);
        });
        cx.run_until_parked();
        assert_eq!(lines(cx), ["1 warning in 1 file", "src/lib.rs  ⚠ 1", "  ⚠ 1: unused import"]);
        panel.update(cx, |panel, cx| {
            assert_eq!(panel.selected, 1);
            panel.toggle_errors_only(cx);
            assert!(panel.empty_note().unwrap().starts_with("No errors."));
        });
    }
}

impl Focusable for ProblemsPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ProblemsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let filter = if self.errors_only { "Show all" } else { "Errors only" };
        div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(BACKGROUND))
            .text_color(rgb(TEXT))
            .text_size(px(12.))
            .child(
                div()
                    .h(px(32.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .child(div().flex_1().truncate().text_color(rgb(DIM)).child(self.heading()))
                    .child(
                        div()
                            .id("problems-filter")
                            .debug_selector(|| "problems-filter".to_string())
                            .flex_none()
                            .cursor_pointer()
                            .text_color(rgb(ACCENT))
                            .hover(|style| style.text_color(rgb(BRIGHT)))
                            .child(filter)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_errors_only(cx))),
                    ),
            )
            .children(self.empty_note().map(|note| div().p_3().text_color(rgb(DIM)).child(note)))
            .child(
                uniform_list(
                    "problem-rows",
                    self.rows.len(),
                    cx.processor(|this, range: std::ops::Range<usize>, _, cx| range.map(|index| this.render_row(index, cx)).collect::<Vec<_>>()),
                )
                .track_scroll(self.scroll.clone())
                .flex_1(),
            )
    }
}
