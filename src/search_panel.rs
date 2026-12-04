//! Search across the files of the open folder, in the side bar.
//!
//! Results appear as the query is typed. The search runs off the main thread
//! and is abandoned as soon as the query changes again.
//!
//! Every match can be replaced at once. A file open in a tab is changed
//! there, unsaved and undoable; the others are written to disk, which is
//! why replacing asks first.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{
    App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, HighlightStyle,
    ScrollStrategy, SharedString, StyledText, Task, UniformListScrollHandle, Window, div,
    prelude::*, px, uniform_list,
};
use crate::theme::{Role, rgb};

use crate::editor::{Editor, EditorEvent};
use crate::project::Project;
use crate::search::{FileMatch, FileMatches, Matcher, replace_in_files, replacing, search_files};

const BACKGROUND: Role = Role::Panel;
const BORDER: Role = Role::Border;
const INPUT: Role = Role::Input;
const TEXT: Role = Role::SoftText;
const BRIGHT: Role = Role::Text;
const DIM: Role = Role::Dim;
const HOVER: Role = Role::Hover;
const SELECTED: Role = Role::Selected;
const MATCH: Role = Role::Match;
const ACCENT: Role = Role::Accent;
const ERROR: Role = Role::Error;

const ROW_HEIGHT: f32 = 22.;
/// A query shorter than this would match nearly every line.
const MIN_QUERY_CHARS: usize = 2;
const MAX_MATCHES: usize = 2000;

pub enum SearchPanelEvent {
    /// A result was chosen: show it in the editor.
    Open {
        /// Relative to the open folder.
        path: PathBuf,
        line: usize,
        column: usize,
        /// Byte length of the matched text.
        len: usize,
    },
    /// Escape: back to the file.
    Dismissed,
}

#[derive(Clone, Debug, PartialEq)]
enum Row {
    /// A file with matches, and how many it has.
    File(SharedString, usize),
    /// A match, by its index in the results.
    Match(usize),
}

/// A search that is still running. Dropping it tells the worker to stop.
struct Running {
    cancelled: Arc<AtomicBool>,
    _task: Task<()>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

pub struct SearchPanel {
    project: Entity<Project>,
    input: Entity<Editor>,
    /// The query the results on screen, or on their way, are for.
    query: String,
    /// Read the query as a regular expression.
    is_regex: bool,
    /// What the results are, when they are not for the query: the uses of a
    /// name, say, as found by a language server.
    label: Option<SharedString>,
    /// Why the query cannot be searched for, if it is a pattern that does
    /// not parse.
    error: Option<SharedString>,
    results: FileMatches,
    rows: Vec<Row>,
    /// Index into `rows` of the chosen match.
    selected: Option<usize>,
    running: Option<Running>,
    scroll: UniformListScrollHandle,
    /// What the matches are to be replaced with.
    replacement: Entity<Editor>,
    /// The user has asked to replace every match and not yet said yes.
    confirming_replace: bool,
    /// Files being rewritten.
    replacing: Option<Running>,
    /// What the last replacement came to, until the query changes.
    replaced: Option<(SharedString, bool)>,
    /// Move the keyboard to this field on the next frame.
    focus_request: Option<Entity<Editor>>,
    /// The list of the folder's files last handed to the background reader.
    warmed: Arc<Vec<PathBuf>>,
}

impl SearchPanel {
    pub fn new(project: Entity<Project>, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| Editor::line("Search in files", cx));
        cx.subscribe(&input, |this, _, event, cx| match event {
            EditorEvent::Submitted => this.confirm(cx),
            EditorEvent::Escaped => cx.emit(SearchPanelEvent::Dismissed),
            EditorEvent::Previous => this.select(false, cx),
            EditorEvent::Next => this.select(true, cx),
            EditorEvent::Tab => {
                this.focus_request = Some(this.replacement.clone());
                cx.notify();
            }
            _ => {}
        })
        .detach();
        let replacement = cx.new(|cx| Editor::line("Replace with", cx));
        cx.subscribe(&replacement, |this, _, event, cx| match event {
            // Enter asks; Enter again is the answer.
            EditorEvent::Submitted if this.confirming_replace => this.replace_all(cx),
            EditorEvent::Submitted => this.ask_to_replace(cx),
            EditorEvent::Escaped if this.confirming_replace => {
                this.confirming_replace = false;
                cx.notify();
            }
            EditorEvent::Escaped => cx.emit(SearchPanelEvent::Dismissed),
            EditorEvent::Tab => {
                this.focus_request = Some(this.input.clone());
                cx.notify();
            }
            _ => {}
        })
        .detach();
        cx.observe(&input, |this, input, cx| {
            let query = input.read(cx).text();
            if query != this.query {
                this.search(query, cx);
            }
        })
        .detach();
        cx.observe(&project, |this, _, cx| this.warm(cx)).detach();
        Self {
            project,
            input,
            query: String::new(),
            is_regex: false,
            label: None,
            error: None,
            results: FileMatches::default(),
            rows: Vec::new(),
            selected: None,
            running: None,
            scroll: UniformListScrollHandle::new(),
            replacement,
            confirming_replace: false,
            replacing: None,
            replaced: None,
            focus_request: None,
            warmed: Arc::default(),
        }
    }

    /// Hands each new list of the folder's files to the background reader,
    /// so that their text is in memory before the first search.
    fn warm(&mut self, cx: &mut Context<Self>) {
        let project = self.project.read(cx);
        let files = project.files();
        let Some(root) = project.root().filter(|_| !files.is_empty() && !Arc::ptr_eq(&files, &self.warmed)) else {
            return;
        };
        crate::search::warm(root.to_path_buf(), files.clone());
        self.warmed = files;
    }

    /// Whether there is something a replacement could be made in: matches
    /// of a query, not results that came from elsewhere.
    fn can_replace(&self) -> bool {
        self.label.is_none() && self.error.is_none() && !self.results.matches.is_empty() && self.replacing.is_none()
    }

    /// Asks before every match is replaced: files are written.
    fn ask_to_replace(&mut self, cx: &mut Context<Self>) {
        self.confirming_replace = self.can_replace();
        cx.notify();
    }

    /// The question put before replacing.
    fn replace_question(&self, cx: &App) -> SharedString {
        let with = self.replacement.read(cx).text();
        let with = if with.is_empty() { "nothing".to_string() } else { format!("\u{201c}{with}\u{201d}") };
        if self.results.truncated {
            format!("Replace every match in the project with {with}?").into()
        } else {
            format!("Replace {} with {with}?", self.counts()).into()
        }
    }

    /// Replaces every match of the query in the project. The files open in
    /// tabs are changed in the editor, each as one step that can be undone,
    /// and left unsaved; the rest are written to disk.
    fn replace_all(&mut self, cx: &mut Context<Self>) {
        self.confirming_replace = false;
        if !self.can_replace() {
            return;
        }
        let Ok(matcher) = Matcher::new(&self.query, self.is_regex) else {
            return;
        };
        let replacement = self.replacement.read(cx).text();
        let project = self.project.read(cx);
        let Some(root) = project.root().map(Path::to_path_buf) else {
            return;
        };
        let files = project.files();
        let searched: HashSet<&PathBuf> = files.iter().collect();
        // The open files first, here, where their text is.
        let mut open = HashSet::new();
        let (mut matches_in_tabs, mut changed_tabs) = (0, 0);
        for editor in project.tabs().to_vec() {
            let path = {
                let buffer = editor.read(cx).buffer();
                buffer.path().and_then(|path| path.strip_prefix(&root).ok()).map(Path::to_path_buf)
            };
            let Some(path) = path.filter(|path| searched.contains(path)) else {
                continue;
            };
            let text = editor.read(cx).buffer().text();
            let matches = matcher.find_all(&text, usize::MAX);
            if let Some((span, replaced)) = replacing(&text, &matches, &replacement) {
                editor.update(cx, |editor, cx| editor.replace(span, &replaced, cx));
                matches_in_tabs += matches.len();
                changed_tabs += 1;
            }
            open.insert(path);
        }

        let cancelled = Arc::new(AtomicBool::new(false));
        let worker = cx.background_spawn({
            let cancelled = cancelled.clone();
            async move { replace_in_files(&root, &files, &open, &matcher, &replacement, &cancelled) }
        });
        let task = cx.spawn(async move |this, cx| {
            let on_disk = worker.await;
            this.update(cx, |this, cx| {
                this.replacing = None;
                // The files on disk are not what they were.
                this.project.update(cx, |project, cx| project.files_changed(cx));
                let count = |count: usize, one: &str, many: &str| match count {
                    1 => format!("1 {one}"),
                    count => format!("{count} {many}"),
                };
                let matches = count(matches_in_tabs + on_disk.matches, "match", "matches");
                let files = count(changed_tabs + on_disk.files, "file", "files");
                let mut said = format!("Replaced {matches} in {files}.");
                match changed_tabs {
                    0 => {}
                    1 => said.push_str(" 1 open file is changed but not saved."),
                    tabs => said.push_str(&format!(" {tabs} open files are changed but not saved.")),
                }
                if let Some((path, cause)) = on_disk.failed.first() {
                    let more = match on_disk.failed.len() - 1 {
                        0 => String::new(),
                        more => format!(" and {more} more"),
                    };
                    said.push_str(&format!(" {}{more} could not be written: {cause}.", path.display()));
                }
                // What is left of the matches, which is none unless the
                // new text has the query in it.
                this.search(this.query.clone(), cx);
                this.replaced = Some((said.into(), !on_disk.failed.is_empty()));
                cx.notify();
            })
            .ok();
        });
        self.replacing = Some(Running { cancelled, _task: task });
        cx.notify();
    }

    /// Puts the keyboard in the search box, with `query` in it if one is given.
    pub fn focus(&mut self, query: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        let query = query.map(str::to_string).unwrap_or_else(|| self.query.clone());
        // Selected, so that typing replaces what was searched for last time.
        self.input.update(cx, |input, cx| input.set_text(&query, cx));
        window.focus(&self.input.focus_handle(cx));
    }

    /// Shows results that came from elsewhere than a search, under `label`.
    pub fn show_results(&mut self, label: String, results: FileMatches, cx: &mut Context<Self>) {
        self.running = None;
        self.error = None;
        self.label = Some(label.into());
        self.set_results(results);
        cx.notify();
    }

    /// Starts over with `query`, dropping any search still under way.
    fn search(&mut self, query: String, cx: &mut Context<Self>) {
        self.query = query.clone();
        self.running = None;
        self.error = None;
        self.label = None;
        self.replaced = None;
        self.confirming_replace = false;
        self.set_results(FileMatches::default());
        cx.notify();
        let project = self.project.read(cx);
        let Some(root) = project.root().map(|root| root.to_path_buf()) else {
            return;
        };
        if query.chars().count() < MIN_QUERY_CHARS {
            return;
        }
        let matcher = match Matcher::new(&query, self.is_regex) {
            Ok(matcher) => matcher,
            Err(error) => {
                self.error = Some(error.into());
                return;
            }
        };
        let files = project.files();
        // Open files are searched as they are in the editor, saved or not.
        let unsaved = project.unsaved_texts(cx);

        let cancelled = Arc::new(AtomicBool::new(false));
        let worker = cx.background_spawn({
            let cancelled = cancelled.clone();
            async move { search_files(&root, &files, &unsaved, &matcher, MAX_MATCHES, &cancelled) }
        });
        let task = cx.spawn(async move |this, cx| {
            let results = worker.await;
            this.update(cx, |this, cx| {
                this.running = None;
                this.set_results(results);
                cx.notify();
            })
            .ok();
        });
        self.running = Some(Running {
            cancelled,
            _task: task,
        });
    }

    fn set_results(&mut self, results: FileMatches) {
        self.rows.clear();
        let mut index = 0;
        while index < results.matches.len() {
            let path = &results.matches[index].path;
            let count = results.matches[index..]
                .iter()
                .take_while(|found| found.path == *path)
                .count();
            self.rows
                .push(Row::File(path.display().to_string().into(), count));
            self.rows.extend((index..index + count).map(Row::Match));
            index += count;
        }
        self.results = results;
        self.selected = self.rows.iter().position(|row| matches!(row, Row::Match(_)));
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
    }

    /// Moves the choice to the next match, or the one before, skipping the
    /// file headings and wrapping around.
    fn select(&mut self, forward: bool, cx: &mut Context<Self>) {
        let count = self.rows.len();
        let Some(mut row) = self.selected else {
            return;
        };
        for _ in 0..count {
            row = if forward { (row + 1) % count } else { (row + count - 1) % count };
            if matches!(self.rows[row], Row::Match(_)) {
                break;
            }
        }
        self.selected = Some(row);
        self.scroll.scroll_to_item(row, ScrollStrategy::Top);
        cx.notify();
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        let Some(Row::Match(index)) = self.selected.and_then(|row| self.rows.get(row)) else {
            return;
        };
        let found = &self.results.matches[*index];
        cx.emit(SearchPanelEvent::Open {
            path: found.path.clone(),
            line: found.line,
            column: found.column,
            len: found.range.len(),
        });
    }

    /// How many matches there are in how many files, in words.
    fn counts(&self) -> String {
        let files = self.rows.iter().filter(|row| matches!(row, Row::File(..))).count();
        let matches = match self.results.matches.len() {
            1 => "1 match".to_string(),
            count => format!("{count} matches"),
        };
        let files = match files {
            1 => "1 file".to_string(),
            count => format!("{count} files"),
        };
        format!("{matches} in {files}")
    }

    fn summary(&self) -> SharedString {
        let matches = self.results.matches.len();
        if let Some(error) = &self.error {
            error.clone()
        } else if self.replacing.is_some() {
            "Replacing…".into()
        } else if let Some((replaced, _)) = &self.replaced {
            replaced.clone()
        } else if let Some(label) = &self.label {
            label.clone()
        } else if self.running.is_some() {
            "Searching…".into()
        } else if self.query.chars().count() < MIN_QUERY_CHARS {
            "Type at least two characters".into()
        } else if matches == 0 {
            "No results".into()
        } else if self.results.truncated {
            format!("First {matches} matches; narrow the search to see the rest").into()
        } else {
            self.counts().into()
        }
    }

    fn render_row(&self, index: usize, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let row = div().id(index).w_full().h(px(ROW_HEIGHT)).flex().items_center().gap_2();
        match &self.rows[index] {
            Row::File(path, count) => row
                .px_2()
                .text_color(rgb(BRIGHT))
                .child(div().truncate().child(path.clone()))
                .child(div().flex_none().text_color(rgb(DIM)).child(count.to_string())),
            Row::Match(found) => {
                let FileMatch { line, text, range, .. } = &self.results.matches[*found];
                let highlight = HighlightStyle {
                    color: Some(rgb(MATCH).into()),
                    ..Default::default()
                };
                let text = StyledText::new(text.clone()).with_highlights([(range.clone(), highlight)]);
                row.pl_4()
                    .pr_2()
                    .cursor_pointer()
                    .when(self.selected == Some(index), |this| this.bg(rgb(SELECTED)))
                    .hover(|style| style.bg(rgb(HOVER)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.selected = Some(index);
                        this.confirm(cx);
                        cx.notify();
                    }))
                    .child(div().flex_none().text_color(rgb(DIM)).child(line.to_string()))
                    .child(div().truncate().font_family("Menlo").child(text))
            }
        }
    }
}

impl EventEmitter<SearchPanelEvent> for SearchPanel {}

impl Focusable for SearchPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.focus_handle(cx)
    }
}

impl Render for SearchPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(field) = self.focus_request.take() {
            window.focus(&field.focus_handle(cx));
        }
        let can_replace = self.can_replace();
        let failed = self.error.is_some() || self.replaced.as_ref().is_some_and(|(_, failed)| *failed);
        let small_button = |id: &'static str, label: &'static str| {
            div()
                .id(id)
                .flex_none()
                .h(px(24.))
                .px_2()
                .flex()
                .items_center()
                .rounded_sm()
                .cursor_pointer()
                .hover(|style| style.bg(rgb(HOVER)))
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
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_2()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .flex_1()
                                    .h(px(26.))
                                    .px_2()
                                    .py(px(2.))
                                    .rounded_sm()
                                    .border_1()
                                    .border_color(rgb(BORDER))
                                    .bg(rgb(INPUT))
                                    .text_color(rgb(BRIGHT))
                                    .child(self.input.clone()),
                            )
                            .child(
                                div()
                                    .id("search-regex")
                                    .flex_none()
                                    .h(px(24.))
                                    .px_2()
                                    .flex()
                                    .items_center()
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .font_family("Menlo")
                                    .text_color(rgb(if self.is_regex { ACCENT } else { DIM }))
                                    .when(self.is_regex, |this| this.bg(rgb(SELECTED)))
                                    .hover(|style| style.bg(rgb(HOVER)))
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.is_regex = !this.is_regex;
                                        this.search(this.query.clone(), cx);
                                    }))
                                    .child(".*"),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .flex_1()
                                    .h(px(26.))
                                    .px_2()
                                    .py(px(2.))
                                    .rounded_sm()
                                    .border_1()
                                    .border_color(rgb(BORDER))
                                    .bg(rgb(INPUT))
                                    .text_color(rgb(BRIGHT))
                                    .child(self.replacement.clone()),
                            )
                            .child(
                                small_button("replace-in-files", "Replace All")
                                    .debug_selector(|| "replace-in-files".into())
                                    .text_color(rgb(if can_replace { ACCENT } else { DIM }))
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.ask_to_replace(cx))),
                            ),
                    )
                    .child(if self.confirming_replace {
                        // Files are about to be written: said, and asked.
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .text_color(rgb(BRIGHT))
                            .child(self.replace_question(cx))
                            .child(
                                div()
                                    .text_color(rgb(DIM))
                                    .child("Open files are changed in their tabs; the others are written to disk."),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap_1()
                                    .child(
                                        small_button("confirm-replace", "Replace")
                                            .text_color(rgb(ACCENT))
                                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.replace_all(cx))),
                                    )
                                    .child(small_button("cancel-replace", "Cancel").on_click(cx.listener(
                                        |this, _: &ClickEvent, _, cx| {
                                            this.confirming_replace = false;
                                            cx.notify();
                                        },
                                    ))),
                            )
                    } else {
                        div().text_color(rgb(if failed { ERROR } else { DIM })).child(self.summary())
                    }),
            )
            .child(
                uniform_list(
                    "search-results",
                    self.rows.len(),
                    cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                        range.map(|index| this.render_row(index, cx)).collect::<Vec<_>>()
                    }),
                )
                .track_scroll(self.scroll.clone())
                .flex_1(),
            )
    }
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::*;
    use crate::project::testing::TempProject;

    #[gpui::test]
    fn results_are_grouped_by_file_and_lead_to_their_line(cx: &mut TestAppContext) {
        let folder = TempProject::new(&[
            ("src/a.rs", "let needle = 1;\nlet other = needle;\n"),
            ("src/b.rs", "// nothing\n// needle\n"),
            ("src/c.rs", "// plain\n"),
        ]);
        let project = cx.new(|_| Project::new());
        project.update(cx, |project, cx| project.set_root(&folder.root, cx).unwrap());
        cx.run_until_parked();
        let panel = cx.new(|cx| SearchPanel::new(project.clone(), cx));
        let opened = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        cx.update(|cx| {
            let opened = opened.clone();
            cx.subscribe(&panel, move |_, event, _| {
                if let SearchPanelEvent::Open { path, line, column, len } = event {
                    opened
                        .borrow_mut()
                        .push(format!("{}:{line}:{column}+{len}", path.display()));
                }
            })
            .detach();
        });
        let input = panel.read_with(cx, |panel, _| panel.input.clone());

        input.update(cx, |input, cx| input.set_text("needle", cx));
        cx.run_until_parked();
        panel.update(cx, |panel, cx| {
            assert_eq!(
                panel.rows,
                [
                    Row::File("src/a.rs".into(), 2),
                    Row::Match(0),
                    Row::Match(1),
                    Row::File("src/b.rs".into(), 1),
                    Row::Match(2),
                ]
            );
            assert_eq!(panel.summary(), "3 matches in 2 files");
            // The choice starts on the first match and steps over file headings.
            assert_eq!(panel.selected, Some(1));
            panel.select(true, cx);
            panel.select(true, cx);
            assert_eq!(panel.selected, Some(4));
            panel.confirm(cx);
            panel.select(true, cx);
            assert_eq!(panel.selected, Some(1));
        });
        cx.run_until_parked();
        assert_eq!(*opened.borrow(), ["src/b.rs:2:4+6"]);

        // Unsaved text in a tab is what gets searched.
        let editor = project.update(cx, |project, cx| project.open(&folder.path("src/c.rs"), cx).unwrap());
        editor.update(cx, |editor, cx| editor.replace(0..0, "needle ", cx));
        input.update(cx, |input, cx| input.set_text("Needle", cx));
        cx.run_until_parked();
        panel.read_with(cx, |panel, _| assert_eq!(panel.summary(), "No results"));
        input.update(cx, |input, cx| input.set_text("needle //", cx));
        cx.run_until_parked();
        panel.read_with(cx, |panel, _| assert_eq!(panel.rows[0], Row::File("src/c.rs".into(), 1)));

        // As a pattern the query is matched as one, and a broken pattern says so.
        panel.update(cx, |panel, cx| {
            panel.is_regex = true;
            panel.search(r"let \w+ = \d".into(), cx);
        });
        cx.run_until_parked();
        panel.update(cx, |panel, cx| {
            assert_eq!(panel.summary(), "1 match in 1 file");
            panel.search("let (".into(), cx);
            assert!(panel.summary().starts_with("Bad pattern"), "{}", panel.summary());
            panel.is_regex = false;
        });

        input.update(cx, |input, cx| input.set_text("n", cx));
        cx.run_until_parked();
        panel.read_with(cx, |panel, _| {
            assert!(panel.rows.is_empty());
            assert_eq!(panel.summary(), "Type at least two characters");
        });
    }

    #[gpui::test]
    fn every_match_in_the_project_is_replaced_once_the_user_says_so(cx: &mut TestAppContext) {
        let folder = TempProject::new(&[
            ("src/a.rs", "let needle = 1;\nlet other = needle;\n"),
            ("src/b.rs", "// nothing\n// Needle and needle\n"),
            ("src/c.rs", "// plain\n"),
            ("src/d.rs", "fn needle() {}\n"),
        ]);
        let project = cx.new(|_| Project::new());
        project.update(cx, |project, cx| project.set_root(&folder.root, cx).unwrap());
        cx.run_until_parked();
        let panel = cx.new(|cx| SearchPanel::new(project.clone(), cx));
        let (input, replacement) = panel.read_with(cx, |panel, _| (panel.input.clone(), panel.replacement.clone()));
        // One file is open and has been typed in; another is open as it is on disk.
        let (a, d) = project.update(cx, |project, cx| {
            (project.open(&folder.path("src/a.rs"), cx).unwrap(), project.open(&folder.path("src/d.rs"), cx).unwrap())
        });
        a.update(cx, |editor, cx| editor.replace(0..0, "// needle\n", cx));
        let settle = |cx: &mut TestAppContext| {
            for _ in 0..200 {
                cx.run_until_parked();
                if panel.read_with(cx, |panel, _| panel.running.is_none() && panel.replacing.is_none()) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            panic!("the panel never came to rest");
        };

        // With nothing found there is nothing to ask about.
        panel.update(cx, |panel, cx| {
            panel.ask_to_replace(cx);
            assert!(!panel.confirming_replace);
        });
        input.update(cx, |input, cx| input.set_text("needle", cx));
        replacement.update(cx, |field, cx| field.set_text("pin", cx));
        settle(cx);
        // Asking writes nothing, and saying no leaves it there.
        panel.update(cx, |panel, cx| {
            assert_eq!(panel.summary(), "6 matches in 3 files");
            panel.ask_to_replace(cx);
            assert!(panel.confirming_replace);
            assert_eq!(panel.replace_question(cx), "Replace 6 matches in 3 files with \u{201c}pin\u{201d}?");
        });
        replacement.update(cx, |_, cx| cx.emit(EditorEvent::Escaped));
        cx.run_until_parked();
        assert!(!panel.read_with(cx, |panel, _| panel.confirming_replace));
        assert_eq!(folder.read("src/b.rs"), "// nothing\n// Needle and needle\n");

        // Enter in the field asks, and Enter again is a yes.
        replacement.update(cx, |_, cx| cx.emit(EditorEvent::Submitted));
        cx.run_until_parked();
        assert!(panel.read_with(cx, |panel, _| panel.confirming_replace));
        replacement.update(cx, |_, cx| cx.emit(EditorEvent::Submitted));
        settle(cx);
        // The files not open are written; a query in small letters finds
        // any capitals, and what it finds is replaced as it is asked.
        assert_eq!(folder.read("src/b.rs"), "// nothing\n// pin and pin\n");
        assert_eq!(folder.read("src/c.rs"), "// plain\n");
        // The open ones are changed in their tabs, unsaved, a step that
        // can be undone; on disk they are as they were.
        assert_eq!(a.read_with(cx, |editor, _| editor.text()), "// pin\nlet pin = 1;\nlet other = pin;\n");
        assert_eq!(d.read_with(cx, |editor, _| (editor.text(), editor.buffer().is_dirty())), ("fn pin() {}\n".to_string(), true));
        assert_eq!(folder.read("src/a.rs"), "let needle = 1;\nlet other = needle;\n");
        assert_eq!(folder.read("src/d.rs"), "fn needle() {}\n");
        panel.read_with(cx, |panel, _| {
            assert_eq!(panel.summary(), "Replaced 6 matches in 3 files. 2 open files are changed but not saved.");
            assert!(panel.rows.is_empty() && !panel.can_replace());
        });
        a.update(cx, |editor, cx| editor.undo(cx));
        assert_eq!(a.read_with(cx, |editor, _| editor.text()), "// needle\nlet needle = 1;\nlet other = needle;\n");

        // A pattern is replaced where it matches, with nothing if so asked;
        // results that are not of a query are not for replacing.
        panel.update(cx, |panel, cx| {
            panel.is_regex = true;
            panel.search(r"// \w+ and ".into(), cx);
        });
        replacement.update(cx, |field, cx| field.set_text("", cx));
        settle(cx);
        panel.update(cx, |panel, cx| {
            panel.ask_to_replace(cx);
            assert_eq!(panel.replace_question(cx), "Replace 1 match in 1 file with nothing?");
            panel.replace_all(cx);
        });
        settle(cx);
        assert_eq!(folder.read("src/b.rs"), "// nothing\npin\n");
        assert_eq!(panel.read_with(cx, |panel, _| panel.summary()), "Replaced 1 match in 1 file.");
        panel.update(cx, |panel, cx| {
            let found = FileMatch { path: "src/c.rs".into(), line: 1, column: 1, text: "// plain".into(), range: 0..2 };
            panel.show_results("Uses of plain".into(), FileMatches { matches: vec![found], truncated: false }, cx);
            panel.ask_to_replace(cx);
            assert!(!panel.confirming_replace);
        });
    }
}
