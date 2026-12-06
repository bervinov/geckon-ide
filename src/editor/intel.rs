//! What a language server contributes to an editor: problems underlined in
//! the text, and a menu of completions for the word being typed.

use super::*;

/// How serious a problem is. The order is from most to least serious.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Error,
    Warning,
    Info,
}

impl Severity {
    pub fn color(self) -> Role {
        match self {
            Severity::Error => Role::Error,
            Severity::Warning => Role::Warning,
            Severity::Info => Role::Accent,
        }
    }
}

/// A problem a language server found in the file.
#[derive(Clone, Debug, PartialEq)]
pub struct Diagnostic {
    pub range: Range<usize>,
    pub severity: Severity,
    pub message: String,
}

/// What a language server would have read with the text though it is not
/// in it: the type of a name, the name of a parameter.
#[derive(Clone, Debug, PartialEq)]
pub struct InlayHint {
    /// Where in the text it is shown.
    pub offset: usize,
    pub text: String,
    /// Whether it belongs with what follows it, as the name of a parameter
    /// does with its argument, rather than with what is before it, as a
    /// type does with its name. The cursor at its place is on the far side.
    pub leads: bool,
}

/// The signature of a function being called, for showing while its
/// arguments are typed.
#[derive(Clone, Debug, PartialEq)]
pub struct Signature {
    /// The signature as the language writes it, on one line.
    pub label: String,
    /// The part of it that is the parameter the cursor is at.
    pub parameter: Option<Range<usize>>,
}

/// One way to complete the word at the cursor.
#[derive(Clone, Debug, PartialEq)]
pub struct Completion {
    /// What the menu shows.
    pub label: String,
    /// Shown dimmed beside the label: a type or a signature.
    pub detail: String,
    /// What is put into the file.
    pub insert_text: String,
    /// The snippet `insert_text` is the plain text of, when it was sent as
    /// one: accepting it gives its places to type in.
    pub snippet: Option<String>,
    /// What the typed letters are matched against, in lowercase.
    pub filter_text: String,
    /// The server's ranking: completions sort by this, smallest first.
    pub sort_text: String,
    /// The item as the server sent it. The server is asked about it again
    /// when it is accepted, for edits that go with it such as an import.
    pub source: serde_json::Value,
}

/// The completions on offer while a word is being typed.
pub(super) struct CompletionMenu {
    /// Where the word being completed starts.
    anchor: usize,
    items: Vec<Completion>,
    /// Indices of the items that fit what has been typed, best first.
    fitting: Vec<usize>,
    selected: usize,
    /// The items are what whoever offered them found for the text as it is,
    /// in their order: an edit ends the menu instead of narrowing it.
    as_found: bool,
}

/// The completion menu as the window should draw it.
pub struct CompletionView {
    /// The window position of the menu's top left corner: just under the
    /// start of the word.
    pub origin: Point<Pixels>,
    /// Label and detail of the rows on show.
    pub rows: Vec<(SharedString, SharedString)>,
    /// Which of `rows` is selected.
    pub selected: usize,
    /// The height of the line the menu hangs under, for putting the menu
    /// over the line where there is no room below.
    pub line_height: Pixels,
}

/// Rows the completion menu shows at once.
const MENU_ROWS: usize = 8;
/// How long the pointer rests on a name before its documentation is asked for.
const HOVER_DELAY: std::time::Duration = std::time::Duration::from_millis(500);
/// How much of a hover text is shown.
const MAX_HOVER_LINES: usize = 24;

/// A completion that is one of geckon's snippets, not a server's.
fn is_own_snippet(item: &Completion) -> bool {
    item.snippet.is_some() && item.source.is_null()
}

fn is_identifier_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

impl Editor {
    /// Replaces the problems shown in the text.
    pub fn set_diagnostics(&mut self, mut diagnostics: Vec<Diagnostic>, cx: &mut Context<Self>) {
        for diagnostic in &mut diagnostics {
            let end = diagnostic.range.end.min(self.buffer.len());
            let start = diagnostic.range.start.min(end);
            // A problem at a point still needs something to underline.
            let end = if start == end { self.buffer.next_boundary(end) } else { end };
            diagnostic.range = start..end;
        }
        diagnostics.sort_by_key(|diagnostic| (diagnostic.range.start, diagnostic.severity));
        self.diagnostics = diagnostics;
        cx.notify();
    }

    /// Replaces the hints shown in the text.
    pub fn set_inlay_hints(&mut self, mut hints: Vec<InlayHint>, cx: &mut Context<Self>) {
        if hints.is_empty() && self.inlay_hints.is_empty() {
            return;
        }
        hints.retain(|hint| hint.offset <= self.buffer.len() && !hint.text.is_empty());
        hints.sort_by_key(|hint| hint.offset);
        self.inlay_hints = hints;
        cx.notify();
    }

    /// Moves the hints along with an edit, until the server sends them
    /// afresh. One in what was replaced goes; what is typed where one
    /// stands goes on the side of it the cursor was on.
    pub(super) fn rebase_inlay_hints(&mut self, edited: &Range<usize>, new_len: usize) {
        if self.inlay_hints.is_empty() {
            return;
        }
        self.inlay_hints.retain_mut(|hint| {
            if hint.offset > edited.start && hint.offset < edited.end {
                return false;
            }
            let typed_after = hint.leads && edited.is_empty() && hint.offset == edited.start;
            let stays = hint.offset < edited.end || typed_after;
            if !stays {
                hint.offset = hint.offset - edited.len() + new_len;
            }
            true
        });
        self.inlay_hints.sort_by_key(|hint| hint.offset);
    }

    /// The lines of the file in view, by the last frame; those around the
    /// cursor before there has been one.
    pub fn lines_in_view(&self) -> Range<usize> {
        let rows = self.rows();
        let count = rows.count(&self.buffer);
        match self.layout.as_ref().filter(|layout| layout.first_line < count) {
            Some(layout) => {
                let last = (layout.first_line + layout.lines.len()).clamp(layout.first_line + 1, count) - 1;
                rows.line(layout.first_line)..rows.line(last) + 1
            }
            None => {
                let line = self.buffer.offset_to_position(self.cursor()).line;
                line.saturating_sub(50)..(line + 50).min(self.buffer.line_count())
            }
        }
    }

    #[cfg(test)]
    pub fn inlay_hints(&self) -> &[InlayHint] {
        &self.inlay_hints
    }

    /// The most serious problem at the cursor, if it stands on one.
    pub fn diagnostic_at_cursor(&self) -> Option<&Diagnostic> {
        let cursor = self.cursor();
        self.diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.range.start <= cursor && cursor <= diagnostic.range.end)
            .min_by_key(|diagnostic| diagnostic.severity)
    }

    /// How many errors and how many warnings the file has.
    pub fn problem_counts(&self) -> (usize, usize) {
        let count = |severity| {
            self.diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.severity == severity)
                .count()
        };
        (count(Severity::Error), count(Severity::Warning))
    }

    /// F8 and Shift-F8: moves the cursor to the next problem, or the one
    /// before, wrapping around the file.
    pub fn go_to_problem(&mut self, forward: bool, cx: &mut Context<Self>) {
        let cursor = self.cursor();
        let starts = self.diagnostics.iter().map(|diagnostic| diagnostic.range.start);
        let target = if forward {
            starts.clone().find(|start| *start > cursor).or(starts.clone().next())
        } else {
            starts.clone().rev().find(|start| *start < cursor).or(starts.clone().next_back())
        };
        if let Some(target) = target {
            self.select_range(target..target, cx);
        }
    }

    /// Where the word the cursor is at the end of begins; completions
    /// replace the text from there to the cursor.
    pub fn completion_anchor(&self) -> usize {
        let cursor = self.cursor();
        let position = self.buffer.offset_to_position(cursor);
        let line = self.buffer.line(position.line);
        let word: usize = line[..position.column]
            .chars()
            .rev()
            .take_while(|ch| is_identifier_char(*ch))
            .map(char::len_utf8)
            .sum();
        cursor - word
    }

    /// Offers `items` for the word that starts at `anchor`. The offer is
    /// dropped if the cursor has left that word in the meantime.
    /// The language's snippets are offered with them.
    pub fn show_completions(&mut self, anchor: usize, mut items: Vec<Completion>, cx: &mut Context<Self>) {
        // A menu belongs to one cursor.
        if !self.extra.is_empty() {
            return;
        }
        items.extend(self.snippet_completions(cx));
        self.completions = Some(CompletionMenu {
            anchor,
            items,
            fitting: Vec::new(),
            selected: 0,
            as_found: false,
        });
        self.refit_completions();
        cx.notify();
    }

    /// Offers `items` as they are, in their order, for the text from
    /// `anchor` to the cursor; the one taken replaces that text. Whoever
    /// offers them looks again after every edit, which ends this menu.
    pub fn offer(&mut self, anchor: usize, items: Vec<Completion>, cx: &mut Context<Self>) {
        self.completions = (!items.is_empty() && anchor <= self.cursor()).then(|| CompletionMenu {
            anchor,
            fitting: (0..items.len()).collect(),
            items,
            selected: 0,
            as_found: true,
        });
        cx.notify();
    }

    /// Narrows the menu to what fits the word as typed so far, and closes it
    /// when nothing does or the cursor is no longer in that word.
    pub(super) fn refit_completions(&mut self) {
        let Some(mut menu) = self.completions.take() else {
            return;
        };
        let cursor = self.cursor();
        if menu.as_found
            || !self.selected_range.is_empty()
            || menu.anchor > cursor
            || self.completion_anchor() != menu.anchor
        {
            return;
        }
        let typed = self.buffer.slice(menu.anchor..cursor).to_lowercase();
        // Every typed letter has to appear, in order; a completion that
        // starts with them comes before one that merely contains them.
        let fits = |candidate: &str| {
            let mut letters = typed.chars().peekable();
            for ch in candidate.chars() {
                if letters.peek() == Some(&ch) {
                    letters.next();
                }
            }
            letters.peek().is_none()
        };
        // A snippet of geckon's has to start with what is typed: loosely
        // matched, short prefixes would fit nearly every word.
        let mut fitting: Vec<usize> = (0..menu.items.len())
            .filter(|index| {
                let item = &menu.items[*index];
                if is_own_snippet(item) { item.filter_text.starts_with(&typed) } else { fits(&item.filter_text) }
            })
            .collect();
        fitting.sort_by(|a, b| {
            let key = |index: &usize| {
                let item = &menu.items[*index];
                (!item.filter_text.starts_with(&typed), &item.sort_text, &item.label)
            };
            key(a).cmp(&key(b))
        });
        // A menu whose only offer is what is already typed has nothing to add.
        let nothing_new = fitting.len() == 1 && menu.items[fitting[0]].insert_text.to_lowercase() == typed;
        if fitting.is_empty() || nothing_new {
            return;
        }
        menu.fitting = fitting;
        menu.selected = 0;
        self.completions = Some(menu);
    }

    pub(super) fn has_completions(&self) -> bool {
        self.completions.is_some()
    }

    pub(super) fn close_completions(&mut self, cx: &mut Context<Self>) {
        if self.completions.take().is_some() {
            cx.notify();
        }
    }

    pub(super) fn select_completion(&mut self, down: bool, cx: &mut Context<Self>) {
        if let Some(menu) = &mut self.completions {
            let count = menu.fitting.len();
            menu.selected = if down { (menu.selected + 1) % count } else { (menu.selected + count - 1) % count };
            cx.notify();
        }
    }

    /// Puts the selected completion in place of the word typed so far.
    pub(super) fn accept_completion(&mut self, cx: &mut Context<Self>) {
        let Some(menu) = self.completions.take() else {
            return;
        };
        let item = &menu.items[menu.fitting[menu.selected]];
        let cursor = self.cursor();
        match &item.snippet {
            Some(body) => self.insert_snippet(menu.anchor..cursor, body, cx),
            None => {
                self.buffer.break_undo_group();
                self.edit(menu.anchor..cursor, &item.insert_text, cx);
                self.buffer.break_undo_group();
            }
        }
        if !item.source.is_null() {
            cx.emit(EditorEvent::CompletionAccepted(item.source.clone()));
        }
    }

    /// Applies several edits at once, as one undo step. The ranges are in
    /// terms of the text as it is now and must not overlap. The cursor stays
    /// on the text it was on.
    pub fn apply_edits(&mut self, mut edits: Vec<(Range<usize>, String)>, cx: &mut Context<Self>) {
        edits.retain(|(range, text)| self.buffer.slice(range.clone()) != *text);
        edits.sort_by_key(|(range, _)| (range.start, range.end));
        let (Some(first), Some(last)) = (edits.first(), edits.last()) else {
            return;
        };
        // One replacement from the first edit to the last, with the text
        // between the edits carried over.
        let span = first.0.start..last.0.end;
        let mut text = String::new();
        let mut copied_to = span.start;
        let cursor = self.cursor();
        let mut new_cursor = cursor;
        for (range, replacement) in &edits {
            text.push_str(&self.buffer.slice(copied_to..range.start));
            if range.end <= cursor {
                new_cursor = new_cursor + replacement.len() - range.len();
            } else if range.start < cursor {
                // The cursor was inside what this edit replaces.
                new_cursor = span.start + text.len() + replacement.len().min(cursor - range.start);
            }
            text.push_str(replacement);
            copied_to = range.end;
        }
        self.buffer.break_undo_group();
        self.buffer.replace(span.clone(), &text);
        self.buffer.break_undo_group();
        self.rebase_highlights(&span, text.len());
        // The edits are made as one, which says too little about where
        // text went for other cursors to follow it.
        self.extra.clear();
        self.completions = None;
        self.hover = None;
        self.hover_value = None;
        self.marked_range = None;
        self.goal_column = None;
        // Where the cursor was inside replaced text, the arithmetic above can
        // land in the middle of a character.
        let position = self.buffer.offset_to_position(new_cursor.min(self.buffer.len()));
        let line = self.buffer.line(position.line);
        let mut column = position.column.min(line.len());
        while !line.is_char_boundary(column) {
            column -= 1;
        }
        let new_cursor = self.buffer.line_start(position.line) + column;
        self.selected_range = new_cursor..new_cursor;
        self.selection_reversed = false;
        cx.notify();
    }

    /// The bracket next to the cursor and the one that pairs with it, as
    /// offsets. Brackets inside strings and comments are not counted.
    pub(super) fn matching_brackets(&mut self) -> Option<(usize, usize)> {
        let key = (self.buffer.version(), self.cursor());
        if let Some((cached, found)) = &self.bracket_match {
            if *cached == key {
                return *found;
            }
        }
        let found = (self.mode == Mode::Code && self.selected_range.is_empty())
            .then(|| self.find_bracket_pair(key.1))
            .flatten();
        self.bracket_match = Some((key, found));
        found
    }

    fn find_bracket_pair(&self, cursor: usize) -> Option<(usize, usize)> {
        // The bracket after the cursor, or failing that the one before it.
        // Nearly always there is none, and that is all the work there is.
        let len = self.buffer.len();
        let is_bracket = |offset: &usize| *offset < len && b"([{)]}".contains(&self.buffer.byte(*offset));
        let in_code = |offset: usize| {
            let token = self.buffer.tokens(offset..offset + 1);
            token.is_none_or(|token| !matches!(token[0], Token::String | Token::Comment))
        };
        let start = [Some(cursor), cursor.checked_sub(1)]
            .into_iter()
            .flatten()
            .find(|offset| is_bracket(offset) && in_code(*offset))?;
        // The syntax tree knows the partner at once; the text is searched
        // only where there is no tree, or the tree does not pair the bracket.
        match self.buffer.bracket_partner(start) {
            Some(partner) => Some((start, partner)),
            None => self.search_for_bracket_partner(start),
        }
    }

    /// Finds the partner of the bracket at `start` by counting brackets in
    /// the text around it.
    fn search_for_bracket_partner(&self, start: usize) -> Option<(usize, usize)> {
        /// How far the partner is looked for; a pair further apart than
        /// this is not on screen together anyway.
        const REACH: usize = 20_000;
        const OPEN: &[u8] = b"([{";
        const CLOSE: &[u8] = b")]}";
        let cursor = start;
        // The stretch that is searched begins and ends at the start of a
        // line, so that it never cuts a character in half.
        let len = self.buffer.len();
        let line_start_at = |offset: usize| self.buffer.line_start(self.buffer.offset_to_position(offset).line);
        let from = line_start_at(cursor.saturating_sub(REACH));
        let to = match cursor + REACH {
            end if end >= len => len,
            end => line_start_at(end).max(cursor),
        };
        let text = self.buffer.slice(from..to);
        let bytes = text.as_bytes();
        let tokens = self.buffer.tokens(from..to);
        let is_code = |index: usize| {
            tokens
                .as_ref()
                .is_none_or(|tokens| !matches!(tokens[index], Token::String | Token::Comment))
        };
        let start = cursor - from;
        let bracket = bytes[start];
        let (forward, partner) = match OPEN.iter().position(|open| *open == bracket) {
            Some(kind) => (true, CLOSE[kind]),
            None => (false, OPEN[CLOSE.iter().position(|close| *close == bracket)?]),
        };
        let mut depth = 0usize;
        let mut index = start;
        loop {
            if forward {
                index += 1;
                if index >= bytes.len() {
                    return None;
                }
            } else {
                index = index.checked_sub(1)?;
            }
            if !is_code(index) {
                continue;
            }
            if bytes[index] == bracket {
                depth += 1;
            } else if bytes[index] == partner {
                if depth == 0 {
                    return Some((from + start, from + index));
                }
                depth -= 1;
            }
        }
    }

    /// Where a suggestion for the rest of the line could go: the cursor, if
    /// it stands alone at the end of a line of a file.
    pub fn suggestion_point(&self) -> Option<usize> {
        let cursor = self.cursor();
        let position = self.buffer.offset_to_position(cursor);
        let at_line_end = self.buffer.line(position.line)[position.column..].trim().is_empty();
        let free = self.selected_range.is_empty()
            && self.extra.is_empty()
            && self.completions.is_none()
            && self.marked_range.is_none();
        (self.mode == Mode::Code && at_line_end && free).then_some(cursor)
    }

    /// Offers `text` as the rest of the line at `offset`, in dim letters
    /// that Tab makes real. Dropped if the cursor is no longer there.
    pub fn show_suggestion(&mut self, offset: usize, text: &str, cx: &mut Context<Self>) {
        if self.suggestion_point() == Some(offset) && !text.is_empty() {
            self.suggestion = Some((offset, text.replace('\t', "    ").into()));
            cx.notify();
        }
    }

    #[cfg(test)]
    pub fn suggestion_text(&self) -> Option<String> {
        self.suggestion.as_ref().map(|(_, text)| text.to_string())
    }

    /// Tab on a suggestion: puts it into the file. Returns `false` if there
    /// is none to take.
    pub(super) fn accept_suggestion(&mut self, cx: &mut Context<Self>) -> bool {
        let Some((offset, text)) = self.suggestion.take() else {
            return false;
        };
        if offset != self.cursor() {
            return false;
        }
        self.buffer.break_undo_group();
        self.edit(offset..offset, &text, cx);
        self.buffer.break_undo_group();
        true
    }

    pub(super) fn close_suggestion(&mut self, cx: &mut Context<Self>) -> bool {
        let was_shown = self.suggestion.take().is_some();
        if was_shown {
            cx.notify();
        }
        was_shown
    }

    /// The pointer moved over the editor with no button down: whatever
    /// documentation is showing goes away, and if the pointer now rests on a
    /// name, documentation for that is asked for.
    pub(super) fn pointer_moved(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        if self.mode != Mode::Code || self.buffer.language_name().is_none() {
            return;
        }
        if self.hover.take().is_some() | self.hover_value.take().is_some() {
            cx.notify();
        }
        self.hover_timer = None;
        let inside = self
            .layout
            .as_ref()
            .is_some_and(|layout| layout.bounds.contains(&position));
        if !inside {
            return;
        }
        self.hover_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(HOVER_DELAY).await;
            this.update(cx, |this, cx| {
                crate::frame_log::count("on.pointer-rest");
                this.hover_timer = None;
                let offset = this.offset_for_point(position);
                let on_name = this
                    .buffer
                    .slice(offset..this.buffer.next_boundary(offset))
                    .chars()
                    .next()
                    .is_some_and(is_identifier_char);
                if on_name {
                    cx.emit(EditorEvent::HoverRequested(offset));
                }
            })
            .ok();
        }));
    }

    /// Shows documentation for the name at `offset`.
    pub fn show_hover(&mut self, offset: usize, text: &str, cx: &mut Context<Self>) {
        let mut lines: Vec<&str> = text.trim().lines().take(MAX_HOVER_LINES + 1).collect();
        if lines.is_empty() {
            return;
        }
        if lines.len() > MAX_HOVER_LINES {
            lines[MAX_HOVER_LINES] = "…";
        }
        // Tabs have no width of their own in the pop-up's text.
        let text = lines.join("\n").replace('\t', "    ");
        self.hover = Some((offset.min(self.buffer.len()), text.into()));
        cx.notify();
    }

    pub(super) fn close_hover(&mut self, cx: &mut Context<Self>) -> bool {
        self.hover_timer = None;
        let was_open = self.hover.take().is_some() | self.hover_value.take().is_some();
        if was_open {
            cx.notify();
        }
        was_open
    }

    /// The documentation pop-up: its text, and the window position just
    /// under the name it is about.
    pub fn hover_view(&self) -> Option<(Point<Pixels>, SharedString)> {
        // What the name holds comes first: it is what a program stopped
        // in the debugger is being looked at for.
        let (offset, text) = match (&self.hover_value, &self.hover) {
            (Some((offset, value)), Some((_, text))) => (*offset, format!("{value}\n\n{text}").into()),
            (Some((offset, value)), None) => (*offset, value.clone()),
            (None, Some((offset, text))) => (*offset, text.clone()),
            (None, None) => return None,
        };
        Some((self.point_below(offset)?, text))
    }

    /// Shows what the name at `offset` holds in the program being debugged.
    pub fn show_value(&mut self, offset: usize, value: &str, cx: &mut Context<Self>) {
        let value = value.trim().replace('\t', "    ");
        if value.is_empty() {
            return;
        }
        self.hover_value = Some((offset.min(self.buffer.len()), value.into()));
        cx.notify();
    }

    /// What is shown of the value of a name, for tests to read.
    #[cfg(test)]
    pub fn shown_value(&self) -> Option<String> {
        self.hover_value.as_ref().map(|(_, value)| value.to_string())
    }

    /// The name at `offset` as a debugger would be asked about it: the
    /// name itself, and before it what it is a part of, as in `self.total`.
    /// `None` where there is no name.
    pub fn expression_at(&self, offset: usize) -> Option<String> {
        let line = self.buffer.offset_to_position(offset.min(self.buffer.len())).line;
        let start = self.buffer.line_start(line);
        let text = self.buffer.slice(start..self.buffer.line_end(line));
        let at = offset.checked_sub(start).filter(|at| text.is_char_boundary(*at))?;
        let name_start = |end: usize| text[..end].char_indices().rev().take_while(|(_, ch)| is_identifier_char(*ch)).last().map_or(end, |(index, _)| index);
        let end = at + text[at..].find(|ch| !is_identifier_char(ch)).unwrap_or(text.len() - at);
        let mut begin = name_start(at);
        if begin == end {
            return None;
        }
        // What the name is a part of belongs to the question.
        while text[..begin].ends_with('.') && name_start(begin - 1) < begin - 1 {
            begin = name_start(begin - 1);
        }
        let expression = &text[begin..end];
        (!expression.starts_with(|ch: char| ch.is_ascii_digit())).then(|| expression.to_string())
    }

    /// The window position just under the character at `offset`, by where
    /// the last frame drew the text. `None` if that line is not on screen.
    fn point_below(&self, offset: usize) -> Option<Point<Pixels>> {
        let layout = self.layout.as_ref()?;
        let position = self.row_position(offset);
        let drawn = layout.lines.get(position.line.checked_sub(layout.first_line)?)?;
        let row = self.buffer.slice(self.rows().range(&self.buffer, position.line));
        Some(point(
            layout.text_origin.x + drawn.x_for(&row, position.column),
            layout.text_origin.y + layout.line_height * (position.line + 1) as f32,
        ))
    }

    /// A character was typed: one that opens the arguments of a call, or
    /// goes on to the next, is the moment to ask for the signature.
    pub(super) fn signature_after_typing(&mut self, typed: &str, cx: &mut Context<Self>) {
        if self.mode != Mode::Code || self.buffer.language_name().is_none() || self.acting_at_many {
            return;
        }
        if typed == "(" || typed == "," {
            cx.emit(EditorEvent::SignatureRequested);
        }
    }

    /// The text or the cursor moved while a signature was on show: it may
    /// be at another parameter now, or out of the call.
    pub(super) fn signature_may_have_changed(&mut self, cx: &mut Context<Self>) {
        if self.signature.is_some() {
            cx.emit(EditorEvent::SignatureRequested);
        }
    }

    /// Shows the signature of the call the cursor is in, or takes it away.
    /// `cursor` is where the cursor was when it was asked for: an answer
    /// for another place is not shown.
    pub fn set_signature(&mut self, cursor: usize, signature: Option<Signature>, cx: &mut Context<Self>) {
        // The cursor has moved on: what it is at now has been asked about.
        if cursor != self.cursor() {
            return;
        }
        if signature != self.signature {
            self.signature = signature;
            cx.notify();
        }
    }

    pub(super) fn close_signature(&mut self, cx: &mut Context<Self>) -> bool {
        let was_open = self.signature.take().is_some();
        if was_open {
            cx.notify();
        }
        was_open
    }

    /// The signature on show, and the window position of the top of the
    /// cursor, which it is shown above.
    pub fn signature_view(&self) -> Option<(Point<Pixels>, &Signature)> {
        let signature = self.signature.as_ref()?;
        let below = self.point_below(self.cursor())?;
        let line_height = self.layout.as_ref()?.line_height;
        Some((point(below.x, below.y - line_height), signature))
    }

    /// Keeps the menu in step with a character that was just typed, or asks
    /// for completions if there is no menu yet.
    pub(super) fn completions_after_typing(&mut self, typed: &str, menu: Option<CompletionMenu>, cx: &mut Context<Self>) {
        if self.mode != Mode::Code || self.buffer.language_name().is_none() {
            return;
        }
        let in_word = !typed.is_empty() && typed.chars().all(is_identifier_char);
        // A member access, as in `value.` or `module::`, is worth asking about
        // before any letter of the member is typed.
        let cursor = self.cursor();
        let before = self.buffer.slice(cursor.saturating_sub(2).min(cursor)..cursor);
        let after_access = typed == "." || (typed == ":" && before.ends_with("::"));
        if in_word && menu.is_some() {
            self.completions = menu;
            self.refit_completions();
            // What the server sent may not cover the longer word.
            if self.completions.is_none() {
                self.offer_snippets(cx);
                cx.emit(EditorEvent::CompletionRequested);
            }
        } else if in_word || after_access {
            if in_word {
                self.offer_snippets(cx);
            }
            cx.emit(EditorEvent::CompletionRequested);
        }
    }

    pub fn has_completion_menu(&self) -> bool {
        self.completions.is_some()
    }

    #[cfg(test)]
    pub fn has_hover(&self) -> bool {
        self.hover.is_some() || self.hover_value.is_some()
    }

    /// The labels on offer, best first.
    #[cfg(test)]
    pub fn completion_labels(&self) -> Vec<String> {
        let Some(menu) = &self.completions else {
            return Vec::new();
        };
        menu.fitting.iter().map(|index| menu.items[*index].label.clone()).collect()
    }

    #[cfg(test)]
    pub fn accept_completion_for_test(&mut self, cx: &mut Context<Self>) {
        self.accept_completion(cx);
    }

    /// The completion menu, placed by where the last frame drew the text.
    pub fn completion_view(&self) -> Option<CompletionView> {
        let menu = self.completions.as_ref()?;
        let origin = self.point_below(menu.anchor)?;
        // The rows on show slide so that the selected one is among them.
        let first = (menu.selected + 1).saturating_sub(MENU_ROWS);
        let rows = menu.fitting[first..]
            .iter()
            .take(MENU_ROWS)
            .map(|index| {
                let item = &menu.items[*index];
                (item.label.clone().into(), item.detail.clone().into())
            })
            .collect();
        Some(CompletionView {
            origin,
            rows,
            selected: menu.selected - first,
            line_height: self.layout.as_ref()?.line_height,
        })
    }
}

/// Text whose other places on screen are tinted: what is selected, or the
/// name the cursor is in.
#[derive(Debug, PartialEq)]
pub(super) struct Needle {
    pub(super) text: String,
    /// Only whole words count, as for a name that was not selected: `a`
    /// under the cursor does not light up every `a` in the file.
    pub(super) whole_words: bool,
}

/// A selection longer than this is not looked for elsewhere.
const LONGEST_NEEDLE: usize = 200;

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

impl Editor {
    /// What to tint the other occurrences of, if anything: the selection,
    /// when it is some text within one line, or else the name the cursor is
    /// in or right after. Only in code; a prompt has nothing to compare.
    pub(super) fn occurrence_needle(&self) -> Option<Needle> {
        if self.mode != Mode::Code || self.masked {
            return None;
        }
        let selection = &self.selected_range;
        if !selection.is_empty() {
            if selection.len() > LONGEST_NEEDLE {
                return None;
            }
            let text = self.buffer.slice(selection.clone());
            let worth_it = !text.contains('\n') && text.trim().chars().count() >= 2;
            return worth_it.then_some(Needle { text, whole_words: false });
        }
        let cursor = self.cursor();
        // The word the cursor is in, or the one it stands right after.
        let around = [Some(cursor), cursor.checked_sub(1)];
        around.into_iter().flatten().find_map(|at| {
            let range = self.buffer.word_range(at);
            if range.is_empty() || range.end < cursor {
                return None;
            }
            let text = self.buffer.slice(range);
            let is_name = text.chars().all(is_word_char) && text.chars().any(|ch| !ch.is_numeric());
            is_name.then_some(Needle { text, whole_words: true })
        })
    }
}

/// Where `needle` is in `line`, left to right and without overlap.
pub(super) fn occurrences(line: &str, needle: &Needle) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(at) = line[from..].find(&needle.text) {
        let range = from + at..from + at + needle.text.len();
        let before = line[..range.start].chars().next_back();
        let after = line[range.end..].chars().next();
        let stands_alone = !before.is_some_and(is_word_char) && !after.is_some_and(is_word_char);
        if stands_alone || !needle.whole_words {
            found.push(range.clone());
            from = range.end;
        } else {
            // Not a word of its own; look on from the next character.
            from = range.start + line[range.start..].chars().next().map_or(1, char::len_utf8);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use gpui::{TestAppContext, VisualTestContext};

    use super::*;

    fn completion(label: &str, sort_text: &str) -> Completion {
        Completion {
            label: label.to_string(),
            detail: String::new(),
            insert_text: label.to_string(),
            snippet: None,
            filter_text: label.to_lowercase(),
            sort_text: sort_text.to_string(),
            source: serde_json::Value::Null,
        }
    }

    fn labels(editor: &Editor) -> Vec<String> {
        let Some(menu) = &editor.completions else {
            return Vec::new();
        };
        menu.fitting.iter().map(|index| menu.items[*index].label.clone()).collect()
    }

    #[gpui::test]
    fn hints_are_drawn_among_the_text_without_being_in_it(cx: &mut TestAppContext) {
        cx.update(bind_keys);
        let text = "let total = add(1, 2);";
        let mut buffer = Buffer::new_file(Path::new("a.rs"));
        buffer.replace(0..0, text);
        let window = cx.add_window(|window, cx| {
            let editor = Editor::new(buffer, cx);
            window.focus(&editor.focus_handle);
            editor
        });
        let editor = window.root(cx).unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let hint = |offset: usize, text: &str, leads: bool| InlayHint { offset, text: text.to_string(), leads };
        editor.update(&mut cx, |editor, cx| {
            // Given out of order, and one of them beyond the text.
            let hints = vec![hint(16, "left: ", true), hint(9, ": i32", false), hint(400, "lost", false)];
            editor.set_inlay_hints(hints, cx);
        });
        cx.simulate_resize(size(px(600.), px(200.)));
        cx.run_until_parked();

        editor.read_with(&cx, |editor, _| {
            assert_eq!(editor.inlay_hints, [hint(9, ": i32", false), hint(16, "left: ", true)]);
            assert_eq!(editor.buffer.text(), text);
            let row = &editor.layout.as_ref().unwrap().lines[0];
            // The row drawn is the text with the hints in it.
            assert_eq!(row.shaped.len, text.len() + 5 + 6);
            let drawn_at = |index: usize| row.shaped.x_for_index(index);
            // A type is read after its name, with the cursor between the
            // two; the name of a parameter before its argument, with the
            // cursor at the argument.
            assert_eq!(row.x_for(text, 9), drawn_at(9));
            assert_eq!(row.x_for(text, 10), drawn_at(15));
            assert_eq!(row.x_for(text, 15), drawn_at(20));
            assert_eq!(row.x_for(text, 16), drawn_at(27));
            assert_eq!(row.x_for(text, text.len()), drawn_at(text.len() + 11));
            // A place in a hint is the place the hint is at.
            let nudge = px(1.);
            assert_eq!(row.column_at(text, drawn_at(4) + nudge), 4);
            assert_eq!(row.column_at(text, drawn_at(11) + nudge), 9);
            assert_eq!(row.column_at(text, drawn_at(15) + nudge), 10);
            assert_eq!(row.column_at(text, drawn_at(23) + nudge), 16);
            assert_eq!(row.column_at(text, drawn_at(28) + nudge), 17);
            assert_eq!(row.column_at(text, drawn_at(33) + px(50.)), text.len());
        });

        // Typing where a hint stands goes on the side the cursor is on:
        // after the name of a parameter, before a type.
        editor.update(&mut cx, |editor, cx| editor.move_to(16, cx));
        cx.simulate_input("x");
        editor.update(&mut cx, |editor, cx| editor.move_to(9, cx));
        cx.simulate_input("s");
        editor.read_with(&cx, |editor, _| {
            assert_eq!(editor.buffer.text(), "let totals = add(x1, 2);");
            assert_eq!(editor.inlay_hints, [hint(10, ": i32", false), hint(17, "left: ", true)]);
        });
        // A hint in what is replaced goes with it; those after move along.
        editor.update(&mut cx, |editor, cx| editor.replace(4..12, "n", cx));
        editor.read_with(&cx, |editor, _| assert_eq!(editor.inlay_hints, [hint(10, "left: ", true)]));

        // With the setting off the row is the text alone.
        cx.update(|_, cx| cx.set_global(Settings { inlay_hints: false, ..Default::default() }));
        editor.update(&mut cx, |_, cx| cx.notify());
        cx.run_until_parked();
        editor.read_with(&cx, |editor, _| {
            let row = &editor.layout.as_ref().unwrap().lines[0];
            assert_eq!((row.shaped.len, row.inlays.len()), (editor.buffer.len(), 0));
        });
    }

    #[gpui::test]
    fn the_menu_narrows_as_the_word_is_typed_and_tab_accepts(cx: &mut TestAppContext) {
        cx.update(bind_keys);
        let mut buffer = Buffer::new_file(Path::new("a.rs"));
        buffer.replace(0..0, "let v = value.p");
        let window = cx.add_window(|window, cx| {
            let mut editor = Editor::new(buffer, cx);
            editor.selected_range = 15..15;
            window.focus(&editor.focus_handle);
            editor
        });
        let editor = window.root(cx).unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let type_text = |text: &str, cx: &mut VisualTestContext| {
            for ch in text.chars() {
                window
                    .update(cx, |editor, window, cx| {
                        editor.replace_text_in_range(None, &ch.to_string(), window, cx)
                    })
                    .unwrap();
            }
        };

        editor.update(&mut cx, |editor, cx| {
            assert_eq!(editor.completion_anchor(), 14);
            let items = vec![completion("push", "b"), completion("pop", "a"), completion("len", "c"), completion("extend_part", "d")];
            editor.show_completions(14, items, cx);
            // Those that start with what is typed come first, in the server's order.
            assert_eq!(labels(editor), ["pop", "push", "extend_part"]);
        });
        cx.run_until_parked();
        let view = editor.read_with(&cx, |editor, _| editor.completion_view().map(|view| (view.rows.len(), view.selected)));
        assert_eq!(view, Some((3, 0)));

        type_text("u", &mut cx);
        editor.read_with(&cx, |editor, _| assert_eq!(labels(editor), ["push"]));
        // Deleting a letter widens the choice again; the arrows move through it.
        cx.simulate_keystrokes("backspace down");
        editor.read_with(&cx, |editor, _| {
            assert_eq!(labels(editor), ["pop", "push", "extend_part"]);
            assert_eq!(editor.completions.as_ref().unwrap().selected, 1);
        });
        cx.simulate_keystrokes("tab");
        editor.read_with(&cx, |editor, _| {
            assert_eq!(editor.text(), "let v = value.push");
            assert!(editor.completions.is_none());
        });
        // Accepting is one step to undo.
        cx.simulate_keystrokes("cmd-z");
        editor.read_with(&cx, |editor, _| assert_eq!(editor.text(), "let v = value.p"));

        // Escape closes the menu and nothing else; moving away closes it too.
        editor.update(&mut cx, |editor, cx| editor.show_completions(14, vec![completion("pop", "a")], cx));
        cx.simulate_keystrokes("escape");
        editor.update(&mut cx, |editor, cx| {
            assert!(editor.completions.is_none());
            editor.show_completions(14, vec![completion("pop", "a")], cx);
        });
        cx.simulate_keystrokes("left");
        editor.read_with(&cx, |editor, _| assert!(editor.completions.is_none()));
        // An offer for a word the cursor has left is not shown at all.
        editor.update(&mut cx, |editor, cx| {
            editor.show_completions(8, vec![completion("value", "a")], cx);
            assert!(editor.completions.is_none());
        });
    }

    #[gpui::test]
    fn several_edits_land_as_one_step_and_the_cursor_keeps_its_place(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, cx| Editor::new(Buffer::from_text("fn  main( ) {\n  let x=1;\n}\n"), cx));
        let editor = window.root(cx).unwrap();
        editor.update(cx, |editor, cx| {
            // The cursor is on the "x" of the second line.
            editor.go_to(2, 7, cx);
            editor.apply_edits(
                vec![
                    (21..22, " = ".to_string()),
                    (2..3, String::new()),
                    (9..10, String::new()),
                    (14..16, "    ".to_string()),
                    // An edit that changes nothing is no edit.
                    (0..2, "fn".to_string()),
                ],
                cx,
            );
            assert_eq!(editor.text(), "fn main() {\n    let x = 1;\n}\n");
            assert_eq!(editor.cursor_line_and_column(), (2, 9));
            assert_eq!(&editor.text()[editor.cursor()..editor.cursor() + 1], "x");
            // One undo takes all of it back.
            editor.undo(cx);
            assert_eq!(editor.text(), "fn  main( ) {\n  let x=1;\n}\n");
            editor.apply_edits(Vec::new(), cx);
            assert_eq!(editor.text(), "fn  main( ) {\n  let x=1;\n}\n");
        });
    }

    #[gpui::test]
    fn what_a_name_holds_is_shown_with_its_documentation(cx: &mut TestAppContext) {
        let text = "let sum = self.totals.first + other.len() + 12;\nlet ключ = 1;\n";
        let editor = cx.new(|cx| Editor::new(Buffer::from_text(text), cx));
        editor.update(cx, |editor, cx| {
            // The name the pointer is on is asked about with what it is a
            // part of, and what follows it is left out.
            let at = |word: &str| text.find(word).unwrap() + 1;
            assert_eq!(editor.expression_at(at("sum")).as_deref(), Some("sum"));
            assert_eq!(editor.expression_at(at("self")).as_deref(), Some("self"));
            assert_eq!(editor.expression_at(at("totals")).as_deref(), Some("self.totals"));
            assert_eq!(editor.expression_at(at("first")).as_deref(), Some("self.totals.first"));
            assert_eq!(editor.expression_at(at("len")).as_deref(), Some("other.len"));
            assert_eq!(editor.expression_at(text.find("люч").unwrap()).as_deref(), Some("ключ"));
            // The end of a name is still the name; a number is not one,
            // nor is what lies between names.
            assert_eq!(editor.expression_at(text.find(" = self").unwrap()).as_deref(), Some("sum"));
            assert_eq!(editor.expression_at(at("12")), None);
            assert_eq!(editor.expression_at(text.find("= self").unwrap()), None);
            assert_eq!(editor.expression_at(text.len() + 50), None);

            // The value is shown alone, or above the documentation.
            assert!(!editor.has_hover());
            editor.show_value(4, "sum = 7\n", cx);
            assert_eq!(editor.shown_value().as_deref(), Some("sum = 7"));
            assert!(editor.has_hover());
            editor.show_hover(4, "let sum: i32", cx);
            assert!(editor.close_hover(cx));
            assert!(!editor.has_hover() && editor.shown_value().is_none());
            editor.show_value(4, "  ", cx);
            assert!(!editor.has_hover());
        });
    }

    #[gpui::test]
    fn documentation_shows_under_the_name_and_goes_when_the_cursor_moves(cx: &mut TestAppContext) {
        cx.update(bind_keys);
        let mut buffer = Buffer::new_file(Path::new("a.rs"));
        buffer.replace(0..0, "fn main() {\n    helper();\n}\n");
        let window = cx.add_window(|window, cx| {
            let editor = Editor::new(buffer, cx);
            window.focus(&editor.focus_handle);
            editor
        });
        let editor = window.root(cx).unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        editor.update(&mut cx, |editor, cx| {
            assert!(editor.hover_view().is_none());
            editor.show_hover(16, "fn helper()\n\tDoes the work.\n", cx);
            let (_, text) = editor.hover_view().unwrap();
            assert_eq!(text, "fn helper()\n    Does the work.");
            // Nothing to show is not shown.
            editor.show_hover(16, "  \n", cx);
            assert!(editor.hover_view().is_some());
        });
        cx.simulate_keystrokes("right");
        editor.read_with(&cx, |editor, _| assert!(editor.hover_view().is_none()));

        // A long text is cut off.
        editor.update(&mut cx, |editor, cx| {
            editor.show_hover(16, &"line\n".repeat(100), cx);
            let (_, text) = editor.hover_view().unwrap();
            assert_eq!(text.lines().count(), MAX_HOVER_LINES + 1);
            assert!(text.ends_with("…"));
        });
        // Escape closes it without doing anything else.
        cx.simulate_keystrokes("escape");
        editor.read_with(&cx, |editor, _| assert!(editor.hover_view().is_none()));

        // The pointer resting on a name asks for its documentation.
        let asked = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        cx.update(|_, cx| {
            let asked = asked.clone();
            cx.subscribe(&editor, move |_, event, _| {
                if let EditorEvent::HoverRequested(offset) = event {
                    asked.borrow_mut().push(*offset);
                }
            })
            .detach();
        });
        let over_helper = editor.read_with(&cx, |editor, _| {
            let below = editor.point_below(18).unwrap();
            point(below.x, below.y - px(5.))
        });
        cx.simulate_mouse_move(over_helper, None, gpui::Modifiers::default());
        cx.executor().advance_clock(HOVER_DELAY * 2);
        cx.run_until_parked();
        assert_eq!(asked.borrow().len(), 1);
        assert!((16..22).contains(&asked.borrow()[0]), "{:?}", asked.borrow());
    }

    #[gpui::test]
    fn the_name_at_the_cursor_or_the_selection_is_looked_for_elsewhere(cx: &mut TestAppContext) {
        let mut buffer = Buffer::new_file(Path::new("a.rs"));
        buffer.replace(0..0, "let total = a + total_a; // total, 42\n\nnext");
        let window = cx.add_window(|_, cx| Editor::new(buffer, cx));
        let editor = window.root(cx).unwrap();
        editor.update(cx, |editor, cx| {
            let mut needle_at = |range: Range<usize>, editor: &mut Editor| {
                editor.select_range(range, cx);
                editor.occurrence_needle().map(|needle| (needle.text, needle.whole_words))
            };
            // Inside a name, at its start and right after it.
            let total = Some(("total".to_string(), true));
            assert_eq!(needle_at(6..6, editor), total);
            assert_eq!(needle_at(4..4, editor), total);
            assert_eq!(needle_at(9..9, editor), total);
            // A one-letter name counts; a number, a sign and a blank do not.
            assert_eq!(needle_at(12..12, editor), Some(("a".to_string(), true)));
            assert_eq!(needle_at(35..35, editor), None);
            assert_eq!(needle_at(11..11, editor), None);
            assert_eq!(needle_at(38..38, editor), None);
            // What is selected is looked for as it is, word or not, unless
            // it is a single character or runs over the end of a line.
            assert_eq!(needle_at(4..7, editor), Some(("tot".to_string(), false)));
            assert_eq!(needle_at(12..13, editor), None);
            assert_eq!(needle_at(30..42, editor), None);
        });

        let line = "let total = a + total_a; // total, a";
        let whole = |text: &str| Needle { text: text.to_string(), whole_words: true };
        let part = |text: &str| Needle { text: text.to_string(), whole_words: false };
        assert_eq!(occurrences(line, &whole("total")), [4..9, 28..33]);
        assert_eq!(occurrences(line, &part("total")), [4..9, 16..21, 28..33]);
        assert_eq!(occurrences(line, &whole("a")), [12..13, 35..36]);
        assert_eq!(occurrences("aaaa", &part("aa")), [0..2, 2..4]);
        assert_eq!(occurrences("éé é", &whole("é")), [5..7]);
        assert!(occurrences(line, &whole("missing")).is_empty());
    }

    #[gpui::test]
    fn the_bracket_at_the_cursor_finds_its_partner(cx: &mut TestAppContext) {
        let mut buffer = Buffer::new_file(Path::new("a.rs"));
        let text = "fn f(a: [u8; 2]) { g(\")\"); } // )";
        buffer.replace(0..0, text);
        let window = cx.add_window(|_, cx| Editor::new(buffer, cx));
        let editor = window.root(cx).unwrap();
        editor.update(cx, |editor, cx| {
            let mut pair_at = |offset: usize, editor: &mut Editor| {
                editor.select_range(offset..offset, cx);
                editor.matching_brackets()
            };
            // Before an opener, and after a closer.
            assert_eq!(pair_at(4, editor), Some((4, 15)));
            assert_eq!(pair_at(16, editor), Some((15, 4)));
            assert_eq!(pair_at(8, editor), Some((8, 14)));
            // Brackets in strings and comments do not pair with code.
            assert_eq!(pair_at(17, editor), Some((17, text.find(" //").unwrap() - 1)));
            assert_eq!(pair_at(20, editor), Some((20, 24)));
            assert_eq!(pair_at(22, editor), None);
            assert_eq!(pair_at(text.len(), editor), None);
            assert_eq!(pair_at(1, editor), None);
            // A selection has no single place to match from.
            editor.select_range(4..9, cx);
            assert_eq!(editor.matching_brackets(), None);
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn problems_are_kept_in_place_and_can_be_stepped_through(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, cx| Editor::new(Buffer::from_text("let a = b;\nlet c = d;\n"), cx));
        let editor = window.root(cx).unwrap();
        editor.update(cx, |editor, cx| {
            let problem = |range: Range<usize>, severity, message: &str| Diagnostic {
                range,
                severity,
                message: message.to_string(),
            };
            editor.set_diagnostics(
                vec![
                    problem(19..20, Severity::Warning, "unused"),
                    problem(8..9, Severity::Error, "unknown name"),
                    problem(8..8, Severity::Info, "hint"),
                ],
                cx,
            );
            assert_eq!(editor.problem_counts(), (1, 1));
            // The most serious problem under the cursor is the one reported.
            editor.go_to_problem(true, cx);
            assert_eq!(editor.cursor(), 8);
            assert_eq!(editor.diagnostic_at_cursor().unwrap().message, "unknown name");
            editor.go_to_problem(true, cx);
            assert_eq!(editor.diagnostic_at_cursor().unwrap().message, "unused");
            editor.go_to_problem(true, cx);
            assert_eq!(editor.cursor(), 8);
            editor.go_to_problem(false, cx);
            assert_eq!(editor.cursor(), 19);

            // Text typed above moves the problems along with their code.
            editor.replace(0..0, "// note\n", cx);
            let ranges: Vec<Range<usize>> = editor.diagnostics.iter().map(|d| d.range.clone()).collect();
            assert_eq!(ranges, [16..17, 16..17, 27..28]);
        });
        // The underlines are drawn without trouble.
        cx.run_until_parked();
    }
}
