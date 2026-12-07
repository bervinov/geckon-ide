//! The branch graph, over the editor: the commits of every branch, the
//! latest first, a line for each branch and a dot for each commit, with
//! the branches and tags named where they are. Enter goes into a commit's
//! files; R rebases the branch the folder is on onto the commit or branch
//! chosen; I plans an interactive rebase of the commits after it.

use gpui::{
    App, Bounds, ClickEvent, Context, EventEmitter, FocusHandle, Focusable, KeyDownEvent, PathBuilder, Pixels, ScrollStrategy, SharedString,
    UniformListScrollHandle, Window, canvas, div, fill, point, prelude::*, px, size, uniform_list,
};

use crate::git::{self, GraphCommit, Label, Logged};
use crate::graph::{self, Row};
use crate::theme::{Role, rgb};

const BACKGROUND: Role = Role::Background;
const BORDER: Role = Role::Border;
const TEXT: Role = Role::Text;
const DIM: Role = Role::Dim;
const HOVER: Role = Role::Hover;
const SELECTED: Role = Role::Selected;
const ACCENT: Role = Role::Accent;
const ERROR: Role = Role::Error;

/// The colours of the lanes, in turn from the left.
const LANES: [Role; 8] = [
    Role::Accent,
    Role::TokenString,
    Role::TokenKeyword,
    Role::TokenFunction,
    Role::TokenType,
    Role::TokenConstant,
    Role::Warning,
    Role::Modified,
];

const ROW_HEIGHT: f32 = 24.;
const LANE_WIDTH: f32 = 14.;
/// How many rows Page Up and Page Down move.
const PAGE: usize = 20;

pub enum GraphEvent {
    /// Enter or a double click: the files the commit changed.
    Open(Logged),
    /// R: the branch the folder is on is to be rebased onto this, a
    /// branch's name or a commit's id.
    Rebase(String),
    /// I: the commits after this one, by id, are to be tidied in an
    /// interactive rebase.
    Plan(String),
    /// Escape, or the link that closes it.
    Closed,
}

pub struct GraphView {
    focus: FocusHandle,
    commits: Vec<GraphCommit>,
    rows: Vec<Row>,
    /// How many lanes the widest row has.
    lanes: usize,
    selected: usize,
    scroll: UniformListScrollHandle,
    /// When it was made, in seconds since 1970, to say how long ago each
    /// commit was.
    now: u64,
    /// What came of the last thing asked for, until the next key: what it
    /// says, and whether it went wrong.
    note: Option<(SharedString, bool)>,
}

impl EventEmitter<GraphEvent> for GraphView {}

impl Focusable for GraphView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl GraphView {
    pub fn new(commits: Vec<GraphCommit>, cx: &mut Context<Self>) -> Self {
        let rows = graph::layout(commits.iter().map(|commit| (commit.logged.id.as_str(), commit.parents.as_slice())));
        let lanes = rows.iter().map(Row::width).max().unwrap_or(1);
        // The folder's own commit is where to start.
        let selected = commits.iter().position(|commit| commit.labels.iter().any(|label| matches!(label, Label::Current(_) | Label::Detached))).unwrap_or(0);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |now| now.as_secs());
        let scroll = UniformListScrollHandle::new();
        scroll.scroll_to_item(selected, ScrollStrategy::Center);
        Self { focus: cx.focus_handle(), commits, rows, lanes, selected, scroll, now, note: None }
    }

    /// The rows as text, for tests: the lanes as characters (● the dot, │ a
    /// line passing by), the names, the subject.
    #[cfg(test)]
    pub fn lines(&self) -> Vec<String> {
        self.commits
            .iter()
            .zip(&self.rows)
            .enumerate()
            .map(|(index, (commit, row))| {
                let lanes: String = (0..row.width())
                    .map(|lane| match lane {
                        lane if lane == row.lane => '●',
                        lane if row.through.contains(&lane) => '│',
                        _ => ' ',
                    })
                    .collect();
                let names: Vec<String> = commit.labels.iter().map(|label| format!("[{}]", label.name())).collect();
                let pointer = if index == self.selected { "›" } else { " " };
                [pointer.to_string(), lanes.trim_end().to_string(), names.join(" "), commit.logged.subject.clone()].iter().filter(|part| !part.is_empty()).cloned().collect::<Vec<_>>().join(" ")
            })
            .collect()
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.commits.is_empty() {
            return;
        }
        self.selected = index.min(self.commits.len() - 1);
        self.scroll.scroll_to_item(self.selected, ScrollStrategy::Top);
        self.note = None;
        cx.notify();
    }

    fn open(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(commit) = self.commits.get(index) {
            cx.emit(GraphEvent::Open(commit.logged.clone()));
        }
    }

    /// What the chosen commit is to be rebased onto: a branch at it, here
    /// or elsewhere, by name, or else the commit itself.
    fn rebase(&mut self, cx: &mut Context<Self>) {
        let Some(commit) = self.commits.get(self.selected) else {
            return;
        };
        if commit.labels.iter().any(|label| matches!(label, Label::Current(_))) {
            self.note = Some(("That is the branch the folder is on: choose the commit or branch to rebase it onto.".into(), true));
            cx.notify();
            return;
        }
        let branch = commit.labels.iter().find_map(|label| match label {
            Label::Branch(name) | Label::Remote(name) => Some(name.clone()),
            _ => None,
        });
        cx.emit(GraphEvent::Rebase(branch.unwrap_or_else(|| commit.logged.id.clone())));
    }

    /// Says what came of something, under the heading; in the colour of
    /// errors if it went wrong.
    pub fn set_note(&mut self, note: impl Into<SharedString>, error: bool, cx: &mut Context<Self>) {
        self.note = Some((note.into(), error));
        cx.notify();
    }

    /// What it says under the heading, for tests.
    #[cfg(test)]
    pub fn note(&self) -> Option<String> {
        self.note.as_ref().map(|(note, _)| note.to_string())
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if keystroke.modifiers.platform || keystroke.modifiers.control || keystroke.modifiers.alt {
            return;
        }
        let last = self.commits.len().saturating_sub(1);
        match keystroke.key.as_str() {
            "escape" => cx.emit(GraphEvent::Closed),
            "down" | "j" => self.select(self.selected + 1, cx),
            "up" | "k" => self.select(self.selected.saturating_sub(1), cx),
            "pagedown" => self.select(self.selected + PAGE, cx),
            "pageup" => self.select(self.selected.saturating_sub(PAGE), cx),
            "home" => self.select(0, cx),
            "end" => self.select(last, cx),
            "enter" => self.open(self.selected, cx),
            "r" => self.rebase(cx),
            "i" => {
                if let Some(commit) = self.commits.get(self.selected) {
                    cx.emit(GraphEvent::Plan(commit.logged.id.clone()));
                }
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    fn render_row(&self, index: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let commit = &self.commits[index];
        let row = self.rows[index].clone();
        let lanes = self.lanes;
        let head = commit.labels.iter().any(|label| matches!(label, Label::Current(_) | Label::Detached));
        let lines = canvas(|_, _, _| {}, move |bounds, _, window, _| paint_row(&row, head, bounds, window))
            .flex_none()
            .w(px(LANE_WIDTH * lanes as f32 + 6.))
            .h(px(ROW_HEIGHT));
        let labels = commit.labels.iter().map(|label| {
            let color = match label {
                Label::Current(_) => ACCENT,
                Label::Branch(_) => Role::TokenFunction,
                Label::Remote(_) => DIM,
                Label::Tag(_) => Role::TokenString,
                Label::Detached => Role::Warning,
            };
            div().flex_none().px_1().rounded_sm().border_1().border_color(rgb(color)).text_color(rgb(color)).text_size(px(11.)).child(label.name().to_string())
        });
        div()
            .id(index)
            .debug_selector(move || format!("commit-{index}"))
            .w_full()
            .h(px(ROW_HEIGHT))
            .flex()
            .items_center()
            .gap_2()
            .pr_3()
            .cursor_pointer()
            .when(index == self.selected, |row| row.bg(rgb(SELECTED)))
            .when(index != self.selected, |row| row.hover(|style| style.bg(rgb(HOVER))))
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                this.select(index, cx);
                if event.click_count() >= 2 {
                    this.open(index, cx);
                }
            }))
            .child(lines)
            .children(labels)
            .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_color(rgb(TEXT)).child(commit.logged.subject.clone()))
            .child(div().flex_none().text_color(rgb(DIM)).child(commit.logged.author.clone()))
            .child(div().flex_none().w(px(90.)).text_color(rgb(DIM)).child(git::ago(commit.logged.time, self.now)))
            .child(div().flex_none().text_color(rgb(DIM)).font_family("Menlo").child(commit.logged.short.clone()))
    }
}

/// The x of the middle of a lane.
fn lane_x(bounds: &Bounds<Pixels>, lane: usize) -> Pixels {
    bounds.origin.x + px(6. + LANE_WIDTH * lane as f32 + LANE_WIDTH / 2.)
}

/// Draws one row's lines and its commit's dot.
fn paint_row(row: &Row, head: bool, bounds: Bounds<Pixels>, window: &mut Window) {
    let (top, bottom) = (bounds.origin.y, bounds.origin.y + bounds.size.height);
    let middle = bounds.origin.y + bounds.size.height / 2.;
    let dot = point(lane_x(&bounds, row.lane), middle);
    let color = |lane: usize| rgb(LANES[lane % LANES.len()]);
    let mut stroke = |lane: usize, draw: &dyn Fn(&mut PathBuilder)| {
        let mut path = PathBuilder::stroke(px(1.5));
        draw(&mut path);
        if let Ok(path) = path.build() {
            window.paint_path(path, color(lane));
        }
    };
    for lane in &row.through {
        let x = lane_x(&bounds, *lane);
        stroke(*lane, &|path| {
            path.move_to(point(x, top));
            path.line_to(point(x, bottom));
        });
    }
    for lane in &row.into {
        let x = lane_x(&bounds, *lane);
        stroke(*lane, &|path| {
            path.move_to(point(x, top));
            path.curve_to(dot, point(x, middle));
        });
    }
    for lane in &row.out {
        let x = lane_x(&bounds, *lane);
        stroke(*lane, &|path| {
            path.move_to(dot);
            path.curve_to(point(x, bottom), point(x, middle));
        });
    }
    let radius = if head { 5. } else { 4. };
    window.paint_quad(fill(Bounds::centered_at(dot, size(px(radius * 2.), px(radius * 2.))), color(row.lane)).corner_radii(px(radius)));
    if head {
        // The folder's own commit: a dot with a hole.
        window.paint_quad(fill(Bounds::centered_at(dot, size(px(4.), px(4.))), rgb(BACKGROUND)).corner_radii(px(2.)));
    }
}

impl Render for GraphView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.commits.iter().flat_map(|commit| &commit.labels).find_map(|label| match label {
            Label::Current(name) => Some(name.clone()),
            _ => None,
        });
        let rebase = match current {
            Some(branch) => format!("R rebases {branch} onto it, I tidies the commits after it"),
            None => "R rebases onto it, I tidies the commits after it".to_string(),
        };
        div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(BACKGROUND))
            .text_color(rgb(TEXT))
            .text_size(px(13.))
            .child(
                div()
                    .h(px(32.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_4()
                    .px_3()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .child(div().flex_1().min_w_0().truncate().child(format!("Branch graph  ·  ↑↓ to move, Enter for the commit's files, {rebase}, Esc to close")))
                    .child(
                        div()
                            .id("graph-close")
                            .flex_none()
                            .cursor_pointer()
                            .text_color(rgb(ACCENT))
                            .hover(|style| style.text_color(rgb(TEXT)))
                            .child("Close")
                            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(GraphEvent::Closed))),
                    ),
            )
            .children(self.note.clone().map(|(note, error)| div().px_3().py_1().text_color(rgb(if error { ERROR } else { DIM })).child(note)))
            .child(
                uniform_list(
                    "graph-rows",
                    self.commits.len(),
                    cx.processor(|this, range: std::ops::Range<usize>, _, cx| range.map(|index| this.render_row(index, cx)).collect::<Vec<_>>()),
                )
                .track_scroll(self.scroll.clone())
                .flex_1(),
            )
    }
}
