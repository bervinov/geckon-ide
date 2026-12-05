//! The pop-up for jumping somewhere: to a file by a few letters of its name
//! (Cmd-P), or to a line by its number (Ctrl-G).

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, MouseButton,
    ScrollStrategy, SharedString, Task, UniformListScrollHandle, Window, div, prelude::*, px, uniform_list,
};
use rayon::prelude::*;
use crate::theme::{Role, rgb};

use crate::editor::{Editor, EditorEvent};

const BACKGROUND: Role = Role::Popup;
const BORDER: Role = Role::PopupBorder;
const INPUT: Role = Role::Input;
const TEXT: Role = Role::Text;
const DIM: Role = Role::Dim;
const SELECTED: Role = Role::Selected;

const WIDTH: f32 = 560.;
const ROW_HEIGHT: f32 = 26.;
const MAX_VISIBLE_ROWS: usize = 12;
/// More matches than this are never shown: nobody scrolls that far, they type
/// another letter.
const MAX_MATCHES: usize = 100;

pub enum PickerEvent {
    /// Escape, or a click outside.
    Dismissed,
    /// A file was chosen; the path is relative to the open folder.
    OpenFile(PathBuf),
    /// A one-based line and column were entered.
    GoTo { line: usize, column: usize },
    /// A name was entered.
    Named(String),
    /// One of the choices on offer was taken; this is its place in the list.
    Chosen(usize),
    /// The text typed over a list that is looked up as it is typed.
    Asked(String),
    /// The choice the keys are on changed, to this one: for a list whose
    /// choices are shown as they are gone through, such as the themes.
    Highlighted(usize),
}

enum Kind {
    Files {
        files: Arc<Vec<PathBuf>>,
        /// Indices into `files` of the matches, best first.
        matches: Vec<usize>,
        /// Everything the matches on show were found with, for the next
        /// query to start from.
        found: Arc<FileMatches>,
        /// The matching for the query typed last, while it runs. Matching
        /// is done off the main thread, so that typing never waits for it.
        matching: Option<Task<()>>,
    },
    Line {
        line_count: usize,
    },
    /// A list of things to pick one of.
    Choices {
        items: Vec<String>,
        /// What is shown dimly at the end of each item's row, such as the
        /// keys for a command; empty when the rows have nothing of the kind.
        details: Vec<String>,
        /// Indices into `items` of those that fit the query, best first.
        matches: Vec<usize>,
        /// The list comes from whoever shows the picker, anew for each query,
        /// instead of being narrowed here.
        looked_up: bool,
    },
    Name {
        /// The name as it is now, if this is a renaming.
        current: String,
        /// What the name is for, shown under the field.
        hint: String,
        /// Whether no text at all is an answer.
        may_be_empty: bool,
    },
}

pub struct Picker {
    kind: Kind,
    input: Entity<Editor>,
    /// The text the matches were computed for.
    query: String,
    selected: usize,
    scroll: UniformListScrollHandle,
}

impl Picker {
    /// A picker over `files`, which are paths relative to the open folder.
    pub fn files(files: Arc<Vec<PathBuf>>, cx: &mut Context<Self>) -> Self {
        let found = FileMatches::find(&files, "", None);
        let kind = Kind::Files {
            files,
            matches: found.best.clone(),
            found: Arc::new(found),
            matching: None,
        };
        Self::new(kind, "Go to file…", cx)
    }

    pub fn line(line_count: usize, cx: &mut Context<Self>) -> Self {
        Self::new(Kind::Line { line_count }, "Line, or line:column", cx)
    }

    /// A list to choose from, narrowed by typing.
    pub fn choices(items: Vec<String>, placeholder: &'static str, cx: &mut Context<Self>) -> Self {
        Self::detailed_choices(items, Vec::new(), placeholder, cx)
    }

    /// A list to choose from in which every item has something more said of
    /// it at the end of its row. Only the items are matched against what is
    /// typed.
    pub fn detailed_choices(
        items: Vec<String>,
        details: Vec<String>,
        placeholder: &'static str,
        cx: &mut Context<Self>,
    ) -> Self {
        let matches = match_items(&items, "");
        let kind = Kind::Choices {
            items,
            details,
            matches,
            looked_up: false,
        };
        Self::new(kind, placeholder, cx)
    }

    /// A list that is looked up as the query is typed: every change of the
    /// query is reported, and the answer is given with [`Self::set_choices`].
    pub fn lookup(placeholder: &'static str, cx: &mut Context<Self>) -> Self {
        let kind = Kind::Choices {
            items: Vec::new(),
            details: Vec::new(),
            matches: Vec::new(),
            looked_up: true,
        };
        Self::new(kind, placeholder, cx)
    }

    /// Puts the keys on the choice at `index` of the items, if it is listed.
    pub fn highlight(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Kind::Choices { matches, .. } = &self.kind
            && let Some(row) = matches.iter().position(|item| *item == index)
        {
            self.selected = row;
            self.scroll.scroll_to_item(row, ScrollStrategy::Center);
            cx.notify();
        }
    }

    /// Says which choice the keys are on now.
    fn tell_highlighted(&self, cx: &mut Context<Self>) {
        if let Kind::Choices { matches, looked_up: false, .. } = &self.kind
            && let Some(index) = matches.get(self.selected)
        {
            cx.emit(PickerEvent::Highlighted(*index));
        }
    }

    /// Replaces the list of a picker made with [`Self::lookup`].
    pub fn set_choices(&mut self, found: Vec<String>, cx: &mut Context<Self>) {
        if let Kind::Choices { items, matches, .. } = &mut self.kind {
            *matches = (0..found.len()).collect();
            *items = found;
            self.selected = 0;
            self.scroll.scroll_to_item(0, ScrollStrategy::Top);
            cx.notify();
        }
    }

    /// A field for a name. It starts out holding `current`, which is empty
    /// for something new; `hint` says what is being named.
    pub fn name(current: &str, hint: impl Into<String>, cx: &mut Context<Self>) -> Self {
        let kind = Kind::Name {
            current: current.to_string(),
            hint: hint.into(),
            may_be_empty: false,
        };
        let picker = Self::new(kind, "Name", cx);
        picker.input.update(cx, |input, cx| input.set_text(current, cx));
        picker
    }

    /// A field for a line of text that starts out holding `current`.
    /// Unlike a name, it may be emptied, which is an answer too.
    pub fn text(current: &str, hint: impl Into<String>, cx: &mut Context<Self>) -> Self {
        let kind = Kind::Name {
            current: current.to_string(),
            hint: hint.into(),
            may_be_empty: true,
        };
        let picker = Self::new(kind, "Leave empty for none", cx);
        picker.input.update(cx, |input, cx| input.set_text(current, cx));
        picker
    }

    fn new(kind: Kind, placeholder: &'static str, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| Editor::line(placeholder, cx));
        cx.subscribe(&input, |this, _, event, cx| match event {
            EditorEvent::Submitted | EditorEvent::SubmittedBack => this.confirm(cx),
            EditorEvent::Escaped => cx.emit(PickerEvent::Dismissed),
            EditorEvent::Previous => this.select(-1, cx),
            EditorEvent::Next => this.select(1, cx),
            _ => {}
        })
        .detach();
        cx.observe(&input, |this, input, cx| {
            let query = input.read(cx).text();
            if query != this.query {
                this.set_query(query, cx);
            }
        })
        .detach();
        Self {
            kind,
            input,
            query: String::new(),
            selected: 0,
            scroll: UniformListScrollHandle::new(),
        }
    }

    fn set_query(&mut self, query: String, cx: &mut Context<Self>) {
        match &mut self.kind {
            Kind::Files { files, found, matching, .. } => {
                let (files, previous, wanted) = (files.clone(), found.clone(), query.clone());
                let work = cx.background_spawn(async move { FileMatches::find(&files, &wanted, Some(&previous)) });
                // Replacing the task drops the one for the query before, so
                // its answer, if it comes later, is never shown.
                *matching = Some(cx.spawn(async move |this, cx| {
                    let found = work.await;
                    this.update(cx, |this, cx| this.show_file_matches(found, cx)).ok();
                }));
            }
            Kind::Choices { looked_up: true, .. } => cx.emit(PickerEvent::Asked(query.clone())),
            Kind::Choices { items, matches, .. } => *matches = match_items(items, &query),
            Kind::Line { .. } | Kind::Name { .. } => {}
        }
        self.query = query;
        self.selected = 0;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.tell_highlighted(cx);
        cx.notify();
    }

    /// Puts the matches for the query typed last on show.
    fn show_file_matches(&mut self, fresh: FileMatches, cx: &mut Context<Self>) {
        let Kind::Files { matches, found, matching, .. } = &mut self.kind else {
            return;
        };
        *matches = fresh.best.clone();
        *found = Arc::new(fresh);
        *matching = None;
        self.selected = 0;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    fn select(&mut self, step: isize, cx: &mut Context<Self>) {
        let (Kind::Files { matches, .. } | Kind::Choices { matches, .. }) = &self.kind else {
            return;
        };
        if matches.is_empty() {
            return;
        }
        let count = matches.len() as isize;
        self.selected = (self.selected as isize + step).rem_euclid(count) as usize;
        self.scroll.scroll_to_item(self.selected, ScrollStrategy::Top);
        self.tell_highlighted(cx);
        cx.notify();
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        // Enter pressed before the matches for the last key came is meant
        // for what was typed, not for the list still on show: they are
        // found here and now, which is what a quick typist is waiting for.
        if let Kind::Files { files, found, matching: Some(_), .. } = &self.kind {
            let fresh = FileMatches::find(files, &self.query, Some(found));
            self.show_file_matches(fresh, cx);
        }
        match &self.kind {
            Kind::Files { files, matches, .. } => {
                if let Some(index) = matches.get(self.selected) {
                    cx.emit(PickerEvent::OpenFile(files[*index].clone()));
                }
            }
            Kind::Line { .. } => match parse_position(&self.query) {
                Some((line, column)) => cx.emit(PickerEvent::GoTo { line, column }),
                None => cx.emit(PickerEvent::Dismissed),
            },
            Kind::Choices { matches, .. } => {
                if let Some(index) = matches.get(self.selected) {
                    cx.emit(PickerEvent::Chosen(*index));
                }
            }
            Kind::Name { current, may_be_empty, .. } => {
                let name = self.input.read(cx).text().trim().to_string();
                if (name.is_empty() && !*may_be_empty) || name == *current {
                    cx.emit(PickerEvent::Dismissed);
                } else {
                    cx.emit(PickerEvent::Named(name));
                }
            }
        }
    }

    fn render_choice(&self, row: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let Kind::Choices { items, details, matches, .. } = &self.kind else {
            return div().id(row);
        };
        let detail = details.get(matches[row]).filter(|detail| !detail.is_empty()).cloned();
        div()
            .id(row)
            .w_full()
            .h(px(ROW_HEIGHT))
            .flex()
            .items_center()
            .px_3()
            .cursor_pointer()
            .when(row == self.selected, |this| this.bg(rgb(SELECTED)))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.selected = row;
                this.confirm(cx);
            }))
            .child(div().flex_1().truncate().child(items[matches[row]].clone()))
            .children(detail.map(|detail| div().flex_none().pl_3().text_color(rgb(DIM)).child(detail)))
    }

    fn render_file(&self, row: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let Kind::Files { files, matches, .. } = &self.kind else {
            return div().id(row);
        };
        let path = &files[matches[row]];
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let folder = path
            .parent()
            .map(|parent| parent.display().to_string())
            .unwrap_or_default();
        div()
            .id(row)
            .w_full()
            .h(px(ROW_HEIGHT))
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .cursor_pointer()
            .when(row == self.selected, |this| this.bg(rgb(SELECTED)))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.selected = row;
                this.confirm(cx);
            }))
            .child(div().flex_none().child(name))
            .child(div().truncate().text_color(rgb(DIM)).child(folder))
    }
}

impl EventEmitter<PickerEvent> for Picker {}

impl Focusable for Picker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.focus_handle(cx)
    }
}

/// "12" or "12:5" as a one-based line and column.
fn parse_position(text: &str) -> Option<(usize, usize)> {
    let mut parts = text.trim().splitn(2, [':', ',', ' ']);
    let line = parts.next()?.trim().parse().ok()?;
    let column = match parts.next() {
        Some(column) => column.trim().parse().ok()?,
        None => 1,
    };
    Some((line, column))
}

/// The files that match `query`, best first, as indices into `files`. With
/// no query the files come as they are listed.
pub(crate) fn match_files(files: &[PathBuf], query: &str) -> Vec<usize> {
    FileMatches::find(files, query, None).best
}

/// Below this many files to look at, matching stays on one thread: handing
/// the work out costs more than it saves.
const FILES_FOR_ONE_THREAD: usize = 4_096;

/// What one query matched in a list of files: the best of them, to be
/// shown, and every one of them, which is all the next query has to look at
/// when it only adds letters to this one.
pub(crate) struct FileMatches {
    /// The query as it is matched: lowercase, without blanks.
    query: Vec<char>,
    /// Indices into the files of the best matches, best first.
    pub best: Vec<usize>,
    /// Indices of every file that matched, in the listed order; `None` when
    /// every file did, as for an empty query.
    all: Option<Vec<usize>>,
}

impl FileMatches {
    /// Matches `query` against `files`. When `previous` is what an earlier
    /// query matched in the same files, and every letter of that query is in
    /// this one in the same order, only the files it matched can match this
    /// one, and only they are looked at. The answer is the same either way.
    pub(crate) fn find(files: &[PathBuf], query: &str, previous: Option<&FileMatches>) -> Self {
        let query: Vec<char> = query
            .chars()
            .filter(|ch| !ch.is_whitespace())
            .flat_map(char::to_lowercase)
            .collect();
        if query.is_empty() {
            let best = (0..files.len().min(MAX_MATCHES)).collect();
            return Self { query, best, all: None };
        }
        let narrowed = previous
            .filter(|previous| is_subsequence(&previous.query, &query))
            .and_then(|previous| previous.all.as_deref());
        let ascii: Option<Vec<u8>> = query.iter().map(|ch| ch.is_ascii().then_some(*ch as u8)).collect();
        let score_one = |scratch: &mut Scratch, index: usize| {
            let path = files[index].as_os_str().as_encoded_bytes();
            let score = match &ascii {
                Some(query) if path.is_ascii() => score_ascii(query, path, scratch),
                // A path that is not all ASCII cannot hold an ASCII query's
                // letters in a way the bytes alone would show, so it is read
                // as the characters it is made of.
                _ => score(&query, &files[index].to_string_lossy()),
            };
            score.map(|score| (score, index))
        };
        let scored: Vec<(i32, usize)> = match narrowed {
            Some(candidates) if candidates.len() < FILES_FOR_ONE_THREAD => {
                let mut scratch = Scratch::default();
                candidates.iter().filter_map(|index| score_one(&mut scratch, *index)).collect()
            }
            Some(candidates) => candidates
                .par_iter()
                .with_min_len(FILES_FOR_ONE_THREAD / 4)
                .map_init(Scratch::default, |scratch, index| score_one(scratch, *index))
                .flatten_iter()
                .collect(),
            None if files.len() < FILES_FOR_ONE_THREAD => {
                let mut scratch = Scratch::default();
                (0..files.len()).filter_map(|index| score_one(&mut scratch, index)).collect()
            }
            None => (0..files.len())
                .into_par_iter()
                .with_min_len(FILES_FOR_ONE_THREAD / 4)
                .map_init(Scratch::default, score_one)
                .flatten_iter()
                .collect(),
        };
        let all = scored.iter().map(|(_, index)| *index).collect();
        // Best score first; among equals the shorter path, then the listed
        // order. Only the few that are shown need to be put in order: the
        // rest are set aside first, which is much less work than sorting
        // all of them when most files match.
        let mut ranked: Vec<(std::cmp::Reverse<i32>, usize, usize)> = scored
            .into_iter()
            .map(|(score, index)| (std::cmp::Reverse(score), files[index].as_os_str().len(), index))
            .collect();
        if ranked.len() > MAX_MATCHES {
            ranked.select_nth_unstable(MAX_MATCHES - 1);
            ranked.truncate(MAX_MATCHES);
        }
        ranked.sort_unstable();
        let best = ranked.into_iter().map(|(_, _, index)| index).collect();
        Self { query, best, all: Some(all) }
    }
}

/// Whether the letters of `part` all appear in `whole` in the same order.
fn is_subsequence(part: &[char], whole: &[char]) -> bool {
    let mut whole = whole.iter();
    part.iter().all(|wanted| whole.any(|ch| ch == wanted))
}

/// The rows of scores [`score_ascii`] works in, kept from one path to the
/// next so that matching a hundred thousand of them allocates nothing.
#[derive(Default)]
struct Scratch {
    best: Vec<i32>,
    next: Vec<i32>,
}

/// [`score`] for a path and a query that are both ASCII, read as bytes. It
/// gives the same scores, without decoding characters or allocating.
fn score_ascii(query: &[u8], text: &[u8], scratch: &mut Scratch) -> Option<i32> {
    const START_OF_WORD: i32 = 8;
    const IN_FILE_NAME: i32 = 3;
    const CONSECUTIVE: i32 = 6;
    const GAP: i32 = 1;
    const NONE: i32 = i32::MIN / 2;

    // A quick refusal for the many files that cannot match at all.
    let mut wanted = query.iter();
    let mut next = wanted.next();
    for byte in text {
        if Some(&byte.to_ascii_lowercase()) == next {
            next = wanted.next();
            if next.is_none() {
                break;
            }
        }
    }
    if next.is_some() {
        return None;
    }

    let name_start = text.iter().rposition(|byte| *byte == b'/').map_or(0, |slash| slash + 1);
    let letter = |index: usize| {
        let starts_word = index == 0
            || !text[index - 1].is_ascii_alphanumeric()
            || (text[index].is_ascii_uppercase() && text[index - 1].is_ascii_lowercase());
        1 + if starts_word { START_OF_WORD } else { 0 } + if index >= name_start { IN_FILE_NAME } else { 0 }
    };

    // best[j] is the best score with the latest query letter placed at j.
    let Scratch { best, next } = scratch;
    best.clear();
    best.extend(text.iter().enumerate().map(|(index, byte)| {
        if byte.to_ascii_lowercase() == query[0] { letter(index) } else { NONE }
    }));
    for wanted in &query[1..] {
        next.clear();
        next.resize(text.len(), NONE);
        // The best score so far of the letters before, less what the gap costs.
        let mut reachable = NONE;
        for index in 1..text.len() {
            reachable = (reachable - GAP).max(best[index - 1]);
            if text[index].to_ascii_lowercase() == *wanted && reachable > NONE / 2 {
                let adjacent = best[index - 1] + CONSECUTIVE;
                next[index] = letter(index) + reachable.max(adjacent);
            }
        }
        std::mem::swap(best, next);
    }
    best.iter().copied().max().filter(|score| *score > NONE / 2)
}

/// The items that match `query`, best first, as indices into `items`. With
/// no query they come in the order given, which is theirs to mean something.
fn match_items(items: &[String], query: &str) -> Vec<usize> {
    let query: Vec<char> = query
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect();
    if query.is_empty() {
        return (0..items.len()).collect();
    }
    let mut scored: Vec<(i32, usize)> = items
        .iter()
        .enumerate()
        .filter_map(|(index, item)| Some((score(&query, item)?, index)))
        .collect();
    scored.sort_by_key(|(score, index)| (std::cmp::Reverse(*score), *index));
    scored.into_iter().map(|(_, index)| index).collect()
}

/// How well `path` matches the lowercase `query`, or `None` if the letters of
/// the query do not all appear in the path in order. Letters score more when
/// they follow each other, start a word, or sit in the file name.
fn score(query: &[char], text: &str) -> Option<i32> {
    const START_OF_WORD: i32 = 8;
    const IN_FILE_NAME: i32 = 3;
    const CONSECUTIVE: i32 = 6;
    const GAP: i32 = 1;
    const NONE: i32 = i32::MIN / 2;

    let original: Vec<char> = text.chars().collect();
    let lower: Vec<char> = original
        .iter()
        .map(|ch| ch.to_lowercase().next().unwrap_or(*ch))
        .collect();
    // A quick refusal for the many files that cannot match at all.
    let mut wanted = query.iter();
    let mut next = wanted.next();
    for ch in &lower {
        if Some(ch) == next {
            next = wanted.next();
        }
    }
    if next.is_some() {
        return None;
    }

    let name_start = original
        .iter()
        .rposition(|ch| *ch == '/')
        .map_or(0, |slash| slash + 1);
    let letter = |index: usize| {
        let starts_word = index == 0
            || !original[index - 1].is_alphanumeric()
            || (original[index].is_uppercase() && original[index - 1].is_lowercase());
        1 + if starts_word { START_OF_WORD } else { 0 }
            + if index >= name_start { IN_FILE_NAME } else { 0 }
    };

    // best[j] is the best score with the latest query letter placed at j.
    let mut best = vec![NONE; lower.len()];
    for (index, ch) in lower.iter().enumerate() {
        if *ch == query[0] {
            best[index] = letter(index);
        }
    }
    for wanted in &query[1..] {
        let mut next = vec![NONE; lower.len()];
        // The best score so far of the letters before, less what the gap costs.
        let mut reachable = NONE;
        for index in 1..lower.len() {
            reachable = (reachable - GAP).max(best[index - 1]);
            if lower[index] == *wanted && reachable > NONE / 2 {
                let adjacent = best[index - 1] + CONSECUTIVE;
                next[index] = letter(index) + reachable.max(adjacent);
            }
        }
        best = next;
    }
    best.into_iter().max().filter(|score| *score > NONE / 2)
}

impl Render for Picker {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match &self.kind {
            Kind::Files { matches, .. } if matches.is_empty() => div()
                .px_3()
                .py_2()
                .text_color(rgb(DIM))
                .child("No files match")
                .into_any_element(),
            Kind::Files { matches, .. } => {
                let rows = matches.len();
                uniform_list(
                    "picker-rows",
                    rows,
                    cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                        range.map(|row| this.render_file(row, cx)).collect::<Vec<_>>()
                    }),
                )
                .track_scroll(self.scroll.clone())
                .h(px(ROW_HEIGHT * rows.min(MAX_VISIBLE_ROWS) as f32))
                .into_any_element()
            }
            Kind::Choices { matches, looked_up, .. } if matches.is_empty() => div()
                .px_3()
                .py_2()
                .text_color(rgb(DIM))
                .child(if *looked_up && self.query.is_empty() { "Type to search" } else { "Nothing matches" })
                .into_any_element(),
            Kind::Choices { matches, .. } => {
                let rows = matches.len();
                uniform_list(
                    "picker-choices",
                    rows,
                    cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                        range.map(|row| this.render_choice(row, cx)).collect::<Vec<_>>()
                    }),
                )
                .track_scroll(self.scroll.clone())
                .h(px(ROW_HEIGHT * rows.min(MAX_VISIBLE_ROWS) as f32))
                .into_any_element()
            }
            Kind::Line { line_count } => {
                let hint: SharedString = match parse_position(&self.query) {
                    Some((line, column)) => format!("Go to line {line}, column {column}").into(),
                    None => format!("The file has {line_count} lines").into(),
                };
                div()
                    .px_3()
                    .py_2()
                    .text_color(rgb(DIM))
                    .child(hint)
                    .into_any_element()
            }
            Kind::Name { hint, .. } => div()
                .px_3()
                .py_2()
                .text_color(rgb(DIM))
                .child(hint.clone())
                .into_any_element(),
        };
        // The backdrop covers the window, so a click anywhere else dismisses.
        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .justify_center()
            .items_start()
            .pt(px(72.))
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.emit(PickerEvent::Dismissed)),
            )
            .child(
                div()
                    .w(px(WIDTH))
                    .flex()
                    .flex_col()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .bg(rgb(BACKGROUND))
                    .shadow_lg()
                    .overflow_hidden()
                    .text_size(px(13.))
                    .text_color(rgb(TEXT))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .h(px(36.))
                            .flex_none()
                            .px_3()
                            .py_2()
                            .bg(rgb(INPUT))
                            .border_b_1()
                            .border_color(rgb(BORDER))
                            .child(self.input.clone()),
                    )
                    .child(body),
            )
    }
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::*;

    fn found(files: &[&str], query: &str) -> Vec<String> {
        let files: Vec<PathBuf> = files.iter().map(PathBuf::from).collect();
        match_files(&files, query)
            .into_iter()
            .map(|index| files[index].display().to_string())
            .collect()
    }

    #[test]
    fn a_few_letters_find_a_file() {
        let files = [
            "Cargo.toml",
            "src/ai_panel.rs",
            "src/buffer.rs",
            "src/editor.rs",
            "src/edits.rs",
            "docs/editor-notes.md",
        ];
        // The file name counts for more than the folders above it.
        assert_eq!(found(&files, "edi")[..2], ["src/edits.rs", "src/editor.rs"]);
        assert_eq!(found(&files, "editor")[0], "src/editor.rs");
        // Initials of words, any case, and letters across folders all work.
        assert_eq!(found(&files, "ap"), ["src/ai_panel.rs"]);
        assert_eq!(found(&files, "CT")[0], "Cargo.toml");
        assert_eq!(found(&files, "srcbuf"), ["src/buffer.rs"]);
        assert_eq!(found(&files, "s b"), found(&files, "sb"));
        assert_eq!(found(&files, "xyz"), Vec::<String>::new());
        assert_eq!(found(&files, "").len(), files.len());
    }

    /// Matching as it was before it was made faster: every path read as
    /// characters and scored, and all the matches sorted.
    fn matched_the_simple_way(files: &[PathBuf], query: &str) -> Vec<usize> {
        let query: Vec<char> = query.chars().filter(|ch| !ch.is_whitespace()).flat_map(char::to_lowercase).collect();
        if query.is_empty() {
            return (0..files.len().min(MAX_MATCHES)).collect();
        }
        let mut scored: Vec<(i32, usize)> = files
            .iter()
            .enumerate()
            .filter_map(|(index, path)| Some((score(&query, &path.to_string_lossy())?, index)))
            .collect();
        scored.sort_by_key(|(score, index)| (std::cmp::Reverse(*score), files[*index].as_os_str().len(), *index));
        scored.truncate(MAX_MATCHES);
        scored.into_iter().map(|(_, index)| index).collect()
    }

    /// Enough paths to be matched on many threads, of every kind the fast
    /// ways treat apart: plain ASCII, capitals inside words, letters that
    /// are not ASCII, and bytes that are not UTF-8 at all.
    fn many_paths() -> Vec<PathBuf> {
        use std::os::unix::ffi::OsStrExt;
        let mut files = Vec::new();
        for index in 0..30_000 {
            files.push(PathBuf::from(match index % 6 {
                0 => format!("src/module_{:03}/file_{index}.rs", index / 100),
                1 => format!("crates/Editor{}/src/BufferView{index}.swift", index % 7),
                2 => format!("docs/notes-{index}/README.md"),
                3 => format!("tests/données_{index}/Été_{}.txt", index % 13),
                4 => format!("a{index}/b/c/d/e/f/main.c"),
                _ => format!("vendor/x_{index}/Kelvin\u{212A}_{index}.go"),
            }));
        }
        files.push(PathBuf::from(std::ffi::OsStr::from_bytes(b"bad/na\xffme.rs")));
        files.push(PathBuf::from("Cargo.toml"));
        files
    }

    #[test]
    fn faster_matching_finds_what_simple_matching_did() {
        let files = many_paths();
        let queries = [
            "", "f", "S", "rs", "file", "mod12file", "src/module_042/file_4204.rs", "ebv", "EditorBuffer", "BV", "notes 77",
            "été", "ÉTÉ", "donn", "k", "kelvin", "\u{212A}", "name", "nme", "zzz", "main.c", "a1/b/c", "toml", "ct", "x  9 9",
        ];
        for query in queries {
            assert_eq!(match_files(&files, query), matched_the_simple_way(&files, query), "query {query:?}");
        }
        // Typing a query a letter at a time, each match starting from the
        // one before, finds the same as matching each query afresh; and so
        // does a query that is not the last one with letters added.
        for typed in ["src/module_042/file_4204.rs", "editorbufferview99", "tests/été", "notes77readme"] {
            let mut previous = FileMatches::find(&files, "", None);
            for end in (1..=typed.len()).filter(|end| typed.is_char_boundary(*end)) {
                let query = &typed[..end];
                let found = FileMatches::find(&files, query, Some(&previous));
                assert_eq!(found.best, matched_the_simple_way(&files, query), "query {query:?}");
                previous = found;
            }
            let other = "main";
            assert_eq!(FileMatches::find(&files, other, Some(&previous)).best, matched_the_simple_way(&files, other));
        }
    }

    /// The next query of someone typing at random: letters typed at the
    /// end or in the middle, deleted, or a piece of a path pasted, in
    /// capitals, other alphabets and with blanks.
    fn next_query(query: &str, files: &[PathBuf], random: &mut crate::project::testing::Random) -> String {
        const LETTERS: &[char] = &[
            'a', 'b', 'c', 'd', 'e', 'f', 'i', 'l', 'm', 'n', 'o', 'r', 's', 't', 'u', 'v', 'x', '/', '.', '_', '-', ' ', '0', '4', '9', 'E', 'B', 'V', 'S', 'É', 'é',
            'è', 'ç', 'Ü', 'ß', 'K', 'k', '\u{212A}', 'İ', 'ı', 'ナ', '\u{301}',
        ];
        let mut chars: Vec<char> = query.chars().collect();
        match random.below(12) {
            0..=5 => chars.push(*random.pick(LETTERS).unwrap()),
            6..=8 => {
                chars.pop();
            }
            9 => {
                let at = random.below(chars.len() + 1);
                chars.insert(at, *random.pick(LETTERS).unwrap());
            }
            10 if !chars.is_empty() => {
                chars.remove(random.below(chars.len()));
            }
            _ => {
                let path: Vec<char> = random.pick(files).unwrap().to_string_lossy().chars().collect();
                let start = random.below(path.len());
                let end = start + random.below(path.len() - start) + 1;
                chars = path[start..end].to_vec();
                if random.one_in(2) {
                    chars = chars.iter().flat_map(|ch| ch.to_uppercase()).collect();
                }
            }
        }
        chars.into_iter().collect()
    }

    #[test]
    fn typing_and_deleting_at_random_finds_what_simple_matching_does() {
        use crate::project::testing::Random;
        let many = many_paths();
        // Few enough to be matched on one thread, as most folders are.
        let few: Vec<PathBuf> = many.iter().step_by(13).cloned().collect();
        for (files, keys, seed) in [(&many, 60, 1), (&few, 1500, 2)] {
            let mut random = Random::new(seed);
            let mut query = String::new();
            let mut previous = FileMatches::find(files, "", None);
            for _ in 0..keys {
                query = next_query(&query, files, &mut random);
                let found = FileMatches::find(files, &query, Some(&previous));
                assert_eq!(found.best, matched_the_simple_way(files, &query), "seed {seed}, query {query:?}");
                previous = found;
            }
        }
    }

    #[gpui::test(iterations = 5)]
    fn enter_picks_the_best_match_for_what_was_typed_however_quick_the_typing(cx: &mut TestAppContext) {
        use crate::project::testing::Random;
        let files: Arc<Vec<PathBuf>> = Arc::new(many_paths().into_iter().step_by(29).collect());
        let picker = cx.new(|cx| Picker::files(files.clone(), cx));
        let opened = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        cx.update(|cx| {
            let opened = opened.clone();
            cx.subscribe(&picker, move |_, event, _| {
                if let PickerEvent::OpenFile(path) = event {
                    opened.borrow_mut().push(path.clone());
                }
            })
            .detach();
        });
        let input = picker.read_with(cx, |picker, _| picker.input.clone());
        let mut random = Random::new(3);
        let mut query = String::new();
        for _ in 0..400 {
            query = next_query(&query, &files, &mut random);
            input.update(cx, |input, cx| input.set_text(&query, cx));
            // The answer for a key may come before the next key, or not.
            if random.one_in(3) {
                cx.run_until_parked();
            }
            if random.one_in(8) {
                let before = opened.borrow().len();
                picker.update(cx, |picker, cx| picker.confirm(cx));
                cx.run_until_parked();
                let best = matched_the_simple_way(&files, &query).first().map(|index| files[*index].clone());
                let picked = (opened.borrow().len() > before).then(|| opened.borrow().last().cloned()).flatten();
                assert_eq!(picked, best, "query {query:?}");
            }
        }
    }

    #[test]
    fn a_line_can_come_with_a_column() {
        assert_eq!(parse_position("42"), Some((42, 1)));
        assert_eq!(parse_position(" 7:3 "), Some((7, 3)));
        assert_eq!(parse_position("7, 3"), Some((7, 3)));
        assert_eq!(parse_position(""), None);
        assert_eq!(parse_position("abc"), None);
        assert_eq!(parse_position("3:x"), None);
    }

    #[gpui::test]
    fn typing_narrows_the_list_and_enter_picks(cx: &mut TestAppContext) {
        let files: Vec<PathBuf> = ["a/one.rs", "a/two.rs", "b/three.rs"]
            .iter()
            .map(PathBuf::from)
            .collect();
        let picker = cx.new(|cx| Picker::files(Arc::new(files), cx));
        let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        cx.update(|cx| {
            let events = events.clone();
            cx.subscribe(&picker, move |_, event, _| {
                events.borrow_mut().push(match event {
                    PickerEvent::Dismissed => "dismissed".to_string(),
                    PickerEvent::OpenFile(path) => path.display().to_string(),
                    PickerEvent::GoTo { line, column } => format!("{line}:{column}"),
                    PickerEvent::Named(name) => format!("named {name}"),
                    PickerEvent::Chosen(index) => format!("chose {index}"),
                    PickerEvent::Asked(query) => format!("asked {query}"),
                    PickerEvent::Highlighted(index) => format!("at {index}"),
                });
            })
            .detach();
        });
        let input = picker.read_with(cx, |picker, _| picker.input.clone());

        input.update(cx, |input, cx| input.set_text("t", cx));
        cx.run_until_parked();
        picker.update(cx, |picker, cx| {
            let Kind::Files { matches, .. } = &picker.kind else {
                panic!("not a file picker");
            };
            assert_eq!(matches, &[1, 2]);
            // Down moves the choice and wraps around.
            picker.select(1, cx);
            assert_eq!(picker.selected, 1);
            picker.select(1, cx);
            assert_eq!(picker.selected, 0);
            picker.select(-1, cx);
            picker.confirm(cx);
        });
        cx.run_until_parked();
        assert_eq!(*events.borrow(), ["b/three.rs"]);

        // A list of choices narrows the same way, and answers with the
        // place of the choice in the list as it was given.
        let picker = cx.new(|cx| Picker::choices(vec!["Add import".into(), "Remove unused".into(), "Inline".into()], "Do…", cx));
        cx.update(|cx| {
            let events = events.clone();
            cx.subscribe(&picker, move |_, event, _| {
                if let PickerEvent::Chosen(index) = event {
                    events.borrow_mut().push(format!("chose {index}"));
                }
            })
            .detach();
        });
        picker.update(cx, |picker, cx| {
            picker.set_query("un".into(), cx);
            picker.confirm(cx);
        });
        cx.run_until_parked();
        assert_eq!(events.borrow().last().map(String::as_str), Some("chose 1"));

        let picker = cx.new(|cx| Picker::line(100, cx));
        picker.update(cx, |picker, cx| {
            picker.query = "12:4".into();
            assert!(matches!(parse_position(&picker.query), Some((12, 4))));
            let _ = cx;
        });
    }
}
