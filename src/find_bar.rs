//! Find and replace in the file on screen.
//!
//! The bar searches as the query is typed, starting from where the cursor was,
//! and keeps its matches in step with edits to the file.

use std::ops::Range;

use gpui::{
    ClickEvent, Context, Entity, EventEmitter, Focusable, SharedString, WeakEntity, Window, div,
    prelude::*, px, rgb,
};

use crate::editor::{Editor, EditorEvent};
use crate::project::Project;
use crate::search::Matcher;

const BACKGROUND: u32 = 0x1a1b1e;
const BORDER: u32 = 0x2c2e33;
const INPUT: u32 = 0x26282d;
const TEXT: u32 = 0xd7dae0;
const DIM: u32 = 0x7f848e;
const HOVER: u32 = 0x2c313a;
const ACCENT: u32 = 0x61afef;
const ERROR: u32 = 0xe06c75;

/// Matches beyond this many are not tinted or counted one by one.
const MAX_MATCHES: usize = 10_000;

pub enum FindBarEvent {
    /// The bar was closed and the keyboard should go back to the file.
    Dismissed,
}

pub struct FindBar {
    project: Entity<Project>,
    query: Entity<Editor>,
    replacement: Entity<Editor>,
    is_open: bool,
    with_replace: bool,
    /// Read the query as a regular expression.
    is_regex: bool,
    /// Why the query cannot be searched for, if it is a pattern that does
    /// not parse.
    error: Option<SharedString>,
    /// What `matches` were found for: a tab, the version of its text, and
    /// the query with how it is read.
    searched: Option<(WeakEntity<Editor>, u64, String, bool)>,
    matches: Vec<Range<usize>>,
    active: Option<usize>,
    /// Where a new query starts looking: the cursor as it was when the bar
    /// opened, or the last match visited.
    anchor: usize,
}

impl FindBar {
    pub fn new(project: Entity<Project>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx.new(|cx| Editor::line("Find", cx));
        let replacement = cx.new(|cx| Editor::line("Replace with", cx));
        cx.subscribe_in(&query, window, |this, _, event, window, cx| match event {
            EditorEvent::Submitted | EditorEvent::Next => this.step(true, cx),
            EditorEvent::SubmittedBack | EditorEvent::Previous => this.step(false, cx),
            EditorEvent::Escaped => this.close(cx),
            EditorEvent::Tab => {
                if this.with_replace {
                    window.focus(&this.replacement.focus_handle(cx));
                }
            }
            _ => {}
        })
        .detach();
        cx.subscribe_in(&replacement, window, |this, _, event, window, cx| match event {
            EditorEvent::Submitted => this.replace_one(cx),
            EditorEvent::Escaped => this.close(cx),
            EditorEvent::Tab => window.focus(&this.query.focus_handle(cx)),
            _ => {}
        })
        .detach();
        // Typing in the query, typing in the file and switching tabs all
        // change what there is to find.
        cx.observe(&query, |this, _, cx| this.refresh(cx)).detach();
        cx.observe(&project, |this, _, cx| this.refresh(cx)).detach();
        Self {
            project,
            query,
            replacement,
            is_open: false,
            with_replace: false,
            is_regex: false,
            error: None,
            searched: None,
            matches: Vec::new(),
            active: None,
            anchor: 0,
        }
    }

    pub fn is_open(&self) -> bool {
        self.is_open
    }

    /// Shows the bar and puts the keyboard in it. A selection inside one line
    /// becomes the query.
    pub fn open(&mut self, with_replace: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.is_open = true;
        self.with_replace = with_replace;
        let mut query = self.query.read(cx).text();
        if let Some(editor) = self.project.read(cx).active_editor() {
            let editor = editor.read(cx);
            self.anchor = editor.selected_range().start;
            if let Some(selected) = editor.selected_text().filter(|text| !text.contains('\n')) {
                query = selected;
            }
        }
        // Selected, so that typing replaces the query left from last time.
        self.query.update(cx, |input, cx| input.set_text(&query, cx));
        window.focus(&self.query.focus_handle(cx));
        self.searched = None;
        self.refresh(cx);
        cx.notify();
    }

    pub fn close(&mut self, cx: &mut Context<Self>) {
        if !self.is_open {
            return;
        }
        self.is_open = false;
        self.clear_tints(cx);
        self.matches.clear();
        self.active = None;
        cx.emit(FindBarEvent::Dismissed);
        cx.notify();
    }

    fn clear_tints(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        if let Some((editor, ..)) = self.searched.take() {
            if let Some(editor) = editor.upgrade() {
                editor.update(cx, |editor, cx| editor.set_search_matches(Vec::new(), None, cx));
            }
        }
    }

    /// Brings the matches up to date with the tab on screen, its text and
    /// the query. Does nothing if none of them changed.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        if !self.is_open {
            return;
        }
        let editor = self.project.read(cx).active_editor().cloned();
        let query = self.query.read(cx).text();
        let key = editor.as_ref().map(|editor| {
            let version = editor.read(cx).buffer().version();
            (editor.downgrade(), version, query.clone(), self.is_regex)
        });
        if key == self.searched {
            return;
        }
        // The same query over text that has changed keeps its place; a new
        // query, or another tab, starts looking from the anchor.
        let same_search = match (&key, &self.searched) {
            (Some((tab, _, query, regex)), Some((old_tab, _, old_query, old_regex))) => {
                tab == old_tab && query == old_query && regex == old_regex
            }
            _ => false,
        };
        if !same_search {
            self.clear_tints(cx);
        }
        let Some(editor) = editor else {
            self.searched = None;
            self.matches.clear();
            self.active = None;
            cx.notify();
            return;
        };

        let text = editor.read(cx).buffer().text();
        self.matches = match Matcher::new(&query, self.is_regex) {
            Ok(matcher) => {
                self.error = None;
                matcher.find_all(&text, MAX_MATCHES)
            }
            Err(error) => {
                self.error = Some(error.into());
                Vec::new()
            }
        };
        if same_search {
            let selection = editor.read(cx).selected_range();
            self.active = self.matches.iter().position(|range| *range == selection);
        } else {
            let after_anchor = self.matches.iter().position(|range| range.start >= self.anchor);
            self.active = after_anchor.or((!self.matches.is_empty()).then_some(0));
            if let Some(active) = self.active {
                let range = self.matches[active].clone();
                editor.update(cx, |editor, cx| editor.select_range(range, cx));
            }
        }
        self.searched = key;
        self.show_matches(&editor, cx);
    }

    fn show_matches(&self, editor: &Entity<Editor>, cx: &mut Context<Self>) {
        let (matches, active) = (self.matches.clone(), self.active);
        editor.update(cx, |editor, cx| editor.set_search_matches(matches, active, cx));
        cx.notify();
    }

    /// Goes to the next match, or the one before, wrapping around the file.
    pub fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        if !self.is_open {
            return;
        }
        self.refresh(cx);
        let Some(editor) = self.project.read(cx).active_editor().cloned() else {
            return;
        };
        let count = self.matches.len();
        if count == 0 {
            return;
        }
        let next = match self.active {
            Some(active) if forward => (active + 1) % count,
            Some(active) => (active + count - 1) % count,
            // The cursor has left the matches: go by where it is now.
            None => {
                let cursor = editor.read(cx).selected_range().start;
                let after = self.matches.partition_point(|range| range.start < cursor);
                if forward { after % count } else { (after + count - 1) % count }
            }
        };
        self.active = Some(next);
        self.anchor = self.matches[next].start;
        let range = self.matches[next].clone();
        editor.update(cx, |editor, cx| editor.select_range(range, cx));
        self.show_matches(&editor, cx);
    }

    /// Replaces the current match and moves on to the next one.
    pub fn replace_one(&mut self, cx: &mut Context<Self>) {
        self.refresh(cx);
        let Some(editor) = self.project.read(cx).active_editor().cloned() else {
            return;
        };
        let Some(range) = self.active.map(|active| self.matches[active].clone()) else {
            self.step(true, cx);
            return;
        };
        let replacement = self.replacement.read(cx).text();
        editor.update(cx, |editor, cx| editor.replace(range.clone(), &replacement, cx));
        // Look again from just past the new text, so that a replacement which
        // contains the query is not found a second time.
        self.anchor = range.start + replacement.len();
        self.searched = None;
        self.refresh(cx);
    }

    /// Replaces every match in the file, as one undo step.
    pub fn replace_all(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.project.read(cx).active_editor().cloned() else {
            return;
        };
        let query = self.query.read(cx).text();
        let replacement = self.replacement.read(cx).text();
        let text = editor.read(cx).buffer().text();
        let Ok(matcher) = Matcher::new(&query, self.is_regex) else {
            return;
        };
        let matches = matcher.find_all(&text, usize::MAX);
        let (Some(first), Some(last)) = (matches.first(), matches.last()) else {
            return;
        };
        // One edit from the first match to the last, with the text between
        // the matches carried over.
        let mut replaced = String::new();
        let mut copied_to = first.start;
        for range in &matches {
            replaced.push_str(&text[copied_to..range.start]);
            replaced.push_str(&replacement);
            copied_to = range.end;
        }
        let span = first.start..last.end;
        editor.update(cx, |editor, cx| editor.replace(span, &replaced, cx));
        self.refresh(cx);
    }

    pub fn count_label(&self) -> SharedString {
        if let Some(error) = &self.error {
            return error.clone();
        }
        let count = match self.matches.len() {
            MAX_MATCHES => format!("{MAX_MATCHES}+"),
            count => count.to_string(),
        };
        match self.active {
            _ if self.matches.is_empty() => "No results".into(),
            Some(active) => format!("{} of {count}", active + 1).into(),
            None => format!("{count} found").into(),
        }
    }
}

impl EventEmitter<FindBarEvent> for FindBar {}

fn field(input: &Entity<Editor>) -> gpui::Div {
    div()
        .flex_1()
        .h(px(26.))
        .px_2()
        .py(px(2.))
        .rounded_sm()
        .border_1()
        .border_color(rgb(BORDER))
        .bg(rgb(INPUT))
        .text_color(rgb(TEXT))
        .child(input.clone())
}

fn button(id: &'static str, label: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex_none()
        .h(px(24.))
        .px_2()
        .flex()
        .items_center()
        .rounded_sm()
        .cursor_pointer()
        .hover(|style| style.bg(rgb(HOVER)).text_color(rgb(TEXT)))
        .child(label)
}

impl Render for FindBar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let row = || div().flex().items_center().gap_1();
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap_1()
            .px_2()
            .py_1()
            .bg(rgb(BACKGROUND))
            .border_b_1()
            .border_color(rgb(BORDER))
            .text_size(px(12.))
            .text_color(rgb(DIM))
            .child(
                row()
                    .child(field(&self.query))
                    .child(
                        button("find-regex", ".*")
                            .font_family("Menlo")
                            .when(self.is_regex, |this| this.bg(rgb(HOVER)).text_color(rgb(ACCENT)))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.is_regex = !this.is_regex;
                                this.refresh(cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .flex_none()
                            .min_w(px(96.))
                            .max_w(px(280.))
                            .px_2()
                            .truncate()
                            .when(self.error.is_some(), |this| this.text_color(rgb(ERROR)))
                            .child(self.count_label()),
                    )
                    .child(button("find-previous", "↑").on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| this.step(false, cx)),
                    ))
                    .child(button("find-next", "↓").on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| this.step(true, cx)),
                    ))
                    .child(button("find-toggle-replace", "Replace…").on_click(cx.listener(
                        |this, _: &ClickEvent, _, cx| {
                            this.with_replace = !this.with_replace;
                            cx.notify();
                        },
                    )))
                    .child(button("find-close", "×").on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| this.close(cx)),
                    )),
            )
            .when(self.with_replace, |this| {
                this.child(
                    row()
                        .child(field(&self.replacement))
                        .child(button("replace-one", "Replace").on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| this.replace_one(cx)),
                        ))
                        .child(button("replace-all", "Replace All").on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| this.replace_all(cx)),
                        )),
                )
            })
    }
}
