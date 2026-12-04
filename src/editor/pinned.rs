//! The lines that head what is at the top of a file, kept in view there
//! while what they head is scrolled past: the `impl` and the `fn` one is
//! reading the middle of.
//!
//! As with folding, what heads a line is told from indentation alone: the
//! nearest line above that is indented less, and what heads that one in
//! turn.

use super::*;

/// Lines kept at the top at most.
pub(super) const MAX_PINNED: usize = 3;
/// How many lines above the top of the view are looked through for what
/// heads it. A head further away than this is not found, which costs a line
/// at the top of the view and nothing else.
const LOOKED_THROUGH: usize = 4000;
/// How far below a blank line the text it belongs with is looked for, and
/// how far above a line that only closes something the line that opened it.
const NEARBY: usize = 200;

/// The lines that head `line`, whose indentation is `level`, outermost
/// first, each with its own indentation.
fn heads_of(buffer: &Buffer, line: usize, mut level: usize) -> Vec<(usize, usize)> {
    let mut heads = Vec::new();
    for (above, cells) in buffer.indents_above(line, display::TAB_SIZE).take(LOOKED_THROUGH) {
        if level == 0 {
            break;
        }
        if cells < level {
            heads.push((above, cells));
            level = cells;
        }
    }
    heads.reverse();
    heads
}

/// The line to show for one that heads others. A line that begins by
/// closing a bracket, as `} else {` and `) -> Self {` do, carries on what a
/// line above began, and that line says more.
fn opening(buffer: &Buffer, head: usize) -> usize {
    let mut shown = head;
    loop {
        let text = buffer.line(shown);
        let Some(level) = folds::indent(&text).filter(|_| text.trim_start().starts_with([')', ']', '}'])) else {
            return shown;
        };
        // The nearest line above that is not indented further.
        let above = (shown.saturating_sub(NEARBY)..shown)
            .rev()
            .find_map(|above| Some((above, folds::indent(&buffer.line(above)).filter(|cells| *cells <= level)?)));
        match above {
            Some((above, cells)) if cells == level => shown = above,
            _ => return shown,
        }
    }
}

/// The lines to keep at the top of a view whose first row is `first_row`,
/// outermost first: those that head the first row they do not cover. There
/// are as many as it takes for that, so nothing is covered by a line that
/// is in view anyway, and `MAX_PINNED` at most.
pub(super) fn pinned(buffer: &Buffer, rows: &Rows, first_row: usize) -> Vec<usize> {
    let row_count = rows.count(buffer);
    // A blank line belongs with the text that follows it.
    let level_of = |line: usize| {
        let below = line..buffer.line_count().min(line + NEARBY);
        below.into_iter().find_map(|line| folds::indent(&buffer.line(line))).unwrap_or(0)
    };
    let mut heads: Vec<(usize, usize)> = Vec::new();
    for covered in 0..=MAX_PINNED {
        let row = first_row + covered;
        if row >= row_count {
            return Vec::new();
        }
        let line = rows.line(row);
        let level = level_of(line);
        if covered == 0 {
            heads = heads_of(buffer, line, level);
        } else {
            // One row down, what heads the row is what headed the one above
            // it and that row itself, less whatever is not indented less.
            let above = rows.line(row - 1);
            heads.extend(folds::indent(&buffer.line(above)).map(|cells| (above, cells)));
            heads.retain(|(_, cells)| *cells < level);
        }
        if heads.len() <= covered {
            break;
        }
    }
    heads.truncate(MAX_PINNED);
    heads.into_iter().map(|(line, _)| opening(buffer, line)).collect()
}

impl Editor {
    /// The lines kept at the top of the view in the last frame, numbered
    /// from one, outermost first.
    #[cfg(test)]
    pub fn pinned_lines(&self) -> Vec<usize> {
        let pinned = self.layout.as_ref().map(|layout| layout.pinned.iter().map(|line| line + 1).collect());
        pinned.unwrap_or_default()
    }

    /// The line kept at the top of the view that is drawn at `position`.
    pub(super) fn pinned_line_at(&self, position: Point<Pixels>) -> Option<usize> {
        let layout = self.layout.as_ref()?;
        let down = position.y - layout.bounds.top();
        if down < px(0.) || !layout.bounds.contains(&position) {
            return None;
        }
        layout.pinned.get((down / layout.line_height).floor() as usize).copied()
    }
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::*;

    const CODE: &str = "\
impl Shape {
    fn area(
        &self,
    ) -> f32 {
        let w = self.w;

        if w > 0. {
            let h = self.h;
            let a = w * h;
            a
        } else {
            let zero = 0.;
            let none = zero;
            none
        }
    }

    fn name(&self) -> &str {
        \"shape\"
    }
}

fn main() {}
";

    #[gpui::test]
    fn the_head_of_what_is_scrolled_past_stays_at_the_top(cx: &mut TestAppContext) {
        cx.update(bind_keys);
        // A function with a long loop in it, in an `impl`, then more to scroll through.
        let body = "            sum += 1.;\n".repeat(30);
        let text = format!(
            "impl Shape {{\n    fn area(&self) -> f32 {{\n        let mut sum = 0.;\n        for step in 0..9 {{\n\
             {body}        }}\n        sum\n    }}\n}}\n{}",
            "// end\n".repeat(100)
        );
        let mut buffer = Buffer::new_file(Path::new("a.rs"));
        buffer.replace(0..0, &text);
        let window = cx.add_window(|window, cx| {
            let editor = Editor::new(buffer, cx);
            window.focus(&editor.focus_handle);
            editor
        });
        let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        // Scrolls so that the row of `line`, numbered from one, is the first.
        let scroll_to = |line: usize, cx: &mut gpui::VisualTestContext| {
            window
                .update(cx, |editor, _, cx| {
                    editor.scroll.y = editor.layout.as_ref().unwrap().line_height * (line - 1) as f32;
                    cx.notify();
                })
                .unwrap();
            cx.run_until_parked();
        };
        // The lines kept at the top, the first row under them, and the row of the cursor.
        let view = |cx: &mut gpui::VisualTestContext| {
            cx.run_until_parked();
            window
                .update(cx, |editor, _, _| {
                    let layout = editor.layout.as_ref().unwrap();
                    let first = (editor.scroll.y / layout.line_height).floor() as usize;
                    let pinned = editor.pinned_lines();
                    let cursor = editor.buffer.offset_to_position(editor.cursor()).line;
                    (pinned.clone(), first + pinned.len() + 1, cursor + 1)
                })
                .unwrap()
        };

        assert_eq!(view(&mut cx).0, [] as [usize; 0]);
        scroll_to(11, &mut cx);
        assert_eq!(view(&mut cx).0, [1, 2, 4]);
        // Past the end of the loop, and then of the function, they go.
        scroll_to(35, &mut cx);
        assert_eq!(view(&mut cx).0, [1]);
        scroll_to(60, &mut cx);
        assert_eq!(view(&mut cx).0, [] as [usize; 0]);

        // A cursor moved up is kept in view under the lines at the top.
        window.update(&mut cx, |editor, _, cx| editor.go_to(30, 1, cx)).unwrap();
        scroll_to(26, &mut cx);
        for _ in 0..12 {
            cx.simulate_keystrokes("up");
            let (pinned, first_in_view, cursor) = view(&mut cx);
            assert_eq!(pinned, [1, 2, 4]);
            assert!(cursor >= first_in_view, "line {cursor} is under the lines kept above line {first_in_view}");
        }
        assert_eq!(view(&mut cx).2, 18);

        // A click on one of them goes to where it is.
        let on_second = window
            .update(&mut cx, |editor, _, _| {
                let layout = editor.layout.as_ref().unwrap();
                point(layout.bounds.left() + layout.gutter_width + px(40.), layout.bounds.top() + layout.line_height * 1.5)
            })
            .unwrap();
        cx.simulate_click(on_second, gpui::Modifiers::default());
        let (pinned, _, cursor) = view(&mut cx);
        assert_eq!((pinned, cursor), (vec![], 2));

        // The setting turns them off.
        scroll_to(11, &mut cx);
        assert_eq!(view(&mut cx).0, [1, 2, 4]);
        cx.update(|_, cx| {
            cx.set_global(crate::settings::Settings { sticky_scroll: false, ..Default::default() });
            cx.refresh_windows();
        });
        assert_eq!(view(&mut cx).0, [] as [usize; 0]);
    }

    /// What finding the lines to keep costs a frame. Run with
    /// `cargo test --release finding_the_pinned_lines -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn finding_the_pinned_lines() {
        use std::time::Instant;
        let function = "fn work() {\n    if ready {\n        go();\n        stop();\n    }\n}\n\n";
        let code = Buffer::from_text(&function.repeat(5000));
        // One head a long way up, further than is looked.
        let data = Buffer::from_text(&format!("{{\n{}}}\n", "    \"key\": 1,\n".repeat(35_000)));
        for (name, buffer) in [("code", &code), ("data", &data)] {
            let started = Instant::now();
            let mut kept = 0;
            for first in (10_000..20_000).step_by(10) {
                kept += super::pinned(buffer, &Rows::Lines, first).len();
            }
            println!("{name}: {:?} a frame, {kept} lines kept in 1000 frames", started.elapsed() / 1000);
        }
    }

    #[test]
    fn the_lines_that_head_the_top_of_the_view_are_found_from_indentation() {
        let buffer = Buffer::from_text(CODE);
        // The lines kept at the top, numbered from one, of a view that
        // starts at a line so numbered.
        let pinned = |first: usize| -> Vec<usize> {
            super::pinned(&buffer, &Rows::Lines, first - 1).into_iter().map(|line| line + 1).collect()
        };
        let none: [usize; 0] = [];
        // Nothing heads the first line.
        assert_eq!(pinned(1), none);
        // The kept lines lie over the first rows and head the row under
        // them: by the time `impl` covers the signature, the row below is
        // the end of that signature, which only `impl` heads.
        assert_eq!(pinned(2), [1]);
        // A function is shown by the line that opens it, not the one that
        // ends its arguments. A blank line belongs with what follows it.
        assert_eq!(pinned(5), [1, 2]);
        assert_eq!(pinned(6), [1, 2, 7]);
        assert_eq!(pinned(7), [1, 2, 7]);
        // `else` is shown by its `if`.
        assert_eq!(pinned(11), [1, 2, 7]);
        // Once a block ends under them, the lines that headed it go.
        assert_eq!(pinned(13), [1, 2]);
        assert_eq!(pinned(15), [1]);
        assert_eq!(pinned(16), [1]);
        // Something too short to be scrolled past is never kept.
        assert_eq!(pinned(18), [1]);
        assert_eq!(pinned(20), none);
        assert_eq!(pinned(23), none);
        assert_eq!(pinned(24), none);
    }
}
