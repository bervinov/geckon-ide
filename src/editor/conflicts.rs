//! The places a merge left both sides of a change in a file: tinted, and
//! each resolved by taking one side or both.

use gpui::Context;

use super::Editor;
use crate::git::{self, Conflict, Side};

impl Editor {
    /// Says whether git has the file as one with conflicts left by a merge.
    /// Only then is the text looked through for them.
    pub fn set_conflicted(&mut self, conflicted: bool, cx: &mut Context<Self>) {
        if self.conflicted != conflicted {
            self.conflicted = conflicted;
            self.conflicts_version = None;
            cx.notify();
        }
    }

    /// The conflicts in the text as it is now, if the file has any.
    pub fn conflicts(&mut self) -> &[Conflict] {
        let version = self.buffer.version();
        if self.conflicts_version != Some(version) {
            self.conflicts = if self.conflicted { git::conflicts(&self.buffer.text()) } else { Vec::new() };
            self.conflicts_version = Some(version);
        }
        &self.conflicts
    }

    /// Which conflict the cursor is in, counted from one, and how many
    /// there are.
    pub fn conflict_at_cursor(&mut self) -> Option<(usize, usize)> {
        let cursor = self.cursor();
        let conflicts = self.conflicts();
        let at = conflicts.iter().position(|conflict| conflict.whole.start <= cursor && cursor < conflict.whole.end)?;
        Some((at + 1, conflicts.len()))
    }

    /// Like [`Self::conflict_at_cursor`], from the conflicts as they were
    /// last looked for, which is at the latest when the tab was last drawn.
    pub fn conflict_at(&self) -> Option<(usize, usize)> {
        let cursor = self.cursor();
        let at = self.conflicts.iter().position(|conflict| conflict.whole.start <= cursor && cursor < conflict.whole.end)?;
        Some((at + 1, self.conflicts.len()))
    }

    /// Resolves the conflict the cursor is in by taking `side`, as one step
    /// that Cmd-Z takes back. False if the cursor is in none.
    pub fn take_side(&mut self, side: Side, cx: &mut Context<Self>) -> bool {
        let Some((at, _)) = self.conflict_at_cursor() else {
            return false;
        };
        let conflict = self.conflicts[at - 1].clone();
        let resolution = git::resolution(&self.buffer.text(), &conflict, side);
        self.replace(conflict.whole.clone(), &resolution, cx);
        self.select_range(conflict.whole.start..conflict.whole.start, cx);
        true
    }

    /// Puts the cursor at the start of the next conflict after it, or the
    /// first one. False if there is none.
    pub fn next_conflict(&mut self, cx: &mut Context<Self>) -> bool {
        let cursor = self.cursor();
        let conflicts = self.conflicts();
        let Some(next) = conflicts.iter().find(|conflict| conflict.whole.start > cursor).or(conflicts.first()) else {
            return false;
        };
        let start = next.whole.start;
        self.select_range(start..start, cx);
        true
    }
}
