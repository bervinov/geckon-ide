//! The text editor view: cursor, selection, key handling and custom drawing.
//!
//! `Editor` holds the state and reacts to actions and input-method events.
//! `EditorElement` draws only the lines inside the viewport, so a frame costs
//! the same for a ten-line file and a million-line file.

use std::io;
use std::ops::Range;
use std::path::Path;
use std::time::{Duration, Instant};

use gpui::{
    App, Axis, Bounds, ClipboardItem, ContentMask, Context, CursorStyle, DispatchPhase, ElementId,
    ElementInputHandler, Hitbox, HitboxBehavior,
    Entity, EntityInputHandler, EventEmitter, FocusHandle, Focusable, GlobalElementId, Hsla,
    KeyBinding,
    LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point,
    Rgba, ScrollWheelEvent, ShapedLine, SharedString, Style, TextRun, TouchPhase, UTF16Selection,
    UnderlineStyle, Window, actions, div, fill, point, prelude::*, px, relative, rgb, rgba, size,
};

mod commands;
mod intel;
mod rows;

pub use intel::{Completion, Diagnostic, Severity};

use rows::Rows;

use crate::buffer::{Buffer, Position};
use crate::display;
use crate::edits::rebase;
use crate::git::{self, LineChange};
use crate::settings::Settings;
use crate::syntax::Token;

const BACKGROUND: u32 = 0x1e1f22;
const TEXT: u32 = 0xd7dae0;
const CURRENT_LINE: u32 = 0x26282d;
const LINE_NUMBER: u32 = 0x5c6370;
const ACTIVE_LINE_NUMBER: u32 = 0xabb2bf;
const SELECTION: u32 = 0x3d6fb480;
const CURSOR: u32 = 0x61afef;
const PROMPT_BACKGROUND: u32 = 0x26282d;
const AI_EDIT: u32 = 0x3fb95030;
const LINE_ADDED: u32 = 0x3fb950;
const LINE_MODIFIED: u32 = 0x61afef;
const LINE_REMOVED: u32 = 0xe06c75;
const SEARCH_MATCH: u32 = 0xe5c07b38;
const ACTIVE_SEARCH_MATCH: u32 = 0xe5c07b90;
const PLACEHOLDER: u32 = 0x5c6370;

/// A pause this long between wheel events starts a new scroll gesture.
const SCROLL_GESTURE_GAP: Duration = Duration::from_millis(100);
/// A gesture changes axis only when one event moves this far along the other
/// axis, and this many times farther than along its own.
const AXIS_SWITCH_DISTANCE: f32 = 6.;
const AXIS_SWITCH_RATIO: f32 = 2.;

const SCROLLBAR_THUMB: u32 = 0xffffff2e;
const SCROLLBAR_THUMB_DRAGGED: u32 = 0xffffff5c;
/// Width of the strip along an edge in which a scrollbar takes clicks.
const SCROLLBAR_TRACK: f32 = 12.;
/// Space between the thumb and the sides of its strip.
const SCROLLBAR_INSET: f32 = 2.;
/// The thumb never gets shorter than this, so it can always be grabbed.
const SCROLLBAR_MIN_THUMB: f32 = 28.;

/// The line height assumed before the first frame has measured the real one.
const LINE_HEIGHT: f32 = 20.;

actions!(
    editor,
    [
        Backspace,
        Delete,
        DeleteWordLeft,
        MoveLeft,
        MoveRight,
        MoveUp,
        MoveDown,
        MoveWordLeft,
        MoveWordRight,
        MoveLineStart,
        MoveLineEnd,
        MoveDocStart,
        MoveDocEnd,
        SelectLeft,
        SelectRight,
        SelectUp,
        SelectDown,
        SelectWordLeft,
        SelectWordRight,
        SelectLineStart,
        SelectLineEnd,
        SelectDocStart,
        SelectDocEnd,
        SelectAll,
        Newline,
        LineBreak,
        Escape,
        Indent,
        Copy,
        Cut,
        Paste,
        Undo,
        Redo,
        ShowCharacterPalette,
        ToggleComment,
        Outdent,
        MoveLineUp,
        MoveLineDown,
        DuplicateLine,
        DeleteLine,
        PageUp,
        PageDown,
        SelectPageUp,
        SelectPageDown,
        DeleteToLineStart,
        DeleteWordRight,
        GoToDefinition,
        NextProblem,
        PreviousProblem,
        ShowCompletions,
        ShowHover,
        FormatDocument,
    ]
);

pub fn bind_keys(cx: &mut App) {
    let context = Some("Editor");
    cx.bind_keys([
        KeyBinding::new("backspace", Backspace, context),
        KeyBinding::new("shift-backspace", Backspace, context),
        KeyBinding::new("delete", Delete, context),
        KeyBinding::new("alt-backspace", DeleteWordLeft, context),
        KeyBinding::new("left", MoveLeft, context),
        KeyBinding::new("right", MoveRight, context),
        KeyBinding::new("up", MoveUp, context),
        KeyBinding::new("down", MoveDown, context),
        KeyBinding::new("alt-left", MoveWordLeft, context),
        KeyBinding::new("alt-right", MoveWordRight, context),
        KeyBinding::new("home", MoveLineStart, context),
        KeyBinding::new("cmd-left", MoveLineStart, context),
        KeyBinding::new("end", MoveLineEnd, context),
        KeyBinding::new("cmd-right", MoveLineEnd, context),
        KeyBinding::new("cmd-up", MoveDocStart, context),
        KeyBinding::new("cmd-down", MoveDocEnd, context),
        KeyBinding::new("shift-left", SelectLeft, context),
        KeyBinding::new("shift-right", SelectRight, context),
        KeyBinding::new("shift-up", SelectUp, context),
        KeyBinding::new("shift-down", SelectDown, context),
        KeyBinding::new("alt-shift-left", SelectWordLeft, context),
        KeyBinding::new("alt-shift-right", SelectWordRight, context),
        KeyBinding::new("shift-home", SelectLineStart, context),
        KeyBinding::new("cmd-shift-left", SelectLineStart, context),
        KeyBinding::new("shift-end", SelectLineEnd, context),
        KeyBinding::new("cmd-shift-right", SelectLineEnd, context),
        KeyBinding::new("cmd-shift-up", SelectDocStart, context),
        KeyBinding::new("cmd-shift-down", SelectDocEnd, context),
        KeyBinding::new("cmd-a", SelectAll, context),
        KeyBinding::new("enter", Newline, context),
        KeyBinding::new("shift-enter", LineBreak, context),
        KeyBinding::new("escape", Escape, context),
        KeyBinding::new("tab", Indent, context),
        KeyBinding::new("cmd-c", Copy, context),
        KeyBinding::new("cmd-x", Cut, context),
        KeyBinding::new("cmd-v", Paste, context),
        KeyBinding::new("cmd-z", Undo, context),
        KeyBinding::new("cmd-shift-z", Redo, context),
        KeyBinding::new("ctrl-cmd-space", ShowCharacterPalette, context),
        KeyBinding::new("cmd-/", ToggleComment, context),
        KeyBinding::new("shift-tab", Outdent, context),
        KeyBinding::new("alt-up", MoveLineUp, context),
        KeyBinding::new("alt-down", MoveLineDown, context),
        KeyBinding::new("cmd-shift-d", DuplicateLine, context),
        KeyBinding::new("cmd-shift-k", DeleteLine, context),
        KeyBinding::new("pageup", PageUp, context),
        KeyBinding::new("pagedown", PageDown, context),
        KeyBinding::new("shift-pageup", SelectPageUp, context),
        KeyBinding::new("shift-pagedown", SelectPageDown, context),
        KeyBinding::new("cmd-backspace", DeleteToLineStart, context),
        KeyBinding::new("alt-delete", DeleteWordRight, context),
        KeyBinding::new("f12", GoToDefinition, context),
        KeyBinding::new("f8", NextProblem, context),
        KeyBinding::new("shift-f8", PreviousProblem, context),
        KeyBinding::new("ctrl-space", ShowCompletions, context),
        KeyBinding::new("cmd-i", ShowHover, context),
        KeyBinding::new("alt-shift-f", FormatDocument, context),
    ]);
}

/// What the editor is used for; decides its look and what Enter does.
#[derive(PartialEq)]
enum Mode {
    /// A file: line numbers, and Enter inserts a line break.
    Code,
    /// A message box: no gutter, and Enter submits (Shift-Enter breaks the line).
    Prompt,
    /// A one-line field, as in a search box: it never holds a line break, and
    /// the keys that would move between lines are passed on to its owner.
    Line,
}

/// Requests a prompt or one-line editor makes to whoever owns it.
pub enum EditorEvent {
    /// Enter was pressed: send the text.
    Submitted,
    /// Shift-Enter was pressed in a one-line field.
    SubmittedBack,
    /// Escape was pressed.
    Escaped,
    /// Up was pressed in a one-line field.
    Previous,
    /// Down was pressed in a one-line field.
    Next,
    /// Tab was pressed in a one-line field.
    Tab,
    /// The word at the cursor could use completions from a language server.
    CompletionRequested,
    /// The user wants to see where the name at the cursor is defined.
    DefinitionRequested,
    /// Documentation is wanted for the name at this offset.
    HoverRequested(usize),
    /// A completion was put into the file; this is the item as the language
    /// server sent it.
    CompletionAccepted(serde_json::Value),
    /// The file should be laid out by its formatter.
    FormatRequested,
}

enum Motion {
    Left,
    Right,
    Up,
    Down,
    WordLeft,
    WordRight,
    LineStart,
    LineEnd,
    DocStart,
    DocEnd,
}

/// What the last frame drew, kept for mouse hit-testing and input-method queries.
struct Layout {
    /// Window position of row 0, column 0, with the scroll offset applied.
    text_origin: Point<Pixels>,
    line_height: Pixels,
    /// How the text was split into rows, and the version of the text that
    /// split was made for.
    rows: Rows,
    version: u64,
    /// The first row drawn.
    first_line: usize,
    /// Shaped text of the visible rows, starting at `first_line`.
    lines: Vec<ShapedLine>,
    scrollbars: Vec<Scrollbar>,
    /// The part of the window the editor was drawn in.
    bounds: Bounds<Pixels>,
}

/// One scrollbar as it was drawn.
#[derive(Clone, Debug, PartialEq)]
struct Scrollbar {
    axis: Axis,
    /// The strip along the edge of the editor.
    track: Bounds<Pixels>,
    /// The part of the strip that stands for what is on screen.
    thumb: Bounds<Pixels>,
    /// The scroll offset at which the thumb reaches the end of the track.
    max_scroll: Pixels,
}

impl Scrollbar {
    /// A scrollbar in `track` for a view that shows `viewport` of its content
    /// and is scrolled by `scroll` out of `max_scroll`. `None` if there is
    /// nothing to scroll.
    fn new(
        axis: Axis,
        track: Bounds<Pixels>,
        viewport: Pixels,
        scroll: Pixels,
        max_scroll: Pixels,
    ) -> Option<Self> {
        let length = match axis {
            Axis::Vertical => track.size.height,
            Axis::Horizontal => track.size.width,
        };
        if max_scroll <= px(0.) || viewport <= px(0.) || length <= px(0.) {
            return None;
        }
        let thumb_length = (length * (viewport / (viewport + max_scroll)))
            .max(px(SCROLLBAR_MIN_THUMB))
            .min(length);
        let start = (length - thumb_length) * (scroll / max_scroll).clamp(0., 1.);
        let inset = px(SCROLLBAR_INSET);
        let thumb = match axis {
            Axis::Vertical => Bounds::new(
                point(track.left() + inset, track.top() + start),
                size(track.size.width - inset * 2., thumb_length),
            ),
            Axis::Horizontal => Bounds::new(
                point(track.left() + start, track.top() + inset),
                size(thumb_length, track.size.height - inset * 2.),
            ),
        };
        Some(Self {
            axis,
            track,
            thumb,
            max_scroll,
        })
    }

    /// The coordinate of a window position along the scrollbar.
    fn along(&self, position: Point<Pixels>) -> Pixels {
        match self.axis {
            Axis::Vertical => position.y,
            Axis::Horizontal => position.x,
        }
    }

    /// The scroll offset that puts the start of the thumb at `start`, a
    /// window coordinate along the scrollbar.
    fn scroll_for_thumb_at(&self, start: Pixels) -> Pixels {
        let length =
            |bounds: &Bounds<Pixels>| self.along(bounds.bottom_right()) - self.along(bounds.origin);
        let travel = length(&self.track) - length(&self.thumb);
        if travel <= px(0.) {
            return px(0.);
        }
        self.max_scroll * ((start - self.along(self.track.origin)) / travel).clamp(0., 1.)
    }
}

/// A scrollbar thumb being dragged.
struct ScrollDrag {
    axis: Axis,
    /// How far along the thumb the pointer holds it.
    grab: Pixels,
}

/// Keeps a scroll gesture on one axis. A swipe down a trackpad is never
/// exactly vertical, and without this the text would drift sideways with it.
#[derive(Default)]
struct ScrollLock {
    axis: Option<Axis>,
    last_event: Option<Instant>,
}

impl ScrollLock {
    /// The part of a wheel event's `delta` that scrolls: its movement along
    /// the axis of the gesture it belongs to.
    fn filter(&mut self, delta: Point<Pixels>, starts_gesture: bool, now: Instant) -> Point<Pixels> {
        let paused = self
            .last_event
            .is_none_or(|last| now.duration_since(last) > SCROLL_GESTURE_GAP);
        self.last_event = Some(now);
        if starts_gesture || paused {
            self.axis = None;
        }
        let (x, y) = (delta.x.abs(), delta.y.abs());
        let dominant = if x > y { Axis::Horizontal } else { Axis::Vertical };
        match self.axis {
            // An event that does not move, as the first of a gesture often is,
            // decides nothing.
            None if x > px(0.) || y > px(0.) => self.axis = Some(dominant),
            Some(axis) if axis != dominant => {
                let (along, across) = match axis {
                    Axis::Vertical => (y, x),
                    Axis::Horizontal => (x, y),
                };
                if across >= px(AXIS_SWITCH_DISTANCE) && across >= along * AXIS_SWITCH_RATIO {
                    self.axis = Some(dominant);
                }
            }
            _ => {}
        }
        match self.axis {
            Some(Axis::Horizontal) => point(delta.x, px(0.)),
            _ => point(px(0.), delta.y),
        }
    }
}

/// Text an AI edit put into the buffer, tinted until it is kept or undone.
struct Highlight {
    id: u64,
    range: Range<usize>,
}

pub struct Editor {
    focus_handle: FocusHandle,
    mode: Mode,
    /// Shown in a prompt editor while it is empty.
    placeholder: SharedString,
    /// Draw every character as an asterisk, as a password field does.
    masked: bool,
    buffer: Buffer,
    selected_range: Range<usize>,
    selection_reversed: bool,
    /// Text being composed by an input method.
    marked_range: Option<Range<usize>>,
    /// Visual column kept while the cursor moves vertically.
    goal_column: Option<usize>,
    scroll: Point<Pixels>,
    scroll_lock: ScrollLock,
    /// Width of the widest line drawn so far. The text scrolls sideways this
    /// far whatever lines are on screen, so the view does not jump back when
    /// shorter lines scroll into it.
    widest_line: Pixels,
    /// Scroll the cursor into view on the next frame.
    autoscroll: bool,
    /// Scroll this offset into view on the next frame, wherever the cursor is.
    reveal: Option<usize>,
    highlights: Vec<Highlight>,
    next_highlight_id: u64,
    /// Closing brackets and quotes the editor added itself and the user has
    /// not moved away from. Typing one of them steps over it.
    auto_closers: Vec<Range<usize>>,
    /// Problems a language server found, in text order.
    diagnostics: Vec<Diagnostic>,
    completions: Option<intel::CompletionMenu>,
    /// Documentation on show: where the name it is about starts, and the text.
    hover: Option<(usize, SharedString)>,
    /// Counts down to asking for documentation once the pointer has come to rest.
    hover_timer: Option<gpui::Task<()>>,
    /// How the line could go on, as suggested by the AI: the offset it
    /// belongs at, which is the cursor, and the text.
    suggestion: Option<(usize, SharedString)>,
    /// The file as of the last commit, if it is in a git repository.
    git_base: Option<String>,
    /// The lines that differ from `git_base`, in order, and the version of
    /// the text they were worked out for.
    line_changes: Vec<(usize, LineChange)>,
    line_changes_version: Option<u64>,
    /// Search results to tint, in text order, and which of them is current.
    search_matches: Vec<Range<usize>>,
    active_search_match: Option<usize>,
    is_selecting: bool,
    scroll_drag: Option<ScrollDrag>,
    layout: Option<Layout>,
}

impl Editor {
    pub fn new(buffer: Buffer, cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            mode: Mode::Code,
            placeholder: SharedString::default(),
            masked: false,
            buffer,
            selected_range: 0..0,
            selection_reversed: false,
            marked_range: None,
            goal_column: None,
            scroll: point(px(0.), px(0.)),
            scroll_lock: ScrollLock::default(),
            widest_line: px(0.),
            autoscroll: false,
            reveal: None,
            highlights: Vec::new(),
            next_highlight_id: 0,
            auto_closers: Vec::new(),
            diagnostics: Vec::new(),
            completions: None,
            hover: None,
            hover_timer: None,
            suggestion: None,
            git_base: None,
            line_changes: Vec::new(),
            line_changes_version: None,
            search_matches: Vec::new(),
            active_search_match: None,
            is_selecting: false,
            scroll_drag: None,
            layout: None,
        }
    }

    /// An empty message box that emits [`EditorEvent::Submitted`] on Enter.
    pub fn prompt(placeholder: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        Self {
            mode: Mode::Prompt,
            placeholder: placeholder.into(),
            ..Self::new(Buffer::new(), cx)
        }
    }

    /// An empty one-line field. It emits [`EditorEvent`]s for Enter, Escape
    /// and the up and down keys instead of acting on them.
    pub fn line(placeholder: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        Self {
            mode: Mode::Line,
            placeholder: placeholder.into(),
            ..Self::new(Buffer::new(), cx)
        }
    }

    /// A one-line field for a secret: its text is not shown and cannot be
    /// copied out.
    pub fn secret(placeholder: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        Self {
            masked: true,
            ..Self::line(placeholder, cx)
        }
    }

    pub fn buffer(&self) -> &Buffer {
        &self.buffer
    }

    pub fn text(&self) -> String {
        self.buffer.text()
    }

    /// Replaces everything with `text` and selects it, so that typing
    /// replaces it again. For fields the editor fills in for the user.
    pub fn set_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.set_buffer(Buffer::from_text(text), cx);
        self.selected_range = 0..self.buffer.len();
    }

    /// Selects `range` and scrolls it into view.
    pub fn select_range(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        let end = range.end.min(self.buffer.len());
        self.selected_range = range.start.min(end)..end;
        self.selection_reversed = false;
        self.marked_range = None;
        self.goal_column = None;
        self.reveal = Some(self.selected_range.start);
        self.autoscroll = true;
        self.buffer.break_undo_group();
        cx.notify();
    }

    /// Puts the cursor on a one-based line and character column, clamped to
    /// the text, and scrolls there.
    pub fn go_to(&mut self, line: usize, column: usize, cx: &mut Context<Self>) {
        let line = line.clamp(1, self.buffer.line_count()) - 1;
        let text = self.buffer.line(line);
        let column = text
            .char_indices()
            .nth(column.saturating_sub(1))
            .map_or(text.len(), |(index, _)| index);
        let offset = self.buffer.line_start(line) + column;
        self.select_range(offset..offset, cx);
    }

    /// Tints search results. `matches` are in text order and `active` is the
    /// index of the current one.
    pub fn set_search_matches(
        &mut self,
        matches: Vec<Range<usize>>,
        active: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        self.search_matches = matches;
        self.active_search_match = active;
        cx.notify();
    }

    pub fn selected_range(&self) -> Range<usize> {
        self.selected_range.clone()
    }

    /// Replaces `range` with `text` as one undo step and selects nothing;
    /// the cursor ends up after the new text. For commands such as replace.
    pub fn replace(&mut self, range: Range<usize>, text: &str, cx: &mut Context<Self>) {
        self.buffer.break_undo_group();
        self.edit(range, text, cx);
        self.buffer.break_undo_group();
    }

    pub fn selected_text(&self) -> Option<String> {
        (!self.selected_range.is_empty()).then(|| self.buffer.slice(self.selected_range.clone()))
    }

    /// Replaces the edited text, e.g. after opening another file.
    pub fn set_buffer(&mut self, buffer: Buffer, cx: &mut Context<Self>) {
        self.buffer = buffer;
        self.selected_range = 0..0;
        self.selection_reversed = false;
        self.marked_range = None;
        self.goal_column = None;
        self.scroll = point(px(0.), px(0.));
        self.widest_line = px(0.);
        self.reveal = None;
        self.highlights.clear();
        self.auto_closers.clear();
        self.diagnostics.clear();
        self.completions = None;
        self.git_base = None;
        self.line_changes.clear();
        self.line_changes_version = None;
        self.search_matches.clear();
        self.active_search_match = None;
        self.layout = None;
        cx.notify();
    }

    /// Sets what the file is compared against for the change marks in the
    /// gutter: its text as of the last commit, or `None` for no marks.
    pub fn set_git_base(&mut self, base: Option<String>, cx: &mut Context<Self>) {
        self.git_base = base;
        self.line_changes_version = None;
        cx.notify();
    }

    /// The lines that differ from the last commit, as of the current text.
    pub(crate) fn line_changes(&mut self) -> &[(usize, LineChange)] {
        let version = self.buffer.version();
        if self.line_changes_version != Some(version) {
            self.line_changes = match &self.git_base {
                Some(base) => git::changed_lines(base, &self.buffer.text()),
                None => Vec::new(),
            };
            self.line_changes_version = Some(version);
        }
        &self.line_changes
    }

    /// The file was renamed or moved on disk; the tab goes with it.
    pub fn file_moved(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.buffer.moved_to(path);
        cx.notify();
    }

    /// Takes in the file as it is on disk now, after something else changed
    /// it. The view and the cursor stay where they were, as far as the new
    /// text allows; the undo history belongs to the old text and is dropped.
    pub fn reload(&mut self, buffer: Buffer, cx: &mut Context<Self>) {
        let position = self.buffer.offset_to_position(self.cursor());
        self.buffer = buffer;
        let line = position.line.min(self.buffer.line_count() - 1);
        let text = self.buffer.line(line);
        let mut column = position.column.min(text.len());
        while !text.is_char_boundary(column) {
            column -= 1;
        }
        let cursor = self.buffer.line_start(line) + column;
        self.selected_range = cursor..cursor;
        self.selection_reversed = false;
        self.marked_range = None;
        self.goal_column = None;
        self.highlights.clear();
        self.auto_closers.clear();
        self.diagnostics.clear();
        self.completions = None;
        self.search_matches.clear();
        self.active_search_match = None;
        cx.notify();
    }

    /// Replaces `range` with `text` on behalf of the AI: the new text is
    /// highlighted and scrolled into view, and the user's cursor stays on the
    /// text it was on. Returns an id for [`Self::highlight_range`]. The edit is
    /// its own undo step.
    pub fn apply_edit(&mut self, range: Range<usize>, text: &str, cx: &mut Context<Self>) -> u64 {
        self.buffer.break_undo_group();
        self.buffer.replace(range.clone(), text);
        self.buffer.break_undo_group();
        self.rebase_highlights(&range, text.len());
        self.selected_range = rebase(&self.selected_range, &range, text.len());
        self.marked_range = None;
        self.goal_column = None;

        let id = self.next_highlight_id;
        self.next_highlight_id += 1;
        self.highlights.push(Highlight {
            id,
            range: range.start..range.start + text.len(),
        });
        self.reveal = Some(range.start);
        cx.notify();
        id
    }

    /// Tints `range` without changing it, and returns an id that keeps
    /// answering where that text has moved to as the file is edited.
    pub fn mark(&mut self, range: Range<usize>, cx: &mut Context<Self>) -> u64 {
        let id = self.next_highlight_id;
        self.next_highlight_id += 1;
        self.highlights.push(Highlight { id, range });
        cx.notify();
        id
    }

    /// Where the text of an AI edit is now, if it has not been undone or deleted.
    pub fn highlight_range(&self, id: u64) -> Option<Range<usize>> {
        self.highlights
            .iter()
            .find(|highlight| highlight.id == id)
            .map(|highlight| highlight.range.clone())
    }

    pub fn remove_highlight(&mut self, id: u64, cx: &mut Context<Self>) {
        self.highlights.retain(|highlight| highlight.id != id);
        cx.notify();
    }

    pub fn clear_highlights(&mut self, cx: &mut Context<Self>) {
        self.highlights.clear();
        cx.notify();
    }

    /// Moves the highlights along with an edit. One the edit swallowed stays as
    /// an empty range: it draws nothing, and its id keeps answering.
    fn rebase_highlights(&mut self, edited: &Range<usize>, new_len: usize) {
        for highlight in &mut self.highlights {
            highlight.range = rebase(&highlight.range, edited, new_len);
        }
        // A closer that an edit reached into is no longer the editor's own.
        for closer in &mut self.auto_closers {
            *closer = rebase(closer, edited, new_len);
        }
        self.auto_closers.retain(|closer| !closer.is_empty());
        // Problems stay with their code until the server reports afresh.
        for diagnostic in &mut self.diagnostics {
            diagnostic.range = rebase(&diagnostic.range, edited, new_len);
        }
        self.diagnostics.retain(|diagnostic| !diagnostic.range.is_empty());
    }

    pub fn save(&mut self, cx: &mut Context<Self>) -> io::Result<()> {
        cx.notify();
        self.buffer.save()
    }

    pub fn save_as(&mut self, path: &Path, cx: &mut Context<Self>) -> io::Result<()> {
        cx.notify();
        self.buffer.save_as(path)
    }

    /// One-based line and character column of the cursor, for the status bar.
    pub fn cursor_line_and_column(&self) -> (usize, usize) {
        let position = self.buffer.offset_to_position(self.cursor());
        let text = self.buffer.line(position.line);
        let column = text[..position.column].chars().count();
        (position.line + 1, column + 1)
    }

    fn cursor(&self) -> usize {
        if self.selection_reversed {
            self.selected_range.start
        } else {
            self.selected_range.end
        }
    }

    fn move_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.selected_range = offset..offset;
        self.selection_reversed = false;
        self.after_cursor_move(cx);
    }

    fn select_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        if self.selection_reversed {
            self.selected_range.start = offset;
        } else {
            self.selected_range.end = offset;
        }
        if self.selected_range.end < self.selected_range.start {
            self.selection_reversed = !self.selection_reversed;
            self.selected_range = self.selected_range.end..self.selected_range.start;
        }
        self.after_cursor_move(cx);
    }

    fn after_cursor_move(&mut self, cx: &mut Context<Self>) {
        self.auto_closers.clear();
        self.completions = None;
        self.hover = None;
        self.suggestion = None;
        self.goal_column = None;
        self.autoscroll = true;
        self.buffer.break_undo_group();
        cx.notify();
    }

    fn motion(&mut self, motion: Motion, select: bool, cx: &mut Context<Self>) {
        let cursor = self.cursor();
        let collapse = !select && !self.selected_range.is_empty();
        let mut goal_column = None;
        let target = match motion {
            Motion::Left if collapse => self.selected_range.start,
            Motion::Right if collapse => self.selected_range.end,
            Motion::Left => self.buffer.previous_boundary(cursor),
            Motion::Right => self.buffer.next_boundary(cursor),
            Motion::WordLeft => self.buffer.previous_word_start(cursor),
            Motion::WordRight => self.buffer.next_word_end(cursor),
            Motion::LineStart => {
                let line = self.buffer.offset_to_position(cursor).line;
                self.buffer.line_start(line)
            }
            Motion::LineEnd => {
                let line = self.buffer.offset_to_position(cursor).line;
                self.buffer.line_end(line)
            }
            Motion::DocStart => 0,
            Motion::DocEnd => self.buffer.len(),
            Motion::Up | Motion::Down => {
                let (target, goal) = self.vertical_target(matches!(motion, Motion::Down));
                goal_column = Some(goal);
                target
            }
        };
        if select {
            self.select_to(target, cx);
        } else {
            self.move_to(target, cx);
        }
        self.goal_column = goal_column;
    }

    /// How the last frame split the text into rows, if the text is still the
    /// one it drew; otherwise one row per line, which is right for every
    /// editor that does not wrap and close enough for one frame in those
    /// that do.
    fn rows(&self) -> &Rows {
        const LINES: Rows = Rows::Lines;
        match &self.layout {
            Some(layout) if layout.version == self.buffer.version() => &layout.rows,
            _ => &LINES,
        }
    }

    /// The row an offset is shown in and its byte column in that row.
    fn row_position(&self, offset: usize) -> Position {
        let rows = self.rows();
        let line = rows.row_of(&self.buffer, offset);
        Position {
            line,
            column: offset - rows.range(&self.buffer, line).start,
        }
    }

    /// Offset one row above or below the cursor, and the visual column to keep.
    fn vertical_target(&self, down: bool) -> (usize, usize) {
        let rows = self.rows();
        let row_text = |row: usize| self.buffer.slice(rows.range(&self.buffer, row));
        let position = self.row_position(self.cursor());
        let goal = self
            .goal_column
            .unwrap_or_else(|| display::to_visual_column(&row_text(position.line), position.column));
        let row = if down {
            if position.line + 1 >= rows.count(&self.buffer) {
                return (self.buffer.len(), goal);
            }
            position.line + 1
        } else {
            if position.line == 0 {
                return (0, goal);
            }
            position.line - 1
        };
        let text = row_text(row);
        let mut column = display::from_visual_column(&text, goal);
        // The end of a wrapped row is where the next one starts, and the
        // cursor would show there; stay on this row instead.
        if column == text.len() && !rows.ends_line(row) {
            column = text.char_indices().next_back().map_or(0, |(index, _)| index);
        }
        (rows.range(&self.buffer, row).start + column, goal)
    }

    /// Replaces `range` with `text` and puts the cursor after the new text.
    fn edit(&mut self, range: Range<usize>, text: &str, cx: &mut Context<Self>) {
        // Pasted line breaks have no place in a one-line field.
        let flattened;
        let text = if self.mode == Mode::Line && text.contains(['\n', '\r']) {
            flattened = text.replace("\r\n", " ").replace(['\n', '\r'], " ");
            flattened.as_str()
        } else {
            text
        };
        // Whoever wants the completion menu to outlive an edit puts it back.
        self.completions = None;
        self.hover = None;
        // A suggestion survives the typing of its own first letters.
        self.suggestion = self.suggestion.take().and_then(|(offset, suggested)| {
            let rest = suggested.strip_prefix(text)?;
            let typed_it = range == (offset..offset) && !text.is_empty() && !rest.is_empty();
            typed_it.then(|| (offset + text.len(), rest.to_string().into()))
        });
        self.buffer.replace(range.clone(), text);
        self.rebase_highlights(&range, text.len());
        let cursor = range.start + text.len();
        self.selected_range = cursor..cursor;
        self.selection_reversed = false;
        self.marked_range = None;
        self.goal_column = None;
        self.autoscroll = true;
        cx.notify();
    }

    fn insert(&mut self, text: &str, cx: &mut Context<Self>) {
        self.edit(self.selected_range.clone(), text, cx);
    }

    fn backspace(&mut self, cx: &mut Context<Self>) {
        if self.backspace_pair(cx) {
            return;
        }
        let range = if self.selected_range.is_empty() {
            self.buffer.previous_boundary(self.cursor())..self.cursor()
        } else {
            self.selected_range.clone()
        };
        // Deleting a letter of the word being completed widens the menu again.
        let menu = self.completions.take();
        self.edit(range, "", cx);
        self.completions = menu;
        self.refit_completions();
    }

    fn delete(&mut self, cx: &mut Context<Self>) {
        let range = if self.selected_range.is_empty() {
            self.cursor()..self.buffer.next_boundary(self.cursor())
        } else {
            self.selected_range.clone()
        };
        self.edit(range, "", cx);
    }

    fn delete_word_left(&mut self, cx: &mut Context<Self>) {
        let range = if self.selected_range.is_empty() {
            self.buffer.previous_word_start(self.cursor())..self.cursor()
        } else {
            self.selected_range.clone()
        };
        self.edit(range, "", cx);
    }

    fn enter(&mut self, cx: &mut Context<Self>) {
        if self.has_completions() {
            return self.accept_completion(cx);
        }
        match self.mode {
            Mode::Code => self.newline_in_code(cx),
            Mode::Prompt | Mode::Line => cx.emit(EditorEvent::Submitted),
        }
    }

    fn line_break(&mut self, cx: &mut Context<Self>) {
        match self.mode {
            Mode::Code | Mode::Prompt => self.newline(cx),
            Mode::Line => cx.emit(EditorEvent::SubmittedBack),
        }
    }

    fn escape(&mut self, cx: &mut Context<Self>) {
        if self.has_completions() {
            return self.close_completions(cx);
        }
        if self.close_hover(cx) || self.close_suggestion(cx) {
            return;
        }
        match self.mode {
            // Escape in a file is for whoever shows it, e.g. to close a search bar.
            Mode::Code => {
                self.move_to(self.cursor(), cx);
                cx.emit(EditorEvent::Escaped);
            }
            Mode::Prompt | Mode::Line => cx.emit(EditorEvent::Escaped),
        }
    }

    /// Up and down: between lines, or in a one-line field a request to its owner.
    fn vertical(&mut self, down: bool, select: bool, cx: &mut Context<Self>) {
        if self.has_completions() && !select {
            return self.select_completion(down, cx);
        }
        match (&self.mode, down) {
            (Mode::Line, false) => cx.emit(EditorEvent::Previous),
            (Mode::Line, true) => cx.emit(EditorEvent::Next),
            (_, false) => self.motion(Motion::Up, select, cx),
            (_, true) => self.motion(Motion::Down, select, cx),
        }
    }

    /// Inserts a line break and repeats the current line's indentation.
    fn newline(&mut self, cx: &mut Context<Self>) {
        let position = self.buffer.offset_to_position(self.selected_range.start);
        let line = self.buffer.line(position.line);
        let indent: String = line[..position.column]
            .chars()
            .take_while(|ch| *ch == ' ' || *ch == '\t')
            .collect();
        self.insert(&format!("\n{indent}"), cx);
    }

    /// Inserts spaces up to the next tab stop.
    fn indent(&mut self, cx: &mut Context<Self>) {
        if self.has_completions() {
            return self.accept_completion(cx);
        }
        if self.accept_suggestion(cx) {
            return;
        }
        if self.mode == Mode::Line {
            cx.emit(EditorEvent::Tab);
            return;
        }
        if self.mode == Mode::Code && self.selection_spans_lines() {
            self.indent_lines(cx);
            return;
        }
        let position = self.buffer.offset_to_position(self.selected_range.start);
        let line = self.buffer.line(position.line);
        let visual = display::to_visual_column(&line, position.column);
        let width = display::TAB_SIZE - visual % display::TAB_SIZE;
        self.insert(&" ".repeat(width), cx);
    }

    fn select_all(&mut self, cx: &mut Context<Self>) {
        self.selected_range = 0..self.buffer.len();
        self.selection_reversed = false;
        self.buffer.break_undo_group();
        cx.notify();
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() && !self.masked {
            let text = self.buffer.slice(self.selected_range.clone());
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn cut(&mut self, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            self.copy(cx);
            self.buffer.break_undo_group();
            self.insert("", cx);
        }
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.buffer.break_undo_group();
            self.insert(&text, cx);
            self.buffer.break_undo_group();
        }
    }

    pub(crate) fn undo(&mut self, cx: &mut Context<Self>) {
        if let Some(cursor) = self.buffer.undo() {
            self.restore_cursor(cursor, cx);
        }
    }

    fn redo(&mut self, cx: &mut Context<Self>) {
        if let Some(cursor) = self.buffer.redo() {
            self.restore_cursor(cursor, cx);
        }
    }

    fn restore_cursor(&mut self, cursor: usize, cx: &mut Context<Self>) {
        // Undo and redo move text without saying where, so the highlights can no
        // longer be trusted to cover what the AI wrote.
        self.highlights.clear();
        self.auto_closers.clear();
        self.selected_range = cursor..cursor;
        self.selection_reversed = false;
        self.marked_range = None;
        self.goal_column = None;
        self.autoscroll = true;
        cx.notify();
    }

    fn on_mouse_down(&mut self, event: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let scrollbar = self.layout.as_ref().and_then(|layout| {
            let on_track = |bar: &&Scrollbar| bar.track.contains(&event.position);
            layout.scrollbars.iter().find(on_track)
        });
        if let Some(bar) = scrollbar {
            // Pressing the thumb takes hold of it where it was pressed; pressing
            // the track beside it brings the middle of the thumb under the pointer.
            let grab = if bar.thumb.contains(&event.position) {
                bar.along(event.position) - bar.along(bar.thumb.origin)
            } else {
                (bar.along(bar.thumb.bottom_right()) - bar.along(bar.thumb.origin)) / 2.
            };
            self.scroll_drag = Some(ScrollDrag {
                axis: bar.axis,
                grab,
            });
            self.drag_scrollbar(event.position, cx);
            return;
        }
        let offset = self.offset_for_point(event.position);
        // Cmd-click goes to where the name under the pointer is defined.
        if event.modifiers.platform && self.mode == Mode::Code {
            self.move_to(offset, cx);
            cx.emit(EditorEvent::DefinitionRequested);
            return;
        }
        if event.click_count >= 2 {
            self.select_by_click(offset, event.click_count, cx);
            return;
        }
        self.is_selecting = true;
        if event.modifiers.shift {
            self.select_to(offset, cx);
        } else {
            self.move_to(offset, cx);
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.is_selecting = false;
        if self.scroll_drag.take().is_some() {
            cx.notify();
        }
    }

    /// A mouse move anywhere in the window. A drag that began in the editor
    /// goes on when the pointer leaves it.
    fn on_mouse_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        if !self.is_selecting && self.scroll_drag.is_none() {
            if event.pressed_button.is_none() {
                self.pointer_moved(event.position, cx);
            }
            return;
        }
        if event.pressed_button != Some(MouseButton::Left) {
            // The button was released where the editor could not see it.
            self.is_selecting = false;
            self.scroll_drag = None;
            cx.notify();
        } else if self.scroll_drag.is_some() {
            self.drag_scrollbar(event.position, cx);
        } else {
            self.select_to(self.offset_for_point(event.position), cx);
        }
    }

    /// Scrolls so that the thumb being dragged follows the pointer.
    fn drag_scrollbar(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let (Some(drag), Some(layout)) = (&self.scroll_drag, &self.layout) else {
            return;
        };
        let Some(bar) = layout.scrollbars.iter().find(|bar| bar.axis == drag.axis) else {
            return;
        };
        let scroll = bar.scroll_for_thumb_at(bar.along(position) - drag.grab);
        match drag.axis {
            Axis::Vertical => self.scroll.y = scroll,
            Axis::Horizontal => self.scroll.x = scroll,
        }
        cx.notify();
    }

    fn on_scroll_wheel(
        &mut self,
        event: &ScrollWheelEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let line_height = self
            .layout
            .as_ref()
            .map_or(px(LINE_HEIGHT), |layout| layout.line_height);
        self.hover = None;
        let delta = self.scroll_lock.filter(
            event.delta.pixel_delta(line_height),
            matches!(event.touch_phase, TouchPhase::Started),
            Instant::now(),
        );
        // The upper bounds depend on the viewport and are applied while drawing.
        self.scroll.x = (self.scroll.x - delta.x).max(px(0.));
        self.scroll.y = (self.scroll.y - delta.y).max(px(0.));
        cx.notify();
    }

    /// Buffer offset under a window position, using the last drawn frame.
    fn offset_for_point(&self, position: Point<Pixels>) -> usize {
        let Some(layout) = self.layout.as_ref() else {
            return 0;
        };
        let row = ((position.y - layout.text_origin.y) / layout.line_height).floor();
        if row < 0. {
            return 0;
        }
        let line = row as usize;
        let rows = self.rows();
        if line >= rows.count(&self.buffer) {
            return self.buffer.len();
        }
        let range = rows.range(&self.buffer, line);
        let column = line
            .checked_sub(layout.first_line)
            .and_then(|index| layout.lines.get(index))
            .map_or(0, |shaped| {
                let display_column =
                    shaped.closest_index_for_x(position.x - layout.text_origin.x);
                display::from_display_column(&self.buffer.slice(range.clone()), display_column)
            });
        range.start + column
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.buffer.offset_to_utf16(range.start)..self.buffer.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range_utf16: &Range<usize>) -> Range<usize> {
        self.buffer.offset_from_utf16(range_utf16.start)
            ..self.buffer.offset_from_utf16(range_utf16.end)
    }
}

/// Byte offset in `text` of a UTF-16 code unit offset, clamped to the text.
fn utf16_to_byte(text: &str, offset_utf16: usize) -> usize {
    let mut units = 0;
    for (index, ch) in text.char_indices() {
        if units >= offset_utf16 {
            return index;
        }
        units += ch.len_utf16();
    }
    text.len()
}

impl EntityInputHandler for Editor {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.range_to_utf16(&range));
        Some(self.buffer.slice(range))
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: self.selection_reversed,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked_range
            .as_ref()
            .map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        self.marked_range = None;
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());
        // A single typed character may be a bracket or quote to pair up.
        let mut typed = new_text.chars();
        if let (None, None, Some(ch), None) =
            (&range_utf16, &self.marked_range, typed.next(), typed.next())
        {
            if self.type_paired(ch, cx) {
                return;
            }
        }
        let typing = range_utf16.is_none() && self.marked_range.is_none();
        let menu = self.completions.take();
        self.edit(range, new_text, cx);
        if typing {
            self.completions_after_typing(new_text, menu, cx);
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());
        self.edit(range.clone(), new_text, cx);
        if !new_text.is_empty() {
            self.marked_range = Some(range.start..range.start + new_text.len());
        }
        // The requested selection is relative to the start of the new text.
        if let Some(selected) = new_selected_range_utf16 {
            self.selected_range = range.start + utf16_to_byte(new_text, selected.start)
                ..range.start + utf16_to_byte(new_text, selected.end);
        }
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        _element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let layout = self.layout.as_ref()?;
        let range = self.range_from_utf16(&range_utf16);
        let position = self.row_position(range.start);
        let shaped = layout
            .lines
            .get(position.line.checked_sub(layout.first_line)?)?;
        let row = self.rows().range(&self.buffer, position.line);
        let text = self.buffer.slice(row.clone());
        let start_x = shaped.x_for_index(display::to_display_column(&text, position.column));
        // A range that continues on another row is reported up to this row's end.
        let end_column = (range.end - row.start).min(text.len());
        let end_x = shaped.x_for_index(display::to_display_column(&text, end_column));
        let top = layout.text_origin.y + layout.line_height * position.line as f32;
        Some(Bounds::from_corners(
            point(layout.text_origin.x + start_x, top),
            point(layout.text_origin.x + end_x, top + layout.line_height),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        self.layout.as_ref()?;
        Some(self.buffer.offset_to_utf16(self.offset_for_point(point)))
    }
}

impl EventEmitter<EditorEvent> for Editor {}

impl Focusable for Editor {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Editor {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let settings = Settings::get(cx);
        div()
            .key_context("Editor")
            .track_focus(&self.focus_handle)
            .size_full()
            .cursor(CursorStyle::IBeam)
            .font_family(settings.font_family.clone())
            .text_size(px(settings.font_size))
            .line_height(px(settings.line_height()))
            .text_color(rgb(TEXT))
            .on_action(cx.listener(|this, _: &Backspace, _, cx| this.backspace(cx)))
            .on_action(cx.listener(|this, _: &Delete, _, cx| this.delete(cx)))
            .on_action(cx.listener(|this, _: &DeleteWordLeft, _, cx| this.delete_word_left(cx)))
            .on_action(cx.listener(|this, _: &MoveLeft, _, cx| this.motion(Motion::Left, false, cx)))
            .on_action(cx.listener(|this, _: &MoveRight, _, cx| this.motion(Motion::Right, false, cx)))
            .on_action(cx.listener(|this, _: &MoveUp, _, cx| this.vertical(false, false, cx)))
            .on_action(cx.listener(|this, _: &MoveDown, _, cx| this.vertical(true, false, cx)))
            .on_action(cx.listener(|this, _: &MoveWordLeft, _, cx| this.motion(Motion::WordLeft, false, cx)))
            .on_action(cx.listener(|this, _: &MoveWordRight, _, cx| this.motion(Motion::WordRight, false, cx)))
            .on_action(cx.listener(|this, _: &MoveLineStart, _, cx| this.motion(Motion::LineStart, false, cx)))
            .on_action(cx.listener(|this, _: &MoveLineEnd, _, cx| this.motion(Motion::LineEnd, false, cx)))
            .on_action(cx.listener(|this, _: &MoveDocStart, _, cx| this.motion(Motion::DocStart, false, cx)))
            .on_action(cx.listener(|this, _: &MoveDocEnd, _, cx| this.motion(Motion::DocEnd, false, cx)))
            .on_action(cx.listener(|this, _: &SelectLeft, _, cx| this.motion(Motion::Left, true, cx)))
            .on_action(cx.listener(|this, _: &SelectRight, _, cx| this.motion(Motion::Right, true, cx)))
            .on_action(cx.listener(|this, _: &SelectUp, _, cx| this.vertical(false, true, cx)))
            .on_action(cx.listener(|this, _: &SelectDown, _, cx| this.vertical(true, true, cx)))
            .on_action(cx.listener(|this, _: &SelectWordLeft, _, cx| this.motion(Motion::WordLeft, true, cx)))
            .on_action(cx.listener(|this, _: &SelectWordRight, _, cx| this.motion(Motion::WordRight, true, cx)))
            .on_action(cx.listener(|this, _: &SelectLineStart, _, cx| this.motion(Motion::LineStart, true, cx)))
            .on_action(cx.listener(|this, _: &SelectLineEnd, _, cx| this.motion(Motion::LineEnd, true, cx)))
            .on_action(cx.listener(|this, _: &SelectDocStart, _, cx| this.motion(Motion::DocStart, true, cx)))
            .on_action(cx.listener(|this, _: &SelectDocEnd, _, cx| this.motion(Motion::DocEnd, true, cx)))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| this.select_all(cx)))
            .on_action(cx.listener(|this, _: &Newline, _, cx| this.enter(cx)))
            .on_action(cx.listener(|this, _: &LineBreak, _, cx| this.line_break(cx)))
            .on_action(cx.listener(|this, _: &Escape, _, cx| this.escape(cx)))
            .on_action(cx.listener(|this, _: &Indent, _, cx| this.indent(cx)))
            .on_action(cx.listener(|this, _: &Copy, _, cx| this.copy(cx)))
            .on_action(cx.listener(|this, _: &Cut, _, cx| this.cut(cx)))
            .on_action(cx.listener(|this, _: &Paste, _, cx| this.paste(cx)))
            .on_action(cx.listener(|this, _: &Undo, _, cx| this.undo(cx)))
            .on_action(cx.listener(|this, _: &Redo, _, cx| this.redo(cx)))
            .on_action(cx.listener(|this, _: &ToggleComment, _, cx| this.toggle_comment(cx)))
            .on_action(cx.listener(|this, _: &Outdent, _, cx| this.outdent(cx)))
            .on_action(cx.listener(|this, _: &MoveLineUp, _, cx| this.move_lines(false, cx)))
            .on_action(cx.listener(|this, _: &MoveLineDown, _, cx| this.move_lines(true, cx)))
            .on_action(cx.listener(|this, _: &DuplicateLine, _, cx| this.duplicate_lines(cx)))
            .on_action(cx.listener(|this, _: &DeleteLine, _, cx| this.delete_lines(cx)))
            .on_action(cx.listener(|this, _: &PageUp, _, cx| this.page(false, false, cx)))
            .on_action(cx.listener(|this, _: &PageDown, _, cx| this.page(true, false, cx)))
            .on_action(cx.listener(|this, _: &SelectPageUp, _, cx| this.page(false, true, cx)))
            .on_action(cx.listener(|this, _: &SelectPageDown, _, cx| this.page(true, true, cx)))
            .on_action(cx.listener(|this, _: &DeleteToLineStart, _, cx| this.delete_to_line_start(cx)))
            .on_action(cx.listener(|this, _: &DeleteWordRight, _, cx| this.delete_word_right(cx)))
            .on_action(cx.listener(|_, _: &GoToDefinition, _, cx| {
                cx.emit(EditorEvent::DefinitionRequested)
            }))
            .on_action(cx.listener(|this, _: &NextProblem, _, cx| this.go_to_problem(true, cx)))
            .on_action(cx.listener(|this, _: &PreviousProblem, _, cx| this.go_to_problem(false, cx)))
            .on_action(cx.listener(|_, _: &ShowCompletions, _, cx| {
                cx.emit(EditorEvent::CompletionRequested)
            }))
            .on_action(cx.listener(|this, _: &ShowHover, _, cx| {
                let cursor = this.cursor();
                cx.emit(EditorEvent::HoverRequested(cursor));
            }))
            .on_action(cx.listener(|_, _: &FormatDocument, _, cx| {
                cx.emit(EditorEvent::FormatRequested)
            }))
            .on_action(cx.listener(|_, _: &ShowCharacterPalette, window, _| {
                window.show_character_palette()
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_scroll_wheel(cx.listener(Self::on_scroll_wheel))
            .child(EditorElement { editor: cx.entity() })
    }
}

struct EditorElement {
    editor: Entity<Editor>,
}

struct PrepaintState {
    text_origin: Point<Pixels>,
    line_height: Pixels,
    rows: Rows,
    version: u64,
    first_line: usize,
    gutter_width: Pixels,
    lines: Vec<ShapedLine>,
    /// Shaped line numbers with the x position each one is drawn at.
    line_numbers: Vec<(ShapedLine, Pixels)>,
    /// Placeholder text, shaped only while a prompt editor is empty.
    placeholder: Option<ShapedLine>,
    background: u32,
    current_line: Option<PaintQuad>,
    /// Marks in the gutter on lines changed since the last commit.
    change_marks: Vec<PaintQuad>,
    highlights: Vec<PaintQuad>,
    selections: Vec<PaintQuad>,
    /// A suggested end of the line, and where it is drawn.
    ghost: Option<(ShapedLine, Point<Pixels>)>,
    cursor: Option<PaintQuad>,
    scrollbars: Vec<Scrollbar>,
    /// The scrollbar strips, over which the pointer is an arrow.
    scrollbar_hitboxes: Vec<Hitbox>,
    /// The axis of the scrollbar being dragged.
    dragged: Option<Axis>,
}

impl IntoElement for EditorElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for EditorElement {
    type RequestLayoutState = ();
    type PrepaintState = PrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let style = window.text_style();
        let font = style.font();
        let font_size = style.font_size.to_pixels(window.rem_size());
        let line_height = window.line_height();
        let text_system = window.text_system().clone();
        let run = |len: usize, color: Hsla| TextRun {
            len,
            font: font.clone(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let composing = UnderlineStyle {
            color: Some(style.color),
            thickness: px(1.),
            wavy: false,
        };
        let shape = |text: SharedString, runs: &[TextRun]| {
            if text.is_empty() {
                ShapedLine::default()
            } else {
                text_system.shape_line(text, font_size, runs, None)
            }
        };
        let cell_width = shape("0".into(), &[run(1, style.color)]).width;

        // A message box wraps its lines to its width; a file does not.
        let rows = {
            let editor = self.editor.read(cx);
            if editor.mode == Mode::Prompt {
                let width = bounds.size.width - px(SCROLLBAR_TRACK);
                Rows::wrapped(&editor.buffer, ((width / cell_width).floor() as usize).max(8))
            } else {
                Rows::Lines
            }
        };

        // Vertical scroll: follow the cursor if asked, then clamp to the text.
        let (scroll_y, max_y) = self.editor.update(cx, |editor, _| {
            // Brought up to date here, where the editor can be changed.
            editor.line_changes();
            if let Some(offset) = editor.reveal.take() {
                let top = line_height * rows.row_of(&editor.buffer, offset) as f32;
                let visible = editor.scroll.y..editor.scroll.y + bounds.size.height - line_height;
                if !visible.contains(&top) {
                    // Leave a third of the viewport above the revealed line for context.
                    editor.scroll.y = top - bounds.size.height * (1. / 3.);
                }
            }
            if editor.autoscroll {
                let line = rows.row_of(&editor.buffer, editor.cursor());
                let top = line_height * line as f32;
                let bottom = top + line_height;
                if top < editor.scroll.y {
                    editor.scroll.y = top;
                } else if bottom > editor.scroll.y + bounds.size.height {
                    editor.scroll.y = bottom - bounds.size.height;
                }
            }
            let line_count = rows.count(&editor.buffer);
            let max_y = match editor.mode {
                // A file can scroll until its last line reaches the top.
                Mode::Code => line_height * (line_count - 1) as f32,
                Mode::Prompt | Mode::Line => {
                    (line_height * line_count as f32 - bounds.size.height).max(px(0.))
                }
            };
            editor.scroll.y = editor.scroll.y.clamp(px(0.), max_y);
            (editor.scroll.y, max_y)
        });

        let editor = self.editor.read(cx);
        let buffer = &editor.buffer;
        // From here on a "line" is a row on screen, which in a file is a line.
        let line_count = rows.count(buffer);
        let cursor_row = rows.row_of(buffer, editor.cursor());
        let cursor = Position {
            line: cursor_row,
            column: editor.cursor() - rows.range(buffer, cursor_row).start,
        };
        let selection = editor.selected_range.clone();
        let focused = editor.focus_handle.is_focused(window);

        let first_line = (scroll_y / line_height).floor() as usize;
        let visible = (bounds.size.height / line_height).ceil() as usize + 1;
        let last_line = (first_line + visible).min(line_count);

        let is_code = editor.mode == Mode::Code;
        let digits = buffer.line_count().to_string().len().max(3);
        let gutter_width = if is_code {
            cell_width * (digits + 2) as f32
        } else {
            px(0.)
        };
        let text_width = bounds.size.width - gutter_width;

        // Syntax colours are looked up for the visible bytes only.
        let visible_start = rows.start(buffer, first_line);
        let tokens = buffer.tokens(visible_start..rows.start(buffer, last_line));

        let mut texts = Vec::with_capacity(last_line - first_line);
        let mut starts = Vec::with_capacity(last_line - first_line);
        let mut lines = Vec::with_capacity(last_line - first_line);
        let mut line_numbers = Vec::with_capacity(last_line - first_line);
        for line in first_line..last_line {
            let range = rows.range(buffer, line);
            let text = buffer.slice(range.clone());
            let start = range.start;
            let mut displayed = display::expand_tabs(&text).into_owned();
            if editor.masked {
                // One asterisk per byte, so that columns still line up with the text.
                displayed = "*".repeat(displayed.len());
            }
            let displayed: SharedString = displayed.into();

            // A run is a stretch of one syntax colour; text an input method
            // is composing is underlined as well.
            let line_tokens = tokens
                .as_ref()
                .map(|tokens| &tokens[start - visible_start..][..text.len()]);
            let marked = editor.marked_range.as_ref();
            // The problems on this line; where several overlap, the most
            // serious one gives the underline its colour.
            let line_end = start + text.len();
            let problems: Vec<&Diagnostic> = editor
                .diagnostics
                .iter()
                .filter(|problem| problem.range.start < line_end && problem.range.end > start)
                .collect();
            let runs: Vec<TextRun> = display::runs(&text, |column| {
                let offset = start + column;
                let token = line_tokens.map_or(Token::Plain, |tokens| tokens[column]);
                let is_marked = marked.is_some_and(|marked| marked.contains(&offset));
                let problem = problems
                    .iter()
                    .filter(|problem| problem.range.contains(&offset))
                    .map(|problem| problem.severity)
                    .min();
                (token, is_marked, problem)
            })
            .into_iter()
            .map(|(len, (token, is_marked, problem))| TextRun {
                underline: match problem {
                    _ if is_marked => Some(composing.clone()),
                    Some(severity) => Some(UnderlineStyle {
                        color: Some(rgb(severity.color()).into()),
                        thickness: px(1.),
                        wavy: true,
                    }),
                    None => None,
                },
                ..run(len, token.color().map_or(style.color, |color| rgb(color).into()))
            })
            .collect();
            lines.push(shape(displayed, &runs));

            if is_code {
                let color = if line == cursor.line {
                    rgb(ACTIVE_LINE_NUMBER)
                } else {
                    rgb(LINE_NUMBER)
                };
                let number: SharedString = (line + 1).to_string().into();
                let number = shape(number.clone(), &[run(number.len(), color.into())]);
                let x = bounds.left() + gutter_width - cell_width - number.width;
                line_numbers.push((number, x));
            }

            texts.push(text);
            starts.push(start);
        }

        // Horizontal position of a buffer column in a visible line.
        let x_for = |index: usize, column: usize| {
            lines[index].x_for_index(display::to_display_column(&texts[index], column))
        };
        let cursor_index = cursor
            .line
            .checked_sub(first_line)
            .filter(|index| *index < lines.len());
        let cursor_x = cursor_index.map(|index| x_for(index, cursor.column));

        // Horizontal scroll: follow the cursor if asked, then clamp to the widest line seen.
        let margin = cell_width * 2.;
        let mut scroll_x = editor.scroll.x;
        if let (true, Some(cursor_x)) = (editor.autoscroll, cursor_x) {
            if cursor_x < scroll_x {
                scroll_x = cursor_x;
            } else if cursor_x > scroll_x + text_width - margin {
                scroll_x = cursor_x - text_width + margin;
            }
        }
        let widest = lines
            .iter()
            .map(|line| line.width)
            .max()
            .unwrap_or(px(0.))
            .max(editor.widest_line);
        let max_x = (widest + margin - text_width).max(px(0.));
        scroll_x = scroll_x.clamp(px(0.), max_x);

        let text_origin = point(
            bounds.left() + gutter_width - scroll_x,
            bounds.top() - scroll_y,
        );
        let line_top = |line: usize| text_origin.y + line_height * line as f32;

        // Background rectangles covering a buffer range on the visible lines.
        let range_quads = |range: &Range<usize>, color: Rgba| {
            let mut quads = Vec::new();
            for index in 0..lines.len() {
                let start = starts[index];
                let end = start + texts[index].len();
                if range.start > end || range.end < start {
                    continue;
                }
                let from = x_for(index, range.start.max(start) - start);
                let mut to = x_for(index, range.end.min(end) - start);
                if range.end > end && rows.ends_line(first_line + index) {
                    // The range includes this line's line break.
                    to += cell_width;
                }
                if to > from {
                    let top = line_top(first_line + index);
                    quads.push(fill(
                        Bounds::from_corners(
                            point(text_origin.x + from, top),
                            point(text_origin.x + to, top + line_height),
                        ),
                        color,
                    ));
                }
            }
            quads
        };
        let highlights: Vec<PaintQuad> = editor
            .highlights
            .iter()
            .flat_map(|highlight| range_quads(&highlight.range, rgba(AI_EDIT)))
            .collect();
        // Search results are sorted, so the visible ones are found by bisection.
        let visible_end = rows.start(buffer, last_line);
        let first_match = editor
            .search_matches
            .partition_point(|range| range.end < visible_start);
        let search_quads: Vec<PaintQuad> = editor.search_matches[first_match..]
            .iter()
            .enumerate()
            .take_while(|(_, range)| range.start <= visible_end)
            .flat_map(|(index, range)| {
                let is_active = editor.active_search_match == Some(first_match + index);
                let color = if is_active { ACTIVE_SEARCH_MATCH } else { SEARCH_MATCH };
                range_quads(range, rgba(color))
            })
            .collect();
        let highlights: Vec<PaintQuad> = highlights.into_iter().chain(search_quads).collect();
        let selections = if selection.is_empty() {
            Vec::new()
        } else {
            range_quads(&selection, rgba(SELECTION))
        };

        let placeholder = (!is_code && buffer.len() == 0 && !editor.placeholder.is_empty())
            .then(|| {
                let text = editor.placeholder.clone();
                shape(text.clone(), &[run(text.len(), rgb(PLACEHOLDER).into())])
            });
        let background = if is_code {
            BACKGROUND
        } else {
            PROMPT_BACKGROUND
        };

        // A coloured strip at the left edge for each changed line on screen.
        let first_change = editor
            .line_changes
            .partition_point(|(line, _)| *line < first_line);
        let change_marks: Vec<PaintQuad> = editor.line_changes[first_change..]
            .iter()
            .take_while(|(line, _)| *line < last_line)
            .map(|(line, change)| {
                let top = line_top(*line);
                let (color, height, width) = match change {
                    LineChange::Added => (LINE_ADDED, line_height, px(3.)),
                    LineChange::Modified => (LINE_MODIFIED, line_height, px(3.)),
                    // Nothing of the removed lines is left to mark, so the
                    // mark sits on the seam where they were.
                    LineChange::RemovedAbove => (LINE_REMOVED, px(3.), px(8.)),
                };
                fill(Bounds::new(point(bounds.left(), top), size(width, height)), rgb(color))
            })
            .collect();

        let current_line = (is_code && selection.is_empty() && cursor_index.is_some()).then(|| {
            fill(
                Bounds::new(
                    point(bounds.left(), line_top(cursor.line)),
                    size(bounds.size.width, line_height),
                ),
                rgb(CURRENT_LINE),
            )
        });
        // A suggestion is drawn dim after the cursor, which is at the end of
        // its line, so nothing has to make room for it.
        let ghost = editor
            .suggestion
            .as_ref()
            .filter(|(offset, _)| *offset == editor.cursor())
            .zip(cursor_x)
            .map(|((_, text), cursor_x)| {
                let shaped = shape(text.clone(), &[run(text.len(), rgb(LINE_NUMBER).into())]);
                (shaped, point(text_origin.x + cursor_x, line_top(cursor.line)))
            });
        let cursor_quad = cursor_x.filter(|_| focused).map(|cursor_x| {
            fill(
                Bounds::new(
                    point(text_origin.x + cursor_x, line_top(cursor.line)),
                    size(px(2.), line_height),
                ),
                rgb(CURSOR),
            )
        });

        // The scrollbars lie over the text, along the right and bottom edges.
        let dragged = editor.scroll_drag.as_ref().map(|drag| drag.axis);
        let track = px(SCROLLBAR_TRACK);
        let mut scrollbars = Vec::new();
        scrollbars.extend(Scrollbar::new(
            Axis::Vertical,
            Bounds::new(
                point(bounds.right() - track, bounds.top()),
                size(track, bounds.size.height),
            ),
            bounds.size.height,
            scroll_y,
            max_y,
        ));
        if is_code {
            scrollbars.extend(Scrollbar::new(
                Axis::Horizontal,
                Bounds::new(
                    point(bounds.left() + gutter_width, bounds.bottom() - track),
                    size(text_width - track, track),
                ),
                text_width,
                scroll_x,
                max_x,
            ));
        }
        let scrollbar_hitboxes = scrollbars
            .iter()
            .map(|bar| window.insert_hitbox(bar.track, HitboxBehavior::Normal))
            .collect();

        let version = buffer.version();
        self.editor.update(cx, |editor, _| {
            editor.scroll.x = scroll_x;
            editor.widest_line = widest;
            editor.autoscroll = false;
        });

        PrepaintState {
            text_origin,
            line_height,
            rows,
            version,
            first_line,
            gutter_width,
            lines,
            line_numbers,
            placeholder,
            background,
            current_line,
            change_marks,
            highlights,
            selections,
            ghost,
            cursor: cursor_quad,
            scrollbars,
            scrollbar_hitboxes,
            dragged,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.editor.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.editor.clone()),
            cx,
        );

        let line_height = prepaint.line_height;
        let text_origin = prepaint.text_origin;
        let first_line = prepaint.first_line;
        let line_top = |index: usize| text_origin.y + line_height * (first_line + index) as f32;
        let text_bounds = Bounds::from_corners(
            point(bounds.left() + prepaint.gutter_width, bounds.top()),
            bounds.bottom_right(),
        );

        window.paint_quad(fill(bounds, rgb(prepaint.background)));
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            if let Some(current_line) = prepaint.current_line.take() {
                window.paint_quad(current_line);
            }
            for mark in prepaint.change_marks.drain(..) {
                window.paint_quad(mark);
            }
            // Painting a shaped line fails only if a glyph cannot be rasterized;
            // the rest of the frame is still worth drawing.
            for (index, (number, x)) in prepaint.line_numbers.iter().enumerate() {
                number
                    .paint(point(*x, line_top(index)), line_height, window, cx)
                    .ok();
            }
            // The text area has its own mask so scrolled text never covers the gutter.
            window.with_content_mask(Some(ContentMask { bounds: text_bounds }), |window| {
                for quad in prepaint.highlights.drain(..).chain(prepaint.selections.drain(..)) {
                    window.paint_quad(quad);
                }
                for (index, line) in prepaint.lines.iter().enumerate() {
                    line.paint(
                        point(text_origin.x, line_top(index)),
                        line_height,
                        window,
                        cx,
                    )
                    .ok();
                }
                if let Some(placeholder) = prepaint.placeholder.take() {
                    placeholder
                        .paint(point(text_origin.x, line_top(0)), line_height, window, cx)
                        .ok();
                }
                if let Some((ghost, origin)) = prepaint.ghost.take() {
                    ghost.paint(origin, line_height, window, cx).ok();
                }
                if let Some(cursor) = prepaint.cursor.take() {
                    window.paint_quad(cursor);
                }
            });
            for bar in &prepaint.scrollbars {
                let color = if prepaint.dragged == Some(bar.axis) {
                    SCROLLBAR_THUMB_DRAGGED
                } else {
                    SCROLLBAR_THUMB
                };
                let radius = px(SCROLLBAR_TRACK / 2. - SCROLLBAR_INSET);
                window.paint_quad(fill(bar.thumb, rgba(color)).corner_radii(radius));
            }
        });
        for hitbox in &prepaint.scrollbar_hitboxes {
            window.set_cursor_style(CursorStyle::Arrow, hitbox);
        }
        // Mouse moves are taken from the whole window, so that a drag begun in
        // the editor carries on outside it.
        let editor = self.editor.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
            if phase == DispatchPhase::Bubble {
                editor.update(cx, |editor, cx| editor.on_mouse_move(event, cx));
            }
        });

        let layout = Layout {
            text_origin,
            line_height,
            rows: std::mem::take(&mut prepaint.rows),
            version: prepaint.version,
            first_line,
            lines: std::mem::take(&mut prepaint.lines),
            scrollbars: std::mem::take(&mut prepaint.scrollbars),
            bounds,
        };
        self.editor.update(cx, |editor, _| {
            editor.layout = Some(layout);
        });
    }
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::*;

    /// The lengths of the shaped lines the last frame drew.
    fn drawn_lines(editor: &Entity<Editor>, cx: &mut TestAppContext) -> Vec<usize> {
        cx.run_until_parked();
        editor.read_with(cx, |editor, _| {
            let layout = editor.layout.as_ref().expect("the editor was not drawn");
            layout.lines.iter().map(|line| line.len).collect()
        })
    }

    #[test]
    fn a_scroll_gesture_stays_on_its_axis() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let delta = |x: f32, y: f32| point(px(x), px(y));
        let mut lock = ScrollLock::default();

        // A swipe down that wanders sideways scrolls only down.
        assert_eq!(lock.filter(delta(0., 0.), true, at(0)), delta(0., 0.));
        assert_eq!(lock.filter(delta(1., -8.), false, at(10)), delta(0., -8.));
        assert_eq!(lock.filter(delta(5., -4.), false, at(20)), delta(0., -4.));
        // Turning clearly sideways within the gesture changes the axis.
        assert_eq!(lock.filter(delta(12., -2.), false, at(30)), delta(12., 0.));
        assert_eq!(lock.filter(delta(3., 4.), false, at(40)), delta(3., 0.));
        // After a pause the next event picks the axis afresh.
        assert_eq!(lock.filter(delta(1., 3.), false, at(500)), delta(0., 3.));
        // So does a new touch, however soon it comes.
        assert_eq!(lock.filter(delta(-4., 1.), true, at(510)), delta(-4., 0.));
    }

    #[gpui::test]
    fn scrolling_down_keeps_the_sideways_position(cx: &mut TestAppContext) {
        let long = "x".repeat(2000);
        let text = format!("{long}\n{}", "short\n".repeat(400));
        let window = cx.add_window(|_, cx| Editor::new(Buffer::from_text(&text), cx));
        let editor = window.root(cx).unwrap();
        let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
        let mut scroll = |x: f32, y: f32, touch_phase: TouchPhase| {
            cx.simulate_event(ScrollWheelEvent {
                position: point(px(200.), px(200.)),
                delta: gpui::ScrollDelta::Pixels(point(px(x), px(y))),
                touch_phase,
                ..Default::default()
            });
            cx.run_until_parked();
            editor.read_with(&cx, |editor, _| (editor.scroll.x, editor.scroll.y))
        };
        // The first frame has measured the long line.
        scroll(0., 0., TouchPhase::Moved);

        // Sideways along the long first line.
        assert_eq!(scroll(-300., 10., TouchPhase::Started), (px(300.), px(0.)));
        // Then down to where every line is short: the sideways position stays.
        assert_eq!(scroll(-5., -900., TouchPhase::Started), (px(300.), px(900.)));
        assert_eq!(scroll(-5., -900., TouchPhase::Moved), (px(300.), px(1800.)));
        // Scrolling cannot leave the text.
        assert_eq!(scroll(40., 90000., TouchPhase::Started), (px(300.), px(0.)));
        assert_eq!(scroll(90000., 0., TouchPhase::Started), (px(0.), px(0.)));
    }

    #[test]
    fn a_scrollbar_thumb_shows_where_the_view_is() {
        let track = Bounds::new(point(px(500.), px(10.)), size(px(12.), px(400.)));
        let bar = |scroll: f32| {
            Scrollbar::new(Axis::Vertical, track, px(400.), px(scroll), px(1200.)).unwrap()
        };
        // A quarter of the content is on screen, so the thumb is a quarter of the track.
        assert_eq!(bar(0.).thumb, Bounds::new(point(px(502.), px(10.)), size(px(8.), px(100.))));
        assert_eq!(bar(600.).thumb.top(), px(160.));
        assert_eq!(bar(1200.).thumb.bottom(), track.bottom());
        // Dragging the thumb to a place scrolls to what that place stands for.
        assert_eq!(bar(0.).scroll_for_thumb_at(px(160.)), px(600.));
        assert_eq!(bar(0.).scroll_for_thumb_at(px(-50.)), px(0.));
        assert_eq!(bar(0.).scroll_for_thumb_at(px(9000.)), px(1200.));

        // However long the content, the thumb stays big enough to grab.
        let long = Scrollbar::new(Axis::Vertical, track, px(400.), px(0.), px(1e6)).unwrap();
        assert_eq!(long.thumb.size.height, px(SCROLLBAR_MIN_THUMB));
        // Content that fits has no scrollbar.
        assert_eq!(Scrollbar::new(Axis::Vertical, track, px(400.), px(0.), px(0.)), None);

        let track = Bounds::new(point(px(40.), px(388.)), size(px(300.), px(12.)));
        let bar = Scrollbar::new(Axis::Horizontal, track, px(300.), px(150.), px(300.)).unwrap();
        assert_eq!(bar.thumb, Bounds::new(point(px(115.), px(390.)), size(px(150.), px(8.))));
    }

    #[gpui::test]
    fn dragging_a_scrollbar_scrolls_the_text(cx: &mut TestAppContext) {
        let long = "x".repeat(2000);
        let text = format!("{long}\n{}", "short\n".repeat(400));
        let window = cx.add_window(|_, cx| Editor::new(Buffer::from_text(&text), cx));
        let editor = window.root(cx).unwrap();
        let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        let bars = editor.read_with(&cx, |editor, _| editor.layout.as_ref().unwrap().scrollbars.clone());
        let [vertical, horizontal] = &bars[..] else {
            panic!("expected two scrollbars, got {bars:?}");
        };
        assert_eq!((vertical.axis, horizontal.axis), (Axis::Vertical, Axis::Horizontal));
        let near = |actual: Pixels, expected: Pixels| (actual - expected).abs() < px(1.);
        let none = gpui::Modifiers::default();

        // Drag the vertical thumb half of the way down. The pointer strays
        // out of the scrollbar on the way and the drag carries on.
        let hold = vertical.thumb.center();
        let travel = vertical.track.size.height - vertical.thumb.size.height;
        cx.simulate_mouse_down(hold, MouseButton::Left, none);
        cx.simulate_mouse_move(
            point(hold.x - px(120.), hold.y + travel / 2.),
            MouseButton::Left,
            none,
        );
        cx.run_until_parked();
        editor.read_with(&cx, |editor, _| {
            assert!(near(editor.scroll.y, vertical.max_scroll / 2.), "{:?}", editor.scroll);
            // Taking hold of a scrollbar is not a click in the text.
            assert_eq!(editor.selected_range, 0..0);
            assert!(!editor.is_selecting);
        });
        cx.simulate_mouse_up(hold, MouseButton::Left, none);
        cx.simulate_mouse_move(point(hold.x, hold.y + travel), None, none);
        cx.run_until_parked();
        editor.read_with(&cx, |editor, _| {
            assert!(near(editor.scroll.y, vertical.max_scroll / 2.), "{:?}", editor.scroll);
        });

        // A press at the far end of the horizontal track scrolls all the way there.
        let end = point(horizontal.track.right() - px(1.), horizontal.track.center().y);
        cx.simulate_mouse_down(end, MouseButton::Left, none);
        cx.simulate_mouse_up(end, MouseButton::Left, none);
        cx.run_until_parked();
        editor.read_with(&cx, |editor, _| {
            assert!(near(editor.scroll.x, horizontal.max_scroll), "{:?}", editor.scroll);
        });
    }

    #[gpui::test]
    fn a_message_box_wraps_long_lines_and_moves_by_rows(cx: &mut TestAppContext) {
        cx.update(bind_keys);
        let window = cx.add_window(|window, cx| {
            let editor = Editor::prompt("Ask…", cx);
            window.focus(&editor.focus_handle);
            editor
        });
        let editor = window.root(cx).unwrap();
        let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
        // Narrow enough that the text cannot fit in one row.
        cx.simulate_resize(size(px(260.), px(200.)));
        let text = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu";
        editor.update(&mut cx, |editor, cx| editor.insert(text, cx));
        cx.run_until_parked();

        let rows = editor.read_with(&cx, |editor, _| {
            let Rows::Wrapped(rows) = editor.rows().clone() else {
                panic!("a message box should wrap");
            };
            rows
        });
        assert!(rows.len() > 1, "{rows:?}");
        // The rows cover the text without gaps, breaking after blanks.
        assert_eq!(rows[0].start, 0);
        assert_eq!(rows.last().unwrap().end, text.len());
        for pair in rows.windows(2) {
            assert_eq!(pair[0].end, pair[1].start);
            assert!(text[..pair[0].end].ends_with(' '));
        }
        // Every row was drawn, and none is wider than the box.
        let drawn = editor.read_with(&cx, |editor, _| {
            let layout = editor.layout.as_ref().unwrap();
            assert!(layout.lines.iter().all(|line| line.width <= px(260.)));
            layout.lines.len()
        });
        assert_eq!(drawn, rows.len());

        // Up from the end goes to the row above, not to the start of the text.
        let last = rows.len() - 1;
        cx.simulate_keystrokes("up");
        let cursor = editor.read_with(&cx, |editor, _| editor.cursor());
        assert!(rows[last - 1].contains(&cursor), "{cursor} not in {:?}", rows[last - 1]);
        cx.simulate_keystrokes("down");
        assert_eq!(editor.read_with(&cx, |editor, _| editor.cursor()), text.len());

        // A click lands in the row it was made on.
        let origin = editor.read_with(&cx, |editor, _| editor.layout.as_ref().unwrap().text_origin);
        cx.simulate_mouse_down(point(origin.x + px(1.), origin.y + px(30.)), MouseButton::Left, gpui::Modifiers::default());
        cx.simulate_mouse_up(point(origin.x + px(1.), origin.y + px(30.)), MouseButton::Left, gpui::Modifiers::default());
        assert_eq!(editor.read_with(&cx, |editor, _| editor.cursor()), rows[1].start);

        // A file keeps one row per line, however long the line.
        let file = cx.update(|_, cx| cx.new(|cx| Editor::new(Buffer::from_text(text), cx)));
        assert_eq!(file.read_with(&cx, |editor, _| editor.rows().clone()), Rows::Lines);
    }

    #[gpui::test]
    fn a_highlighted_file_is_drawn_through_its_edits(cx: &mut TestAppContext) {
        cx.update(bind_keys);
        let mut buffer = Buffer::new_file(Path::new("main.rs"));
        buffer.replace(0..0, "fn main() {\n\tlet s = \"привет\"; // hi\n}");
        assert_eq!(buffer.language_name(), Some("Rust"));
        let window = cx.add_window(|window, cx| {
            let editor = Editor::new(buffer, cx);
            window.focus(&editor.focus_handle);
            editor
        });
        let editor = window.root(cx).unwrap();
        // The tab is drawn as four cells, so the second line is longer on screen.
        assert_eq!(drawn_lines(&editor, cx), [11, 33, 1]);

        // Typing through the key bindings and through the input method.
        cx.simulate_keystrokes(window.into(), "cmd-down enter");
        window
            .update(cx, |editor, window, cx| {
                editor.replace_and_mark_text_in_range(None, "/* é", None, window, cx);
            })
            .unwrap();
        assert_eq!(drawn_lines(&editor, cx), [11, 33, 1, 5]);
        editor.read_with(cx, |editor, _| {
            assert_eq!(editor.buffer.text().lines().last(), Some("/* é"));
            assert_eq!(editor.buffer.tokens(0..2), Some(vec![Token::Keyword; 2]));
        });

        cx.simulate_keystrokes(window.into(), "cmd-z cmd-z cmd-z cmd-up");
        assert_eq!(drawn_lines(&editor, cx), [0]);
    }
}
