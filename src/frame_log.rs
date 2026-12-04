//! A record, second by second, of what kept the app busy: how many frames it
//! drew, what input arrived, and which parts asked to be drawn again.
//!
//! It is kept only when the environment variable `GECKON_FRAME_LOG` names a
//! file to write it to, and holds nothing but counts.

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui::frame_stats::FrameStats;

/// The environment variable that names the file.
const VARIABLE: &str = "GECKON_FRAME_LOG";

type Counts = BTreeMap<&'static str, u64>;

/// What has happened since the last line was written. Absent when no log is
/// being kept.
static COUNTS: OnceLock<Mutex<Counts>> = OnceLock::new();

/// Begins the log, if the environment asks for one.
pub fn start() {
    let Some(path) = std::env::var_os(VARIABLE).filter(|path| !path.is_empty()) else {
        return;
    };
    let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) else {
        return;
    };
    if COUNTS.set(Mutex::default()).is_err() {
        return;
    }
    gpui::frame_stats::time_input();
    thread::spawn(move || {
        loop {
            thread::sleep(Duration::from_secs(1));
            let counts = COUNTS.get().map(|counts| std::mem::take(&mut *lock(counts)));
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
            let text = line(now, &counts.unwrap_or_default(), gpui::frame_stats::take());
            if writeln!(file, "{text}").is_err() {
                return;
            }
        }
    });
}

/// Whether a log is being kept.
pub fn is_on() -> bool {
    COUNTS.get().is_some()
}

/// Notes one more of `what`. Costs next to nothing when no log is kept.
pub fn count(what: &'static str) {
    if let Some(counts) = COUNTS.get() {
        *lock(counts).entry(what).or_default() += 1;
    }
}

fn lock(counts: &Mutex<Counts>) -> std::sync::MutexGuard<'_, Counts> {
    counts.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One line of the log: the time, in seconds since 1970, what the frame
/// clock did, and every count that is not zero. A second in which nothing
/// happened shows as a dash.
///
/// Of the clock: `ticks` is how often the display woke the window, `drawn`
/// the frames made anew and `shown` those sent to the screen again as they
/// were; `draw-us` is the time the drawing took, in millionths of a second,
/// and `slowest-us` the longest single frame. `answers` is how many frames
/// the display reported showing in answer to input, `delay-us` the time from
/// that input arriving to its frame being on the display, in all, and
/// `longest-delay-us` the longest such time; `off-beat-us` is how far those
/// moments were from the beat of the display, in all.
fn line(now: Duration, counts: &Counts, clock: FrameStats) -> String {
    let mut text = format!("{:.1}", now.as_secs_f64());
    if counts.is_empty() && clock == FrameStats::default() {
        text.push_str("  -");
    }
    let clock = [
        ("ticks", clock.ticks),
        ("drawn", clock.draws),
        ("shown", clock.presents),
        ("draw-us", clock.draw_time.as_micros() as u64),
        ("slowest-us", clock.longest_draw.as_micros() as u64),
        ("pauses", clock.pauses),
        ("answers", clock.shown_after_input),
        ("delay-us", clock.input_delay.as_micros() as u64),
        ("longest-delay-us", clock.longest_input_delay.as_micros() as u64),
        ("off-beat-us", clock.off_beat.as_micros() as u64),
    ];
    for (what, count) in clock {
        if count > 0 {
            text.push_str(&format!("  {what} {count}"));
        }
    }
    for (what, count) in counts {
        text.push_str(&format!("  {what} {count}"));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_lists_what_happened_in_the_second() {
        let now = Duration::from_millis(1_700_000_000_250);
        assert_eq!(line(now, &Counts::new(), FrameStats::default()), "1700000000.2  -");

        let counts = Counts::from([("frames", 118), ("in.move", 96), ("by.editor", 2)]);
        let clock = FrameStats {
            ticks: 120,
            draws: 118,
            draw_time: Duration::from_micros(94_400),
            longest_draw: Duration::from_micros(1_900),
            shown_after_input: 10,
            input_delay: Duration::from_micros(91_000),
            longest_input_delay: Duration::from_micros(12_500),
            ..FrameStats::default()
        };
        assert_eq!(
            line(now, &counts, clock),
            "1700000000.2  ticks 120  drawn 118  draw-us 94400  slowest-us 1900  answers 10  delay-us 91000  \
             longest-delay-us 12500  by.editor 2  frames 118  in.move 96"
        );
    }

    #[test]
    fn nothing_is_counted_when_no_log_is_kept() {
        assert!(!is_on());
        count("frames");
        assert!(COUNTS.get().is_none());
    }
}
