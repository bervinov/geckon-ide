//! The built-in terminal: a shell running in the project folder, shown in a
//! panel under the editor.
//!
//! The shell talks to a pseudo-terminal, and `alacritty_terminal` keeps the
//! grid of characters that results. This file starts the shell, draws the
//! grid, and turns key presses into the bytes a terminal sends.

use std::borrow::Cow;
use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use alacritty_terminal::event::{Event as TermEvent, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point as GridPoint, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::tty;
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Rgb};
use futures::StreamExt;
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use gpui::{
    App, Bounds, ClipboardItem, Context, ElementId, EventEmitter, FocusHandle, Focusable, FontWeight,
    GlobalElementId, KeyBinding, KeyDownEvent, Keystroke, LayoutId, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point, ScrollWheelEvent, ShapedLine,
    SharedString, Size, Style, Task, TextRun, UnderlineStyle, Window, actions, div, fill, point,
    prelude::*, px, relative, size,
};
use crate::theme::{self, Role, rgb, rgba};

use crate::settings::Settings;

const BACKGROUND: Role = Role::TerminalBackground;
const FOREGROUND: Role = Role::TerminalForeground;
const CURSOR: Role = Role::TerminalCursor;
const CURSOR_UNFOCUSED: Role = Role::TerminalCursorUnfocused;
const SELECTION: Role = Role::TerminalSelection;

/// A colour of the theme in force, as the terminal counts colours.
fn themed(role: Role) -> Rgb {
    let (r, g, b) = role.channels();
    Rgb { r, g, b }
}

/// How many lines of output are kept to scroll back through.
const HISTORY_LINES: usize = 10_000;

actions!(terminal, [Copy, Paste, Clear]);

pub fn bind_keys(cx: &mut App) {
    let context = Some("Terminal");
    cx.bind_keys([
        KeyBinding::new("cmd-c", Copy, context),
        KeyBinding::new("cmd-v", Paste, context),
        KeyBinding::new("cmd-k", Clear, context),
    ]);
}

/// Passes what the terminal reports on to the main thread.
#[derive(Clone)]
struct Listener(UnboundedSender<TermEvent>);

impl EventListener for Listener {
    fn send_event(&self, event: TermEvent) {
        self.0.unbounded_send(event).ok();
    }
}

/// The size of the grid in characters.
#[derive(Clone, Copy, Debug, PartialEq)]
struct GridSize {
    columns: usize,
    lines: usize,
}

impl Dimensions for GridSize {
    fn total_lines(&self) -> usize {
        self.lines
    }

    fn screen_lines(&self) -> usize {
        self.lines
    }

    fn columns(&self) -> usize {
        self.columns
    }
}

impl GridSize {
    fn window_size(self, cell: Size<Pixels>) -> WindowSize {
        WindowSize {
            num_lines: self.lines as u16,
            num_cols: self.columns as u16,
            cell_width: f32::from(cell.width) as u16,
            cell_height: f32::from(cell.height) as u16,
        }
    }
}

/// A shell that has been started, before it has a view.
pub struct Started {
    term: Arc<FairMutex<Term<Listener>>>,
    pty: EventLoopSender,
    events: UnboundedReceiver<TermEvent>,
    size: GridSize,
}

/// Starts `program` in `folder`, attached to a new pseudo-terminal.
pub fn start(program: &str, args: &[&str], folder: Option<PathBuf>) -> io::Result<Started> {
    // A common size to start from; the first frame fits it to the panel.
    let grid = GridSize {
        columns: 80,
        lines: 24,
    };
    let cell = size(px(8.), px(16.));
    let options = tty::Options {
        shell: Some(tty::Shell::new(
            program.to_string(),
            args.iter().map(|arg| arg.to_string()).collect(),
        )),
        working_directory: folder,
        drain_on_exit: true,
        // What programs look at to learn what the terminal can do.
        env: HashMap::from([
            ("TERM".to_string(), "xterm-256color".to_string()),
            ("COLORTERM".to_string(), "truecolor".to_string()),
        ]),
    };
    let pty = tty::new(&options, grid.window_size(cell), 0)?;
    let (sender, events) = unbounded();
    let listener = Listener(sender);
    let config = Config {
        scrolling_history: HISTORY_LINES,
        ..Config::default()
    };
    let term = Arc::new(FairMutex::new(Term::new(config, &grid, listener.clone())));
    let event_loop = EventLoop::new(term.clone(), listener, pty, options.drain_on_exit, false)?;
    let pty = event_loop.channel();
    event_loop.spawn();
    Ok(Started {
        term,
        pty,
        events,
        size: grid,
    })
}

/// Starts the user's login shell, so that it is set up as in any terminal.
pub fn start_shell(folder: Option<PathBuf>) -> io::Result<Started> {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".to_string());
    start(&shell, &["-l"], folder)
}

pub enum TerminalEvent {
    /// The shell has ended.
    Exited,
}

/// Where the last frame drew the grid, for finding the cell under the pointer.
#[derive(Clone, Copy)]
struct Layout {
    origin: Point<Pixels>,
    cell: Size<Pixels>,
}

pub struct Terminal {
    focus_handle: FocusHandle,
    term: Arc<FairMutex<Term<Listener>>>,
    pty: EventLoopSender,
    size: GridSize,
    exited: bool,
    layout: Option<Layout>,
    is_selecting: bool,
    /// Scrolling that has not added up to a whole line yet.
    scroll_remainder: f32,
    _events: Task<()>,
}

impl Terminal {
    pub fn new(started: Started, cx: &mut Context<Self>) -> Self {
        let mut events = started.events;
        let reader = cx.spawn(async move |this, cx| {
            while let Some(event) = events.next().await {
                if this.update(cx, |this, cx| this.on_event(event, cx)).is_err() {
                    break;
                }
            }
        });
        Self {
            focus_handle: cx.focus_handle(),
            term: started.term,
            pty: started.pty,
            size: started.size,
            exited: false,
            layout: None,
            is_selecting: false,
            scroll_remainder: 0.,
            _events: reader,
        }
    }

    fn on_event(&mut self, event: TermEvent, cx: &mut Context<Self>) {
        match event {
            TermEvent::Wakeup | TermEvent::MouseCursorDirty | TermEvent::CursorBlinkingChange => {}
            // The terminal answers a question a program asked of it.
            TermEvent::PtyWrite(text) => self.send(text.into_bytes()),
            TermEvent::ColorRequest(index, format) => {
                let color = self.term.lock().colors()[index].unwrap_or_else(|| indexed(index));
                self.send(format(color).into_bytes());
            }
            TermEvent::TextAreaSizeRequest(format) => {
                let cell = self.layout.map_or(size(px(8.), px(16.)), |layout| layout.cell);
                self.send(format(self.size.window_size(cell)).into_bytes());
            }
            TermEvent::ClipboardStore(_, text) => cx.write_to_clipboard(ClipboardItem::new_string(text)),
            TermEvent::ClipboardLoad(_, format) => {
                let text = cx.read_from_clipboard().and_then(|item| item.text()).unwrap_or_default();
                self.send(format(&text).into_bytes());
            }
            TermEvent::Exit | TermEvent::ChildExit(_) => {
                if !self.exited {
                    self.exited = true;
                    cx.emit(TerminalEvent::Exited);
                }
            }
            TermEvent::Title(_) | TermEvent::ResetTitle | TermEvent::Bell => {}
        }
        cx.notify();
    }

    /// Sends bytes to the shell as if they were typed.
    fn send(&self, bytes: impl Into<Cow<'static, [u8]>>) {
        let bytes = bytes.into();
        if !bytes.is_empty() {
            self.pty.send(Msg::Input(bytes)).ok();
        }
    }

    /// Types `text` into the shell.
    #[cfg(test)]
    pub fn send_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.typed(text.as_bytes().to_vec(), cx);
    }

    /// Input from the user: it goes to the shell, and the view returns to
    /// the prompt.
    fn typed(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        {
            let mut term = self.term.lock();
            term.scroll_display(Scroll::Bottom);
            term.selection = None;
        }
        self.send(bytes);
        cx.notify();
    }

    /// Fits the grid to the room there is, and tells the shell.
    fn resize(&mut self, wanted: GridSize, cell: Size<Pixels>) {
        if wanted != self.size {
            self.size = wanted;
            self.term.lock().resize(wanted);
            self.pty.send(Msg::Resize(wanted.window_size(cell))).ok();
        }
    }

    /// The characters on screen, line by line, without trailing blanks.
    #[cfg(test)]
    pub fn text(&self) -> String {
        let term = self.term.lock();
        let content = term.renderable_content();
        let mut lines = vec![String::new(); self.size.lines];
        for cell in content.display_iter {
            let line = cell.point.line.0 + content.display_offset as i32;
            if let Some(text) = usize::try_from(line).ok().and_then(|line| lines.get_mut(line)) {
                if !cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                    text.push(cell.c);
                }
            }
        }
        let lines: Vec<&str> = lines.iter().map(|line| line.trim_end()).collect();
        lines.join("\n").trim_end().to_string()
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let app_cursor = self.term.lock().mode().contains(TermMode::APP_CURSOR);
        if let Some(bytes) = key_bytes(&event.keystroke, app_cursor) {
            cx.stop_propagation();
            self.typed(bytes, cx);
        }
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        let selected = self.term.lock().selection_to_string();
        if let Some(text) = selected.filter(|text| !text.is_empty()) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return;
        };
        let bracketed = self.term.lock().mode().contains(TermMode::BRACKETED_PASTE);
        self.typed(pasted_bytes(&text, bracketed), cx);
    }

    /// The cell under a window position, and which half of it.
    fn cell_at(&self, position: Point<Pixels>) -> Option<(GridPoint, Side)> {
        let layout = self.layout?;
        let across = ((position.x - layout.origin.x) / layout.cell.width).max(0.);
        let down = ((position.y - layout.origin.y) / layout.cell.height).max(0.);
        let column = (across as usize).min(self.size.columns.saturating_sub(1));
        let line = (down as usize).min(self.size.lines.saturating_sub(1));
        let side = if across.fract() < 0.5 { Side::Left } else { Side::Right };
        let offset = self.term.lock().grid().display_offset() as i32;
        Some((GridPoint::new(Line(line as i32 - offset), Column(column)), side))
    }

    fn on_mouse_down(&mut self, event: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some((cell, side)) = self.cell_at(event.position) else {
            return;
        };
        // One click starts a selection by characters, two by words, three by lines.
        let kind = match event.click_count {
            0 | 1 => SelectionType::Simple,
            2 => SelectionType::Semantic,
            _ => SelectionType::Lines,
        };
        self.term.lock().selection = Some(Selection::new(kind, cell, side));
        self.is_selecting = true;
        cx.notify();
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !self.is_selecting {
            return;
        }
        if event.pressed_button != Some(MouseButton::Left) {
            self.is_selecting = false;
            return;
        }
        if let Some((cell, side)) = self.cell_at(event.position) {
            if let Some(selection) = self.term.lock().selection.as_mut() {
                selection.update(cell, side);
            }
            cx.notify();
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.is_selecting = false;
        // A click that selected nothing leaves no selection behind.
        let mut term = self.term.lock();
        if term.selection_to_string().is_none_or(|text| text.is_empty()) {
            term.selection = None;
        }
        drop(term);
        cx.notify();
    }

    fn on_scroll_wheel(&mut self, event: &ScrollWheelEvent, _: &mut Window, cx: &mut Context<Self>) {
        let line_height = self.layout.map_or(px(16.), |layout| layout.cell.height);
        let moved = event.delta.pixel_delta(line_height).y / line_height + self.scroll_remainder;
        let lines = moved.trunc();
        self.scroll_remainder = moved - lines;
        if lines == 0. {
            return;
        }
        let mut term = self.term.lock();
        if term.mode().contains(TermMode::ALT_SCREEN) {
            // A full-screen program has no history to scroll; it gets arrow
            // keys instead, which is what pagers and editors expect.
            let arrow: &[u8] = if lines > 0. { b"\x1bOA" } else { b"\x1bOB" };
            let keys = arrow.repeat(lines.abs() as usize);
            drop(term);
            self.send(keys);
        } else {
            term.scroll_display(Scroll::Delta(lines as i32));
        }
        cx.notify();
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        // Ends the reading thread, which hangs up on the shell.
        self.pty.send(Msg::Shutdown).ok();
    }
}

impl EventEmitter<TerminalEvent> for Terminal {}

impl Focusable for Terminal {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// The bytes a terminal sends for a key, or `None` for a key that is not the
/// terminal's to handle, such as a shortcut of the app. `app_cursor` is the
/// mode full-screen programs switch on to get the arrow keys in another form.
fn key_bytes(keystroke: &Keystroke, app_cursor: bool) -> Option<Vec<u8>> {
    let modifiers = &keystroke.modifiers;
    if modifiers.platform {
        return None;
    }
    let key = keystroke.key.as_str();
    // Shift, Alt and Control held with a cursor key are sent as a number.
    let held = 1 + u8::from(modifiers.shift) + 2 * u8::from(modifiers.alt) + 4 * u8::from(modifiers.control);
    let cursor_key = |letter: char| -> Vec<u8> {
        if held > 1 {
            format!("\x1b[1;{held}{letter}").into_bytes()
        } else if app_cursor {
            format!("\x1bO{letter}").into_bytes()
        } else {
            format!("\x1b[{letter}").into_bytes()
        }
    };
    let function_key = |number: u8| -> Vec<u8> { format!("\x1b[{number}~").into_bytes() };
    let named: Option<Vec<u8>> = match key {
        "enter" => Some(b"\r".to_vec()),
        "tab" if modifiers.shift => Some(b"\x1b[Z".to_vec()),
        "tab" => Some(b"\t".to_vec()),
        "backspace" if modifiers.alt => Some(b"\x1b\x7f".to_vec()),
        "backspace" => Some(b"\x7f".to_vec()),
        "escape" => Some(b"\x1b".to_vec()),
        "space" if modifiers.control => Some(vec![0]),
        // Alt with the arrows moves by words, as in the macOS Terminal.
        "left" if modifiers.alt && held == 3 => Some(b"\x1bb".to_vec()),
        "right" if modifiers.alt && held == 3 => Some(b"\x1bf".to_vec()),
        "up" => Some(cursor_key('A')),
        "down" => Some(cursor_key('B')),
        "right" => Some(cursor_key('C')),
        "left" => Some(cursor_key('D')),
        "home" => Some(cursor_key('H')),
        "end" => Some(cursor_key('F')),
        "insert" => Some(function_key(2)),
        "delete" => Some(function_key(3)),
        "pageup" => Some(function_key(5)),
        "pagedown" => Some(function_key(6)),
        "f1" => Some(b"\x1bOP".to_vec()),
        "f2" => Some(b"\x1bOQ".to_vec()),
        "f3" => Some(b"\x1bOR".to_vec()),
        "f4" => Some(b"\x1bOS".to_vec()),
        "f5" => Some(function_key(15)),
        "f6" => Some(function_key(17)),
        "f7" => Some(function_key(18)),
        "f8" => Some(function_key(19)),
        "f9" => Some(function_key(20)),
        "f10" => Some(function_key(21)),
        "f11" => Some(function_key(23)),
        "f12" => Some(function_key(24)),
        _ => None,
    };
    if named.is_some() {
        return named;
    }
    if modifiers.control {
        // Control with a letter is the letter's place in the alphabet.
        let code = match key.as_bytes() {
            [letter @ b'a'..=b'z'] => Some(letter - b'a' + 1),
            [b'['] => Some(0x1b),
            [b'\\'] => Some(0x1c),
            [b']'] => Some(0x1d),
            [b'6'] => Some(0x1e),
            [b'-'] => Some(0x1f),
            [b'2'] => Some(0),
            _ => None,
        };
        return code.map(|code| vec![code]);
    }
    // Anything else is text, in whatever the keyboard layout made of it.
    keystroke.key_char.as_ref().map(|typed| typed.as_bytes().to_vec())
}

/// Dropped files as they are written on a command line: each path in
/// single quotes if it has anything in it a shell would take to mean
/// something, a blank after each.
fn dropped_paths(paths: &[std::path::PathBuf]) -> String {
    let plain = |ch: char| ch.is_alphanumeric() || "/._-+,:@%".contains(ch);
    let mut line = String::new();
    for path in paths {
        let path = path.to_string_lossy();
        if !path.is_empty() && path.chars().all(plain) {
            line.push_str(&path);
        } else {
            line.push('\'');
            line.push_str(&path.replace('\'', "'\\''"));
            line.push('\'');
        }
        line.push(' ');
    }
    line
}

/// What pasting `text` sends. A program that asked for "bracketed paste" is
/// told where the paste starts and ends, so it does not run it line by line.
fn pasted_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    if bracketed {
        // An escape character in the text could end the paste early.
        let safe = text.replace('\x1b', "");
        format!("\x1b[200~{safe}\x1b[201~").into_bytes()
    } else {
        text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }
}

/// A colour made fainter: a third of the way to the ground it is on, which
/// is towards black in the dark theme and towards white in the light one.
fn dim(color: Rgb) -> Rgb {
    let fainter = |value: u8| match theme::current() {
        theme::Theme::Dark => (u16::from(value) * 2 / 3) as u8,
        theme::Theme::Light => (u16::from(value) * 2 / 3 + 85) as u8,
    };
    Rgb {
        r: fainter(color.r),
        g: fainter(color.g),
        b: fainter(color.b),
    }
}

/// The colour with a number, as in the 256-colour palette terminals share,
/// or one of the special colours numbered after it.
fn indexed(index: usize) -> Rgb {
    match index {
        // The sixteen colours programs ask for by name.
        0..=15 => themed(Role::ANSI[index]),
        // A cube of six levels each of red, green and blue.
        16..=231 => {
            let level = |step: usize| if step == 0 { 0 } else { (55 + 40 * step) as u8 };
            let cube = index - 16;
            Rgb {
                r: level(cube / 36),
                g: level(cube / 6 % 6),
                b: level(cube % 6),
            }
        }
        // Twenty-four greys.
        232..=255 => {
            let grey = (8 + 10 * (index - 232)) as u8;
            Rgb { r: grey, g: grey, b: grey }
        }
        index if index == NamedColor::Background as usize => themed(BACKGROUND),
        index if index == NamedColor::Cursor as usize => themed(Role::Cursor),
        index if (NamedColor::DimBlack as usize..=NamedColor::DimWhite as usize).contains(&index) => {
            dim(themed(Role::ANSI[index - NamedColor::DimBlack as usize]))
        }
        index if index == NamedColor::DimForeground as usize => dim(themed(FOREGROUND)),
        _ => themed(FOREGROUND),
    }
}

/// The colour a cell asks for, with whatever the running program redefined.
fn resolve(color: Color, colors: &Colors) -> Rgb {
    match color {
        Color::Spec(rgb) => rgb,
        Color::Named(name) => colors[name].unwrap_or_else(|| indexed(name as usize)),
        Color::Indexed(index) => colors[index as usize].unwrap_or_else(|| indexed(index as usize)),
    }
}

fn hsla(color: Rgb) -> gpui::Hsla {
    gpui::rgb((u32::from(color.r) << 16) | (u32::from(color.g) << 8) | u32::from(color.b)).into()
}

impl Render for Terminal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let settings = Settings::get(cx);
        div()
            .key_context("Terminal")
            .track_focus(&self.focus_handle)
            .size_full()
            .font_family(settings.font_family.clone())
            .text_size(px(settings.font_size))
            .line_height(px(settings.line_height()))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_action(cx.listener(|this, _: &Copy, _, cx| this.copy(cx)))
            .on_action(cx.listener(|this, _: &Paste, _, cx| this.paste(cx)))
            // Control-L, which shells take as "clear the screen".
            .on_action(cx.listener(|this, _: &Clear, _, cx| this.typed(vec![0x0c], cx)))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_scroll_wheel(cx.listener(Self::on_scroll_wheel))
            // Files dropped here are named on the command line, as other
            // terminals do, and not opened.
            .on_drop(cx.listener(|this, dropped: &gpui::ExternalPaths, window, cx| {
                let bracketed = this.term.lock().mode().contains(TermMode::BRACKETED_PASTE);
                this.typed(pasted_bytes(&dropped_paths(dropped.paths()), bracketed), cx);
                window.focus(&this.focus_handle);
            }))
            .child(TerminalElement {
                terminal: cx.entity(),
            })
    }
}

struct TerminalElement {
    terminal: gpui::Entity<Terminal>,
}

/// A stretch of text in one style, placed by the column it starts in.
struct Piece {
    line: usize,
    column: usize,
    text: String,
    color: Rgb,
    bold: bool,
    underlined: bool,
}

struct Frame {
    line_height: Pixels,
    backgrounds: Vec<PaintQuad>,
    text: Vec<(ShapedLine, Point<Pixels>)>,
    cursor: Option<PaintQuad>,
}

impl IntoElement for TerminalElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for TerminalElement {
    type RequestLayoutState = ();
    type PrepaintState = Frame;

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
        let bold = gpui::Font {
            weight: FontWeight::BOLD,
            ..font.clone()
        };
        let font_size = style.font_size.to_pixels(window.rem_size());
        let line_height = window.line_height();
        let text_system = window.text_system().clone();
        let shape = |text: SharedString, run: TextRun| text_system.shape_line(text, font_size, &[run], None);
        let plain = |len: usize| TextRun {
            len,
            font: font.clone(),
            color: rgb(FOREGROUND).into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let cell = size(shape("0".into(), plain(1)).width.max(px(1.)), line_height);
        // A little room on the left, so that text does not touch the edge.
        let origin = point(bounds.left() + px(8.), bounds.top() + px(4.));
        let wanted = GridSize {
            columns: (((bounds.right() - origin.x) / cell.width).floor() as usize).max(2),
            lines: (((bounds.bottom() - origin.y) / cell.height).floor() as usize).max(1),
        };
        let focused = self.terminal.update(cx, |terminal, _| {
            terminal.resize(wanted, cell);
            terminal.layout = Some(Layout { origin, cell });
            terminal.focus_handle.is_focused(window)
        });

        // Read the grid while holding its lock, and shape the text after.
        let mut pieces: Vec<Piece> = Vec::new();
        let mut backgrounds = Vec::new();
        let cursor;
        {
            let term = self.terminal.read(cx).term.clone();
            let term = term.lock();
            let content = term.renderable_content();
            let offset = content.display_offset as i32;
            let place = |line: usize, column: usize| {
                point(
                    origin.x + cell.width * column as f32,
                    origin.y + cell.height * line as f32,
                )
            };
            for indexed in content.display_iter {
                let Ok(line) = usize::try_from(indexed.point.line.0 + offset) else {
                    continue;
                };
                let column = indexed.point.column.0;
                if line >= wanted.lines || indexed.flags.contains(Flags::WIDE_CHAR_SPACER) {
                    continue;
                }
                let mut foreground = resolve(indexed.fg, content.colors);
                let mut background = resolve(indexed.bg, content.colors);
                if indexed.flags.contains(Flags::INVERSE) {
                    std::mem::swap(&mut foreground, &mut background);
                }
                if indexed.flags.contains(Flags::DIM) {
                    foreground = dim(foreground);
                }
                if content.selection.is_some_and(|selection| selection.contains(indexed.point)) {
                    background = themed(SELECTION);
                }
                let is_wide = indexed.flags.contains(Flags::WIDE_CHAR);
                if background != themed(BACKGROUND) {
                    let width = cell.width * if is_wide { 2. } else { 1. };
                    backgrounds.push(fill(Bounds::new(place(line, column), size(width, cell.height)), hsla(background)));
                }
                let ch = if indexed.flags.contains(Flags::HIDDEN) { ' ' } else { indexed.c };
                let is_bold = indexed.flags.contains(Flags::BOLD);
                let is_underlined = indexed.flags.contains(Flags::UNDERLINE);
                // Text in one style runs on as one piece. A character from
                // outside ASCII may come from another font with another
                // width, so it stands alone, placed by its own column.
                let continues = pieces.last().is_some_and(|piece| {
                    piece.line == line
                        && piece.column + piece.text.len() == column
                        && piece.text.is_ascii()
                        && ch.is_ascii()
                        && piece.color == foreground
                        && piece.bold == is_bold
                        && piece.underlined == is_underlined
                });
                if continues {
                    pieces.last_mut().expect("just checked").text.push(ch);
                } else if ch != ' ' {
                    pieces.push(Piece {
                        line,
                        column,
                        text: ch.to_string(),
                        color: foreground,
                        bold: is_bold,
                        underlined: is_underlined,
                    });
                }
            }
            let at = content.cursor.point;
            let shown = content.mode.contains(TermMode::SHOW_CURSOR) && content.cursor.shape != CursorShape::Hidden;
            cursor = usize::try_from(at.line.0 + offset)
                .ok()
                .filter(|line| shown && *line < wanted.lines)
                .map(|line| {
                    let corner = place(line, at.column.0);
                    let (corner, extent) = match content.cursor.shape {
                        CursorShape::Beam => (corner, size(px(2.), cell.height)),
                        CursorShape::Underline => {
                            (point(corner.x, corner.y + cell.height - px(2.)), size(cell.width, px(2.)))
                        }
                        _ => (corner, cell),
                    };
                    fill(Bounds::new(corner, extent), rgba(if focused { CURSOR } else { CURSOR_UNFOCUSED }))
                });
        }

        let text = pieces
            .into_iter()
            .filter_map(|piece| {
                let text = piece.text.trim_end();
                if text.is_empty() {
                    return None;
                }
                let color = hsla(piece.color);
                let run = TextRun {
                    font: if piece.bold { bold.clone() } else { font.clone() },
                    color,
                    underline: piece.underlined.then(|| UnderlineStyle {
                        color: Some(color),
                        thickness: px(1.),
                        wavy: false,
                    }),
                    ..plain(text.len())
                };
                let position = point(
                    origin.x + cell.width * piece.column as f32,
                    origin.y + cell.height * piece.line as f32,
                );
                Some((shape(text.to_string().into(), run), position))
            })
            .collect();

        Frame {
            line_height: cell.height,
            backgrounds,
            text,
            cursor,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        frame: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        window.paint_quad(fill(bounds, rgb(BACKGROUND)));
        window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
            for background in frame.backgrounds.drain(..) {
                window.paint_quad(background);
            }
            let line_height = frame.line_height;
            for (text, position) in &frame.text {
                // A glyph that cannot be drawn is no reason to drop the frame.
                text.paint(*position, line_height, window, cx).ok();
            }
            if let Some(cursor) = frame.cursor.take() {
                window.paint_quad(cursor);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gpui::{Modifiers, TestAppContext};

    use super::*;

    fn key(text: &str) -> Keystroke {
        Keystroke::parse(text).unwrap()
    }

    #[test]
    fn keys_become_the_bytes_a_terminal_sends() {
        let bytes = |text: &str| key_bytes(&key(text), false);
        assert_eq!(bytes("enter").as_deref(), Some(&b"\r"[..]));
        assert_eq!(bytes("backspace").as_deref(), Some(&b"\x7f"[..]));
        assert_eq!(bytes("tab").as_deref(), Some(&b"\t"[..]));
        assert_eq!(bytes("shift-tab").as_deref(), Some(&b"\x1b[Z"[..]));
        assert_eq!(bytes("up").as_deref(), Some(&b"\x1b[A"[..]));
        assert_eq!(bytes("ctrl-c").as_deref(), Some(&[3u8][..]));
        assert_eq!(bytes("ctrl-d").as_deref(), Some(&[4u8][..]));
        assert_eq!(bytes("ctrl-z").as_deref(), Some(&[26u8][..]));
        assert_eq!(bytes("alt-left").as_deref(), Some(&b"\x1bb"[..]));
        assert_eq!(bytes("shift-right").as_deref(), Some(&b"\x1b[1;2C"[..]));
        assert_eq!(bytes("pageup").as_deref(), Some(&b"\x1b[5~"[..]));
        assert_eq!(bytes("f5").as_deref(), Some(&b"\x1b[15~"[..]));
        // Full-screen programs ask for the arrow keys in another form.
        assert_eq!(key_bytes(&key("up"), true).as_deref(), Some(&b"\x1bOA"[..]));
        // Shortcuts of the app are not the terminal's.
        assert_eq!(bytes("cmd-s"), None);
        assert_eq!(bytes("cmd-c"), None);

        // Text is sent as the layout typed it.
        let typed = Keystroke {
            modifiers: Modifiers::default(),
            key: "f".into(),
            key_char: Some("а".into()),
        };
        assert_eq!(key_bytes(&typed, false).as_deref(), Some("а".as_bytes()));
    }

    #[test]
    fn dropped_files_are_named_as_a_shell_reads_them() {
        let paths = |names: &[&str]| names.iter().map(std::path::PathBuf::from).collect::<Vec<_>>();
        assert_eq!(dropped_paths(&paths(&["/src/main.rs", "/tmp/a-b_c.txt"])), "/src/main.rs /tmp/a-b_c.txt ");
        assert_eq!(dropped_paths(&paths(&["/My Files/shot 1.png"])), "'/My Files/shot 1.png' ");
        assert_eq!(dropped_paths(&paths(&["/it's $HOME; rm"])), "'/it'\\''s $HOME; rm' ");
        assert_eq!(dropped_paths(&paths(&["/tmp/файл.txt"])), "/tmp/файл.txt ");
        assert_eq!(dropped_paths(&[]), "");
    }

    #[test]
    fn pastes_are_bracketed_when_the_program_asks() {
        assert_eq!(pasted_bytes("a\nb\r\nc", false), b"a\rb\rc");
        assert_eq!(pasted_bytes("a\nb", true), b"\x1b[200~a\nb\x1b[201~");
        // Text cannot break out of the brackets.
        assert_eq!(pasted_bytes("x\x1b[201~rm", true), b"\x1b[200~x[201~rm\x1b[201~");
    }

    #[test]
    fn numbered_colours_follow_the_shared_palette() {
        assert_eq!(indexed(1), themed(Role::ANSI[1]));
        assert_eq!(indexed(16), Rgb { r: 0, g: 0, b: 0 });
        assert_eq!(indexed(196), Rgb { r: 255, g: 0, b: 0 });
        assert_eq!(indexed(231), Rgb { r: 255, g: 255, b: 255 });
        assert_eq!(indexed(232), Rgb { r: 8, g: 8, b: 8 });
        assert_eq!(indexed(NamedColor::Foreground as usize), themed(FOREGROUND));
        assert_eq!(indexed(NamedColor::Background as usize), themed(BACKGROUND));
        assert_eq!(indexed(NamedColor::DimRed as usize), dim(themed(Role::ANSI[1])));
    }

    /// Lets the app and the shell run until `done` holds.
    fn wait_until(cx: &mut TestAppContext, mut done: impl FnMut(&mut TestAppContext) -> bool) {
        for _ in 0..600 {
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out");
    }

    #[gpui::test]
    fn a_shell_runs_commands_and_ends(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let folder = crate::project::testing::TempProject::new(&[("marker.txt", "")]);
        let started = start("/bin/sh", &[], Some(folder.root.clone())).unwrap();
        let window = cx.add_window(|window, cx| {
            let terminal = Terminal::new(started, cx);
            window.focus(&terminal.focus_handle);
            terminal
        });
        let terminal = window.root(cx).unwrap();
        let exited = std::rc::Rc::new(std::cell::Cell::new(false));
        cx.update(|cx| {
            let exited = exited.clone();
            cx.subscribe(&terminal, move |_, _: &TerminalEvent, _| exited.set(true)).detach();
        });
        let screen = |cx: &mut TestAppContext| terminal.read_with(cx, |terminal, _| terminal.text());

        // It runs in the folder it was given, and its output shows.
        terminal.update(cx, |terminal, cx| terminal.send_text("ls; echo sum-$((6 * 7))\r", cx));
        wait_until(cx, |cx| screen(cx).contains("sum-42"));
        assert!(screen(cx).contains("marker.txt"), "{}", screen(cx));

        // Keys go through the keyboard path, and the grid fits the window.
        let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
        cx.simulate_resize(size(px(500.), px(300.)));
        cx.run_until_parked();
        let grid = terminal.read_with(&cx, |terminal, _| terminal.size);
        assert!(grid.columns > 10 && grid.columns < 80, "{grid:?}");
        cx.simulate_input("echo");
        cx.simulate_keystrokes("space");
        cx.simulate_input("typed");
        cx.simulate_keystrokes("enter");
        wait_until(&mut cx, |cx| screen(cx).lines().any(|line| line == "typed"));

        // Control-D ends the shell, and whoever shows the terminal is told.
        cx.simulate_keystrokes("ctrl-d");
        wait_until(&mut cx, |_| exited.get());
    }
}
