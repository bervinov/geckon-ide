//! Search across the files of the open folder, in the side bar.
//!
//! Results appear as the query is typed. The search runs off the main thread
//! and is abandoned as soon as the query changes again.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{
    App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, HighlightStyle,
    ScrollStrategy, SharedString, StyledText, Task, UniformListScrollHandle, Window, div,
    prelude::*, px, rgb, uniform_list,
};

use crate::editor::{Editor, EditorEvent};
use crate::project::Project;
use crate::search::{FileMatch, FileMatches, Matcher, search_files};

const BACKGROUND: u32 = 0x1a1b1e;
const BORDER: u32 = 0x2c2e33;
const INPUT: u32 = 0x26282d;
const TEXT: u32 = 0xabb2bf;
const BRIGHT: u32 = 0xd7dae0;
const DIM: u32 = 0x7f848e;
const HOVER: u32 = 0x26282d;
const SELECTED: u32 = 0x2c313a;
const MATCH: u32 = 0xe5c07b;
const ACCENT: u32 = 0x61afef;
const ERROR: u32 = 0xe06c75;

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
}

impl SearchPanel {
    pub fn new(project: Entity<Project>, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| Editor::line("Search in files", cx));
        cx.subscribe(&input, |this, _, event, cx| match event {
            EditorEvent::Submitted => this.confirm(cx),
            EditorEvent::Escaped => cx.emit(SearchPanelEvent::Dismissed),
            EditorEvent::Previous => this.select(false, cx),
            EditorEvent::Next => this.select(true, cx),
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
        }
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

    fn summary(&self) -> SharedString {
        let matches = self.results.matches.len();
        let files = self
            .rows
            .iter()
            .filter(|row| matches!(row, Row::File(..)))
            .count();
        if let Some(error) = &self.error {
            error.clone()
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
            let matches = match matches {
                1 => "1 match".to_string(),
                count => format!("{count} matches"),
            };
            let files = match files {
                1 => "1 file".to_string(),
                count => format!("{count} files"),
            };
            format!("{matches} in {files}").into()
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
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
                            .text_color(rgb(if self.error.is_some() { ERROR } else { DIM }))
                            .child(self.summary()),
                    ),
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
}
