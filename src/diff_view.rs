//! What has changed in a file since the last commit, side by side: the
//! committed text on the left, the text as it is now on the right, with the
//! lines that differ set against each other.
//!
//! It is something to read, not to edit in: a click on a line opens the
//! file there. Each stretch that differs has a tick, and the ones that are
//! unticked stay out of the next commit. A stretch can also be taken back
//! to what the left side has.
//!
//! The same view sets a file as it was before the assistant changed it
//! against the file as it is now, to go through what the assistant did:
//! each stretch is kept or undone.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use std::ops::Range;

use gpui::{
    App, ClickEvent, Context, EventEmitter, FocusHandle, Focusable, HighlightStyle, KeyDownEvent, ScrollStrategy, SharedString,
    StyledText, Task, UniformListScrollHandle, Window, div, prelude::*, px, uniform_list,
};

use crate::git;
use crate::syntax::{self, Language, Token};
use crate::theme::{Role, rgb, rgba};

const BACKGROUND: Role = Role::Background;
const PANEL: Role = Role::Panel;
const BORDER: Role = Role::Border;
const TEXT: Role = Role::Text;
const DIM: Role = Role::Dim;
const BRIGHT: Role = Role::Text;
const ACCENT: Role = Role::Accent;
const LINE_NUMBER: Role = Role::LineNumber;
const HOVER: Role = Role::Hover;
const REMOVED: Role = Role::DiffRemoved;
const ADDED: Role = Role::DiffAdded;

const ROW_HEIGHT: f32 = 18.;
/// The width of the column the ticks of the stretches stand in.
const TICK_WIDTH: f32 = 20.;
/// Past this size a text is shown without the colours of its language:
/// working them out would hold the comparison up.
const MAX_COLOURED_BYTES: usize = 1024 * 1024;

/// The coloured parts of a line, by where they fall in the line as a row
/// shows it.
pub type Colours = Vec<(Range<usize>, Token)>;

/// A line as a row shows it. Tabs have no width of their own there.
fn shown(line: &str) -> SharedString {
    SharedString::from(line.replace('\t', "    "))
}

/// For every line of `text`, the parts its language colours.
pub fn line_colours(language: &'static Language, text: &str) -> Vec<Colours> {
    let spans = syntax::highlight(language, text);
    let mut next = 0;
    let mut start = 0;
    let mut lines = Vec::new();
    for piece in text.split_inclusive('\n') {
        let line = piece.strip_suffix('\n').map_or(piece, |line| line.strip_suffix('\r').unwrap_or(line));
        let end = start + line.len();
        // Where a place in the line falls once its tabs are spaces.
        let place = |offset: usize| offset + 3 * line[..offset].matches('\t').count();
        let mut colours = Colours::new();
        while let Some((range, token)) = spans.get(next) {
            if range.start >= end {
                break;
            }
            let part = range.start.max(start) - start..range.end.min(end) - start;
            if part.start < part.end && line.is_char_boundary(part.start) && line.is_char_boundary(part.end) {
                colours.push((place(part.start)..place(part.end), *token));
            }
            // A comment or a string may go on in the lines that follow.
            if range.end > start + piece.len() {
                break;
            }
            next += 1;
        }
        lines.push(colours);
        start += piece.len();
    }
    lines
}
/// The width given to the numbers of the lines, on either side.
const NUMBER_WIDTH: f32 = 46.;

pub enum DiffEvent {
    /// Escape, or the link that closes it.
    Closed,
    /// The file is wanted, at this line counted from one.
    Open(PathBuf, usize),
    /// A stretch was ticked or unticked: this much of what has changed in
    /// the file is to go into the next commit.
    Chosen(PathBuf, git::Share),
    /// One stretch, or all of them, is to go back to what the left side
    /// has: this is the text the file then holds, and how many stretches
    /// that takes back.
    Reverted(PathBuf, String, usize),
    /// One stretch of what the assistant did, or all of them, is kept:
    /// this is the text to compare with from now on, and how many
    /// stretches were kept.
    Kept(String, usize),
    /// Another of the files the assistant changed is wanted: the next one,
    /// or the one before.
    OtherFile(bool),
}

/// What the text as it is now is set against.
pub enum Against {
    /// The file as the last commit has it.
    Commit,
    /// The file as it was before the assistant changed it, in a going
    /// through of what the assistant did: which of the files this is,
    /// counted from one, and of how many.
    Before { text: String, file: usize, of: usize },
    /// The file as it was before a commit of the history, which is set
    /// beside it as that commit has it: something to read, not change.
    InHistory { before: String, label: String },
}

/// A row of the comparison: a line of the committed text, the line of the
/// text as it is now that stands against it, or only one of the two. The
/// numbers of the lines are counted from one.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub old: Option<(usize, SharedString)>,
    pub new: Option<(usize, SharedString)>,
    pub changed: bool,
}

/// The rows that set `current` against `base`, and for each stretch that
/// differs the row it begins at.
pub fn rows(base: &str, current: &str) -> (Vec<Row>, Vec<usize>) {
    let old: Vec<&str> = base.lines().collect();
    let new: Vec<&str> = current.lines().collect();
    let mut rows = Vec::new();
    let mut changes = Vec::new();
    let (mut i, mut j) = (0, 0);
    let same = |rows: &mut Vec<Row>, i: &mut usize, j: &mut usize, until: usize| {
        while *i < until && *i < old.len() && *j < new.len() {
            rows.push(Row { old: Some((*i + 1, shown(old[*i]))), new: Some((*j + 1, shown(new[*j]))), changed: false });
            *i += 1;
            *j += 1;
        }
    };
    for hunk in git::hunks(base, current) {
        same(&mut rows, &mut i, &mut j, hunk.old.start);
        changes.push(rows.len());
        for step in 0..hunk.old.len().max(hunk.new.len()) {
            let old = hunk.old.clone().nth(step).map(|line| (line + 1, shown(old[line])));
            let new = hunk.new.clone().nth(step).map(|line| (line + 1, shown(new[line])));
            rows.push(Row { old, new, changed: true });
        }
        (i, j) = (hunk.old.end, hunk.new.end);
    }
    same(&mut rows, &mut i, &mut j, old.len());
    (rows, changes)
}

pub struct DiffView {
    path: PathBuf,
    /// The file as it is named to the user.
    name: SharedString,
    rows: Rc<Vec<Row>>,
    /// The colours of the lines of the committed text, and of the text as
    /// it is now; none for a language that is not known.
    colours: Rc<(Vec<Colours>, Vec<Colours>)>,
    /// The row each stretch that differs begins at.
    changes: Vec<usize>,
    /// What each stretch says, which is what a choice of it is kept by.
    hunks: Vec<git::HunkText>,
    /// The stretches that go into the next commit.
    ticked: Vec<bool>,
    /// How much was to go into the next commit when the file was opened
    /// here; `None` if that is not to be chosen here, as when what is
    /// compared is a text that has not been saved.
    share: Option<git::Share>,
    /// The two texts, once they are there.
    texts: Rc<(String, String)>,
    /// In a going through of what the assistant did: which file this is,
    /// and of how many.
    reviewing: Option<(usize, usize)>,
    /// In a commit of the history: which one.
    history: Option<SharedString>,
    /// The stretch to open on.
    start_at: usize,
    /// The stretch that was gone to last.
    at: Option<usize>,
    /// What there is to say in place of a comparison, or about it.
    note: Option<SharedString>,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    loading: Option<Task<()>>,
}

impl DiffView {
    /// Compares the file at `path` with what `against` says: the last
    /// commit, or a text it had before. `current` is its text as it is in
    /// an open tab, saved or not; without it the file is read, and a file
    /// that is gone counts as empty. With a `share` the stretches can be
    /// ticked, and start out ticked as it says. It opens on the stretch
    /// numbered `start_at`, or the last one if there are fewer.
    pub fn against(
        path: &Path,
        name: impl Into<SharedString>,
        against: Against,
        current: Option<String>,
        share: Option<git::Share>,
        start_at: usize,
        cx: &mut Context<Self>,
    ) -> Self {
        let file = path.to_path_buf();
        let (before, reviewing, history) = match against {
            Against::Commit => (None, None, None),
            Against::Before { text, file, of } => (Some(text), Some((file, of)), None),
            Against::InHistory { before, label } => (Some(before), None, Some(SharedString::from(label))),
        };
        let (is_review, is_history) = (reviewing.is_some(), history.is_some());
        let compared = cx.background_spawn(async move {
            let base = if is_review || is_history { before } else { git::head_text(&file) };
            let current = current.or_else(|| std::fs::read_to_string(&file).ok()).unwrap_or_default();
            let (rows, changes) = rows(base.as_deref().unwrap_or_default(), &current);
            let note = match &base {
                None => Some("Git has nothing to compare this file with: it is not in a repository, is ignored, or is not text."),
                Some(base) if *base == current && is_review => Some("Nothing of what the assistant did here is left to go through."),
                Some(base) if *base == current && is_history => Some("The commit did not change what the file holds."),
                Some(base) if *base == current => Some("The file is as the last commit has it."),
                // Past a certain size files are not compared line by line.
                Some(_) if changes.is_empty() => Some("The file has changed, but is too large to compare line by line."),
                Some(_) => None,
            };
            let colours = |text: &str| match Language::for_path(&file) {
                Some(language) if text.len() <= MAX_COLOURED_BYTES => line_colours(language, text),
                _ => Vec::new(),
            };
            let colours = (colours(base.as_deref().unwrap_or_default()), colours(&current));
            let hunks = git::hunk_texts(base.as_deref().unwrap_or_default(), &current);
            (rows, changes, note, colours, hunks, (base.unwrap_or_default(), current))
        });
        let loading = cx.spawn(async move |this, cx| {
            let (rows, changes, note, colours, hunks, texts) = compared.await;
            this.update(cx, |this, cx| {
                this.loading = None;
                this.texts = Rc::new(texts);
                let ticked = hunks.iter().map(|hunk| match &this.share {
                    Some(git::Share::None) => false,
                    Some(git::Share::AllBut(left_out)) => !left_out.contains(hunk),
                    Some(git::Share::All) | None => true,
                });
                this.ticked = ticked.collect();
                this.hunks = hunks;
                this.rows = Rc::new(rows);
                this.colours = Rc::new(colours);
                this.changes = changes;
                this.note = note.map(SharedString::from);
                // It opens on the first thing that changed, or where the
                // one before it left off.
                this.go_to_change(this.start_at.min(this.changes.len().saturating_sub(1)), cx);
                cx.notify();
            })
            .ok();
        });
        Self {
            path: path.to_path_buf(),
            name: name.into(),
            rows: Rc::default(),
            colours: Rc::default(),
            changes: Vec::new(),
            hunks: Vec::new(),
            ticked: Vec::new(),
            share,
            texts: Rc::default(),
            reviewing,
            history,
            start_at,
            at: None,
            note: Some("Comparing…".into()),
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
            loading: Some(loading),
        }
    }

    /// The file being compared.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether the comparison is there to read.
    #[cfg(test)]
    pub fn is_ready(&self) -> bool {
        self.loading.is_none()
    }

    /// What is shown, row by row, for tests to read: the committed line,
    /// then the line as it is now, with a mark between them where they
    /// differ.
    #[cfg(test)]
    pub fn lines(&self) -> Vec<String> {
        let side = |side: &Option<(usize, SharedString)>| side.as_ref().map_or(String::new(), |(number, text)| format!("{number} {text}"));
        let mut lines = vec![self.heading().to_string()];
        lines.extend(self.rows.iter().enumerate().map(|(index, row)| {
            // Where the stretches can be ticked, each begins with its tick.
            let tick = self.tick_at(index).map_or("", |change| if self.ticked[change] { "[x] " } else { "[ ] " });
            format!("{tick}{} {} {}", side(&row.old), if row.changed { "|" } else { "=" }, side(&row.new))
        }));
        lines
    }

    /// Whether it is of a going through of what the assistant did.
    pub fn is_review(&self) -> bool {
        self.reviewing.is_some()
    }

    /// The stretch the keys act on.
    pub fn at(&self) -> usize {
        self.at.unwrap_or(0)
    }

    fn heading(&self) -> SharedString {
        let whose = match (&self.reviewing, &self.history) {
            (Some(_), _) => "by the assistant".to_string(),
            (None, Some(commit)) => format!("in {commit}"),
            (None, None) => "since the last commit".to_string(),
        };
        let heading = match (&self.note, self.changes.len()) {
            (Some(note), _) => format!("{}  ·  {note}", self.name),
            (None, 1) => format!("{}  ·  1 change {whose}", self.name),
            (None, count) => format!("{}  ·  {count} changes {whose}", self.name),
        };
        let heading = match self.reviewing {
            Some((file, of)) if of > 1 => format!("{heading}  ·  file {file} of {of}"),
            _ => heading,
        };
        // Said only when it is not all of them.
        let ticked = self.ticked.iter().filter(|ticked| **ticked).count();
        match self.can_tick() && ticked < self.ticked.len() {
            true => format!("{heading}  ·  {ticked} of them to commit").into(),
            false => heading.into(),
        }
    }

    /// Whether the stretches have ticks to choose them by.
    fn can_tick(&self) -> bool {
        self.share.is_some() && !self.hunks.is_empty() && self.hunks.len() == self.changes.len()
    }

    /// The stretch a row is of, if it is one that differs.
    fn change_of(&self, row: usize) -> Option<usize> {
        self.rows.get(row).filter(|row| row.changed).and_then(|_| self.changes.partition_point(|start| *start <= row).checked_sub(1))
    }

    /// The stretch whose tick is drawn in a row: the one beginning there.
    fn tick_at(&self, row: usize) -> Option<usize> {
        self.change_of(row).filter(|change| self.can_tick() && self.changes[*change] == row)
    }

    /// How much of what has changed is ticked.
    fn chosen(&self) -> git::Share {
        let left_out: Vec<git::HunkText> = self.hunks.iter().zip(&self.ticked).filter(|(_, ticked)| !**ticked).map(|(hunk, _)| hunk.clone()).collect();
        match left_out.len() {
            0 => git::Share::All,
            all if all == self.hunks.len() => git::Share::None,
            _ => git::Share::AllBut(left_out),
        }
    }

    /// Ticks a stretch for the next commit, or leaves it out.
    fn toggle(&mut self, change: usize, cx: &mut Context<Self>) {
        if !self.can_tick() || change >= self.ticked.len() {
            return;
        }
        self.ticked[change] = !self.ticked[change];
        cx.emit(DiffEvent::Chosen(self.path.clone(), self.chosen()));
        cx.notify();
    }

    /// Whether the stretches can be taken back or kept one by one: not in
    /// a file too large to have been compared line by line.
    fn can_act(&self) -> bool {
        self.history.is_none() && !self.hunks.is_empty() && self.hunks.len() == self.changes.len()
    }

    /// Takes a stretch back to what the left side has, or with `None` all
    /// of them. Nothing is changed here: whoever shows the view is told
    /// what the file is to hold.
    fn revert(&mut self, change: Option<usize>, cx: &mut Context<Self>) {
        if !self.can_act() {
            return;
        }
        let (base, current) = &*self.texts;
        let (text, count) = match change {
            Some(change) => match self.hunks.get(change).map(|hunk| git::text_with(base, current, std::slice::from_ref(hunk))) {
                Some(Ok(text)) => (text, 1),
                _ => return,
            },
            None => (base.clone(), self.hunks.len()),
        };
        cx.emit(DiffEvent::Reverted(self.path.clone(), text, count));
    }

    /// Keeps a stretch of what the assistant did, or with `None` all of
    /// them: it is then part of what the file is compared with.
    fn keep(&mut self, change: Option<usize>, cx: &mut Context<Self>) {
        if self.reviewing.is_none() || !self.can_act() {
            return;
        }
        let (base, current) = &*self.texts;
        let (text, count) = match change {
            Some(change) if change < self.hunks.len() => {
                let others: Vec<git::HunkText> = self.hunks.iter().enumerate().filter(|(index, _)| *index != change).map(|(_, hunk)| hunk.clone()).collect();
                match git::text_with(base, current, &others) {
                    Ok(text) => (text, 1),
                    Err(_) => return,
                }
            }
            Some(_) => return,
            None => (current.clone(), self.hunks.len()),
        };
        cx.emit(DiffEvent::Kept(text, count));
    }

    /// Brings a stretch that differs into view.
    fn go_to_change(&mut self, change: usize, cx: &mut Context<Self>) {
        let Some(row) = self.changes.get(change) else {
            return;
        };
        self.at = Some(change);
        // A few lines above it are shown too, to say where it is.
        self.scroll.scroll_to_item(row.saturating_sub(3), ScrollStrategy::Top);
        cx.notify();
    }

    fn next_change(&mut self, cx: &mut Context<Self>) {
        let next = self.at.map_or(0, |at| (at + 1).min(self.changes.len().saturating_sub(1)));
        self.go_to_change(next, cx);
    }

    fn previous_change(&mut self, cx: &mut Context<Self>) {
        self.go_to_change(self.at.map_or(0, |at| at.saturating_sub(1)), cx);
    }

    /// Asks for the file, at the line a row is about: the line as it is
    /// now, or, of a row for a line that is gone, the nearest one after.
    fn open_at(&mut self, row: usize, cx: &mut Context<Self>) {
        let line = self.rows[row.min(self.rows.len().saturating_sub(1))..].iter().find_map(|row| row.new.as_ref()).map_or(1, |(line, _)| *line);
        cx.emit(DiffEvent::Open(self.path.clone(), line));
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if keystroke.modifiers.platform || keystroke.modifiers.control || keystroke.modifiers.alt {
            return;
        }
        let (all, reviewing) = (keystroke.modifiers.shift, self.reviewing.is_some());
        match keystroke.key.as_str() {
            "escape" => cx.emit(DiffEvent::Closed),
            // With Shift, every stretch of the file.
            "u" => self.revert((!all).then_some(self.at()), cx),
            "y" if reviewing => self.keep((!all).then_some(self.at()), cx),
            "]" if reviewing => cx.emit(DiffEvent::OtherFile(true)),
            "[" if reviewing => cx.emit(DiffEvent::OtherFile(false)),
            "n" | "down" | "j" => self.next_change(cx),
            "p" | "up" | "k" => self.previous_change(cx),
            "space" => self.toggle(self.at.unwrap_or(0), cx),
            "enter" => {
                let row = self.at.and_then(|at| self.changes.get(at)).copied().unwrap_or(0);
                self.open_at(row, cx);
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    fn render_row(&self, index: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let row = &self.rows[index];
        let side = |side: &Option<(usize, SharedString)>, colours: &[Colours], tint: Role| {
            let (number, text) = side.clone().map_or((String::new(), SharedString::default()), |(number, text)| (number.to_string(), text));
            // The line in the colours of its language, where they are known.
            let coloured = side.as_ref().and_then(|(number, _)| colours.get(number - 1)).map(Vec::as_slice).unwrap_or_default();
            let highlights = coloured.iter().filter(|(range, _)| range.end <= text.len() && text.is_char_boundary(range.start) && text.is_char_boundary(range.end));
            let highlights: Vec<(Range<usize>, HighlightStyle)> =
                highlights.map(|(range, token)| (range.clone(), HighlightStyle { color: token.color().map(|color| rgb(color).into()), ..Default::default() })).collect();
            let text = StyledText::new(text).with_highlights(highlights);
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .items_center()
                .overflow_hidden()
                // A changed line is tinted; where the other side has a
                // line and this one has none, the gap is shaded.
                .when(row.changed && side.is_some(), |this| this.bg(rgba(tint)))
                .when(row.changed && side.is_none(), |this| this.bg(rgb(PANEL)))
                .child(div().flex_none().w(px(NUMBER_WIDTH)).pr_2().flex().justify_end().text_color(rgb(LINE_NUMBER)).child(number))
                .child(div().flex_1().min_w_0().whitespace_nowrap().overflow_hidden().child(text))
        };
        // The tick of a stretch stands where it begins; a stretch that is
        // left out of the commit is drawn faint.
        let tick = self.tick_at(index);
        let left_out = self.can_tick() && self.change_of(index).is_some_and(|change| !self.ticked[change]);
        let ticks = self.can_tick().then(|| {
            div().flex_none().w(px(TICK_WIDTH)).h_full().flex().items_center().justify_center().children(tick.map(|change| {
                let ticked = self.ticked[change];
                div()
                    .id(("hunk", change))
                    .debug_selector(move || format!("hunk-{change}"))
                    .size(px(11.))
                    .rounded_sm()
                    .border_1()
                    .border_color(rgb(if ticked { ACCENT } else { DIM }))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(8.))
                    .text_color(rgb(ACCENT))
                    .children(ticked.then_some("✓"))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.toggle(change, cx);
                    }))
            }))
        });
        div()
            .id(index)
            .w_full()
            .h(px(ROW_HEIGHT))
            .flex()
            .cursor_pointer()
            .hover(|style| style.bg(rgb(HOVER)))
            .when(left_out, |row| row.opacity(0.45))
            .children(ticks)
            .child(side(&row.old, &self.colours.0, REMOVED))
            .child(div().flex_none().w(px(1.)).h_full().bg(rgb(BORDER)))
            .child(side(&row.new, &self.colours.1, ADDED))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.open_at(index, cx)))
    }
}

impl EventEmitter<DiffEvent> for DiffView {}

impl Focusable for DiffView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for DiffView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let heading = self.heading();
        let several = self.changes.len() > 1;
        let reviewing = self.reviewing.is_some();
        let (can_act, other_files) = (self.can_act(), self.reviewing.is_some_and(|(_, of)| of > 1));
        let link = |id: &'static str, label: &'static str| {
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
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(BACKGROUND))
            .text_color(rgb(TEXT))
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
                    .bg(rgb(PANEL))
                    .text_size(px(12.))
                    .child(div().flex_1().min_w_0().truncate().text_color(rgb(DIM)).child(heading))
                    .when(several, |this| {
                        this.child(link("diff-previous", "Previous").on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.previous_change(cx))))
                            .child(link("diff-next", "Next").on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.next_change(cx))))
                    })
                    .when(reviewing && can_act, |this| {
                        this.child(link("diff-keep", "Keep (y)").on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.keep(Some(this.at()), cx))))
                            .child(link("diff-undo", "Undo (u)").on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.revert(Some(this.at()), cx))))
                            .child(link("diff-keep-all", "Keep all").on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.keep(None, cx))))
                            .child(link("diff-undo-all", "Undo all").on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.revert(None, cx))))
                    })
                    .when(!reviewing && can_act, |this| {
                        this.child(link("diff-revert", "Revert change (u)").on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.revert(Some(this.at()), cx))))
                    })
                    .when(other_files, |this| {
                        this.child(link("diff-next-file", "Next file (])").on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(DiffEvent::OtherFile(true)))))
                    })
                    .child(link("diff-open", "Open file").on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        let row = this.at.and_then(|at| this.changes.get(at)).copied().unwrap_or(0);
                        this.open_at(row, cx);
                    })))
                    .child(link("diff-close", "Close").on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(DiffEvent::Closed)))),
            )
            .child(
                div()
                    .h(px(20.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .text_size(px(11.))
                    .text_color(rgb(DIM))
                    .when(self.can_tick(), |this| this.pl(px(TICK_WIDTH)))
                    .child(div().flex_1().pl(px(NUMBER_WIDTH)).child(match (reviewing, self.history.is_some()) {
                        (true, _) => "BEFORE THE ASSISTANT",
                        (false, true) => "BEFORE THE COMMIT",
                        (false, false) => "AT THE LAST COMMIT",
                    }))
                    .child(div().flex_1().pl(px(NUMBER_WIDTH)).child(if self.history.is_some() { "AFTER IT" } else { "NOW" })),
            )
            .child(
                uniform_list(
                    "diff-rows",
                    self.rows.len(),
                    cx.processor(|this, range: std::ops::Range<usize>, _, cx| range.map(|index| this.render_row(index, cx)).collect::<Vec<_>>()),
                )
                .track_scroll(self.scroll.clone())
                .flex_1()
                .font_family("Menlo")
                .text_size(px(12.)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lines_that_differ_are_set_against_each_other() {
        let side = |side: &Option<(usize, SharedString)>| side.as_ref().map_or("-".to_string(), |(number, text)| format!("{number}:{text}"));
        let told = |base: &str, current: &str| {
            let (rows, changes) = rows(base, current);
            let rows: Vec<String> = rows.iter().map(|row| format!("{} {} {}", side(&row.old), if row.changed { "|" } else { "=" }, side(&row.new))).collect();
            (rows, changes)
        };
        // Two lines became three, and one further down is gone.
        let (rows_told, changes) = told("a\nb\nc\nd\ne\nf\n", "a\nx\ny\nz\nd\nf\n");
        assert_eq!(rows_told, ["1:a = 1:a", "2:b | 2:x", "3:c | 3:y", "- | 4:z", "4:d = 5:d", "5:e | -", "6:f = 6:f"]);
        assert_eq!(changes, [1, 5]);
        // A file that is new has nothing on the left, one that is gone
        // nothing on the right, and one that has not changed no marks.
        assert_eq!(told("", "one\n\ttwo\n"), (vec!["- | 1:one".to_string(), "- | 2:    two".to_string()], vec![0]));
        assert_eq!(told("one\n", ""), (vec!["1:one | -".to_string()], vec![0]));
        assert_eq!(told("one\ntwo\n", "one\ntwo\n"), (vec!["1:one = 1:one".to_string(), "2:two = 2:two".to_string()], vec![]));
        assert_eq!(told("", ""), (vec![], vec![]));
        // Lines added at the end follow what stayed.
        assert_eq!(told("one\n", "one\ntwo\n").0, ["1:one = 1:one", "- | 2:two"]);
    }

    #[test]
    fn lines_are_coloured_as_their_language_has_them() {
        let rust = Language::for_name("rust").unwrap();
        let text = "fn a() {\r\n\tlet x = \"s\"; /* one\n\ttwo */ a();\n}\n";
        let lines = line_colours(rust, text);
        assert_eq!(lines.len(), 4);
        // The parts are found in the line as it is shown, tabs as spaces.
        let parts = |line: usize, token: Token| {
            let row = shown(text.lines().nth(line).unwrap());
            let of_token = lines[line].iter().filter(|(_, found)| *found == token);
            of_token.map(|(range, _)| row[range.clone()].to_string()).collect::<Vec<_>>()
        };
        assert_eq!(parts(0, Token::Keyword), ["fn"]);
        assert_eq!(parts(1, Token::Keyword), ["let"]);
        assert_eq!(parts(1, Token::String), ["\"s\""]);
        // A comment that runs over the end of a line is one in both.
        assert_eq!(parts(1, Token::Comment), ["/* one"]);
        assert_eq!(parts(2, Token::Comment), ["    two */"]);
        assert!(!parts(2, Token::Function).is_empty());
        assert_eq!(line_colours(rust, ""), Vec::<Colours>::new());
    }
}
