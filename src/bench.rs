//! The app driving itself, for measuring what it costs to run.
//!
//! With `GECKON_BENCH` naming a scenario, the window waits a moment, feeds
//! itself for a few seconds the input a person would give, and quits. The
//! input goes in where the system's own would, so the app does the same work
//! as when a person is at it. What that work cost is read from outside, and
//! from the frame log.

use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use gpui::{
    App, Context, Keystroke, Modifiers, MouseMoveEvent, Pixels, PlatformInput, Point, ScrollDelta,
    ScrollWheelEvent, TouchPhase, Window, point, px,
};

use crate::frame_log;
use crate::workspace::Workspace;

/// The environment variable that names the scenario.
const VARIABLE: &str = "GECKON_BENCH";
/// A file to open before the scenario starts.
const FILE_VARIABLE: &str = "GECKON_BENCH_FILE";

/// A size for the window, in points, as `1100x720`.
const WINDOW_VARIABLE: &str = "GECKON_BENCH_WINDOW";

/// The app settles for this long before the scenario starts.
const WARM_UP: Duration = Duration::from_secs(2);
/// How long the scenario runs.
const RUN: Duration = Duration::from_secs(8);
/// The window stays this long afterwards, for the last frames to come out.
const COOL_DOWN: Duration = Duration::from_secs(2);
/// Input arrives this often, as from a pointer on a 120 Hz display.
const STEP: Duration = Duration::from_micros(8_333);
/// A key is pressed once in this many steps: ten keys a second, a fast
/// typist's pace.
const STEPS_PER_KEY: u64 = 12;
/// The same for someone typing with thought: three keys a second.
const STEPS_PER_SLOW_KEY: u64 = 40;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Scenario {
    /// Nothing happens.
    Idle,
    /// The pointer moves over the text, where nothing reacts to it.
    Pointer,
    /// The pointer moves over the list of files, lighting up row after row.
    PointerOverFiles,
    /// The text is scrolled steadily downwards.
    Scroll,
    /// Text is typed at the pace of a fast typist.
    Type,
    /// Text is typed slowly, with the display left to rest between keys.
    TypeSlowly,
}

impl Scenario {
    fn named(name: &str) -> Option<Self> {
        Some(match name {
            "idle" => Self::Idle,
            "pointer" => Self::Pointer,
            "pointer-files" => Self::PointerOverFiles,
            "scroll" => Self::Scroll,
            "type" => Self::Type,
            "type-slowly" => Self::TypeSlowly,
            _ => return None,
        })
    }
}

/// The scenario the environment asks for, if any.
pub fn scenario() -> Option<Scenario> {
    static SCENARIO: OnceLock<Option<Scenario>> = OnceLock::new();
    *SCENARIO.get_or_init(|| Scenario::named(std::env::var(VARIABLE).ok()?.trim()))
}

/// Whether the app is driving itself. Language servers stay off then, so
/// that their work is not counted as the app's.
pub fn is_on() -> bool {
    scenario().is_some()
}

/// The size the environment asks the window to have, for seeing how what
/// the app costs goes with the number of pixels it draws.
pub fn window_size() -> Option<gpui::Size<Pixels>> {
    let asked = std::env::var(WINDOW_VARIABLE).ok()?;
    let (width, height) = asked.trim().split_once('x')?;
    let (width, height): (f32, f32) = (width.parse().ok()?, height.parse().ok()?);
    (width >= 300. && height >= 200.).then(|| gpui::size(px(width), px(height)))
}

/// Where the pointer is at `step`, in a window of `size`: somewhere that
/// moves a little with every step and comes back on itself.
fn pointer_at(scenario: Scenario, step: u64, size: gpui::Size<Pixels>) -> Point<Pixels> {
    // Runs from 0 to 1 and back, once in four seconds.
    let phase = (step % 480) as f32 / 240.;
    let sweep = if phase > 1. { 2. - phase } else { phase };
    match scenario {
        Scenario::PointerOverFiles => point(px(90.), px(70.) + (size.height - px(160.)) * sweep),
        _ => point(size.width * (0.42 + 0.3 * sweep), size.height * 0.5),
    }
}

/// Starts the scenario the environment asks for, if any.
pub fn start(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(scenario) = scenario() else {
        return;
    };
    if let Some(file) = std::env::var_os(FILE_VARIABLE).map(PathBuf::from) {
        workspace.open_path(&file, window, cx);
    }
    cx.spawn_in(window, async move |_, cx| {
        // The window has to be in front to be drawn and to take input.
        cx.background_executor().timer(WARM_UP / 2).await;
        cx.update(|window, cx| {
            cx.activate(true);
            window.activate_window();
        })
        .ok();
        cx.background_executor().timer(WARM_UP / 2).await;
        frame_log::count("bench.start");
        let started = Instant::now();
        if scenario == Scenario::Idle {
            // Not even this loop may wake the app while it is measured idle.
            cx.background_executor().timer(RUN).await;
        }
        let mut last = None;
        while started.elapsed() < RUN {
            // Input comes on the beat of the display, however long the last
            // of it took to handle; a beat that was missed is skipped.
            let step = (started.elapsed().as_nanos() / STEP.as_nanos()) as u64;
            // Outside any update of the workspace, as real input arrives.
            if last != Some(step) {
                cx.update(|window, cx| act(scenario, step, last, window, cx)).ok();
                last = Some(step);
            }
            let next = STEP * (step as u32 + 1);
            cx.background_executor().timer(next.saturating_sub(started.elapsed())).await;
        }
        frame_log::count("bench.end");
        cx.background_executor().timer(COOL_DOWN).await;
        cx.update(|_, cx| cx.quit()).ok();
    })
    .detach();
}

/// One step of the scenario: one event, given to the window as the system
/// would give it. `last` is the step before this one, if there was one.
fn act(scenario: Scenario, step: u64, last: Option<u64>, window: &mut Window, cx: &mut App) {
    let size = window.viewport_size();
    let position = pointer_at(scenario, step, size);
    let modifiers = Modifiers::default();
    match scenario {
        Scenario::Idle => {}
        Scenario::Pointer | Scenario::PointerOverFiles => {
            let moved = MouseMoveEvent { position, pressed_button: None, modifiers };
            window.dispatch_input(PlatformInput::MouseMove(moved), cx);
        }
        Scenario::Scroll => {
            let scrolled = ScrollWheelEvent {
                position: point(size.width * 0.55, size.height * 0.5),
                delta: ScrollDelta::Pixels(point(px(0.), px(-24.))),
                modifiers,
                touch_phase: TouchPhase::Moved,
            };
            window.dispatch_input(PlatformInput::ScrollWheel(scrolled), cx);
        }
        Scenario::Type | Scenario::TypeSlowly => {
            let steps = if scenario == Scenario::Type { STEPS_PER_KEY } else { STEPS_PER_SLOW_KEY };
            // A key whose beat was missed is pressed on the next one.
            if last.map(|last| last / steps) != Some(step / steps) {
                // A line of words, broken now and then.
                let key = match (step / steps) % 40 {
                    39 => "enter",
                    place if place % 6 == 5 => "space",
                    _ => "e",
                };
                if let Ok(keystroke) = Keystroke::parse(key) {
                    window.dispatch_keystroke(keystroke, cx);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui::size;

    use super::*;

    #[test]
    fn scenarios_are_known_by_name() {
        assert_eq!(Scenario::named("pointer"), Some(Scenario::Pointer));
        assert_eq!(Scenario::named("pointer-files"), Some(Scenario::PointerOverFiles));
        assert_eq!(Scenario::named("type"), Some(Scenario::Type));
        assert_eq!(Scenario::named("something else"), None);
        // Nothing asks for a scenario while the tests run.
        assert!(!is_on());
    }

    #[test]
    fn the_pointer_keeps_moving_and_stays_inside_the_window() {
        let window = size(px(1100.), px(720.));
        for scenario in [Scenario::Pointer, Scenario::PointerOverFiles] {
            let mut last = pointer_at(scenario, 0, window);
            for step in 1..1000 {
                let position = pointer_at(scenario, step, window);
                assert!(position != last, "the pointer stood still at step {step}");
                assert!(position.x > px(0.) && position.x < window.width);
                assert!(position.y > px(0.) && position.y < window.height);
                last = position;
            }
        }
    }
}
