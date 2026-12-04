//! Added for geckon: counts of what the frame clock did, for measuring how
//! much work and how many wake-ups a window costs, and a switch that turns
//! geckon's energy-saving changes off so that the two can be compared.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::Duration;

static TICKS: AtomicU64 = AtomicU64::new(0);
static DRAWS: AtomicU64 = AtomicU64::new(0);
static PRESENTS: AtomicU64 = AtomicU64::new(0);
static DRAW_NANOS: AtomicU64 = AtomicU64::new(0);
static LONGEST_DRAW_NANOS: AtomicU64 = AtomicU64::new(0);
static PAUSES: AtomicU64 = AtomicU64::new(0);
static SHOWN: AtomicU64 = AtomicU64::new(0);
static DELAY_NANOS: AtomicU64 = AtomicU64::new(0);
static LONGEST_DELAY_NANOS: AtomicU64 = AtomicU64::new(0);
static OFF_BEAT_NANOS: AtomicU64 = AtomicU64::new(0);
/// When the display last reported showing a timed frame, as bits.
static LAST_SHOWN_AT: AtomicU64 = AtomicU64::new(0);

/// Whether the delay from input to screen is being measured.
static TIMING_INPUT: AtomicBool = AtomicBool::new(false);
/// When the oldest input not yet answered by a frame arrived, as the bits
/// of a time on the display's clock; zero when there is none.
static INPUT_AT: AtomicU64 = AtomicU64::new(0);
/// The same for the frame being sent to the screen right now.
static ANSWERED_INPUT_AT: AtomicU64 = AtomicU64::new(0);

/// What happened since the counts were last taken.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FrameStats {
    /// Times the display's clock woke the window to ask whether it had
    /// anything to show.
    pub ticks: u64,
    /// Frames laid out and painted anew.
    pub draws: u64,
    /// Frames sent to the screen again without being drawn anew.
    pub presents: u64,
    /// The time spent drawing those frames, in all.
    pub draw_time: Duration,
    /// The slowest single frame.
    pub longest_draw: Duration,
    /// Times the clock was stopped because there was nothing to show.
    pub pauses: u64,
    /// Frames drawn in answer to input that the display reported showing.
    /// Counted only after `time_input` asked for it.
    pub shown_after_input: u64,
    /// The time from the input arriving to its frame being on the display,
    /// in all, for those frames.
    pub input_delay: Duration,
    /// The longest such time.
    pub longest_input_delay: Duration,
    /// How far, in all, the moments the display reported for those frames
    /// were from the beat of a display that refreshes `GECKON_REFRESH_HZ`
    /// times a second (120 unless set), each measured from the frame before.
    /// Near nothing when the moments are refreshes of the display; about a
    /// quarter of a refresh per frame when they are not.
    pub off_beat: Duration,
}

/// Returns the counts and starts them again from zero.
pub fn take() -> FrameStats {
    FrameStats {
        ticks: TICKS.swap(0, Relaxed),
        draws: DRAWS.swap(0, Relaxed),
        presents: PRESENTS.swap(0, Relaxed),
        draw_time: Duration::from_nanos(DRAW_NANOS.swap(0, Relaxed)),
        longest_draw: Duration::from_nanos(LONGEST_DRAW_NANOS.swap(0, Relaxed)),
        pauses: PAUSES.swap(0, Relaxed),
        shown_after_input: SHOWN.swap(0, Relaxed),
        input_delay: Duration::from_nanos(DELAY_NANOS.swap(0, Relaxed)),
        longest_input_delay: Duration::from_nanos(LONGEST_DELAY_NANOS.swap(0, Relaxed)),
        off_beat: Duration::from_nanos(OFF_BEAT_NANOS.swap(0, Relaxed)),
    }
}

/// Asks for the delay from input to screen to be measured from now on: the
/// time from an input event reaching the window to the display reporting
/// that the frame drawn in answer is on it.
pub fn time_input() {
    TIMING_INPUT.store(true, Relaxed);
}

/// For how long after input the window goes on sending its frame to the
/// screen at every tick, though nothing in it changes. GPUI does this for a
/// second, so that a display that slows down when nothing moves is at full
/// rate when the next key comes. Measured on a 120 Hz MacBook display, it
/// does the opposite of what it is for: the frames sent again fill the
/// queue ahead of the one that answers the next key, which then reaches the
/// screen some 12 ms later than with no frames sent again (40 ms against
/// 28), and typing costs two to four times the energy. So geckon sends none.
/// `GECKON_PRESENT_AFTER_INPUT_MS` sets another length, and
/// `GECKON_STEADY_FRAMES` brings the second back.
pub fn present_after_input() -> Duration {
    static LENGTH: OnceLock<Duration> = OnceLock::new();
    *LENGTH.get_or_init(|| {
        let usual = if steady() { 1000 } else { 0 };
        Duration::from_millis(trial("GECKON_PRESENT_AFTER_INPUT_MS").unwrap_or(usual))
    })
}

/// How many frames the layer keeps for the screen at once. GPUI keeps
/// three; with two, one frame fewer can wait ahead of the newest, which on
/// a 120 Hz display brings a scrolled frame to the screen 8 ms sooner, and
/// the window holds one buffer of its own size less. `GECKON_DRAWABLES`
/// sets another number, and `GECKON_STEADY_FRAMES` brings the three back.
pub(crate) fn drawables() -> u64 {
    let usual = if steady() { 3 } else { 2 };
    trial("GECKON_DRAWABLES").filter(|count| (2..=3).contains(count)).unwrap_or(usual)
}

/// True when the environment asks for frames as GPUI first made them: the
/// clock never stops, and a moving pointer counts as input. Set
/// `GECKON_STEADY_FRAMES` to anything but nothing to ask for that.
pub fn steady() -> bool {
    static STEADY: OnceLock<bool> = OnceLock::new();
    *STEADY.get_or_init(|| std::env::var_os("GECKON_STEADY_FRAMES").is_some_and(|value| !value.is_empty()))
}

pub(crate) fn tick() {
    TICKS.fetch_add(1, Relaxed);
}

pub(crate) fn drew(took: Duration) {
    let nanos = took.as_nanos() as u64;
    DRAWS.fetch_add(1, Relaxed);
    DRAW_NANOS.fetch_add(nanos, Relaxed);
    LONGEST_DRAW_NANOS.fetch_max(nanos, Relaxed);
}

pub(crate) fn presented() {
    PRESENTS.fetch_add(1, Relaxed);
}

pub(crate) fn paused() {
    PAUSES.fetch_add(1, Relaxed);
}

/// A whole number the environment sets, for trying a setting out.
pub(crate) fn trial(variable: &str) -> Option<u64> {
    std::env::var(variable).ok()?.trim().parse().ok()
}

#[cfg(target_os = "macos")]
#[link(name = "QuartzCore", kind = "framework")]
unsafe extern "C" {
    /// The time on the clock the display reports its frames by, in seconds.
    fn CACurrentMediaTime() -> f64;
}

/// Input has reached the window. The oldest input waiting for a frame is
/// the one timed.
pub(crate) fn input_arrived() {
    #[cfg(target_os = "macos")]
    if TIMING_INPUT.load(Relaxed) {
        let now = unsafe { CACurrentMediaTime() };
        let _ = INPUT_AT.compare_exchange(0, now.to_bits(), Relaxed, Relaxed);
    }
}

/// A frame was drawn and is about to be sent to the screen: it answers the
/// input that was waiting.
pub(crate) fn frame_answers_input() {
    ANSWERED_INPUT_AT.store(INPUT_AT.swap(0, Relaxed), Relaxed);
}

/// A tick passed with nothing to draw: the input that was waiting changed
/// nothing on screen, and no frame will answer it.
pub(crate) fn input_changed_nothing() {
    INPUT_AT.store(0, Relaxed);
}

/// When the input arrived that the frame now being sent answers, if it
/// answers any and the delay is being measured. Taken once per frame.
pub(crate) fn take_answered_input() -> Option<f64> {
    match ANSWERED_INPUT_AT.swap(0, Relaxed) {
        0 => None,
        bits => Some(f64::from_bits(bits)),
    }
}

/// The display showed, at `shown_at` on its clock, a frame answering input
/// that arrived at `input_at`.
pub(crate) fn shown_after_input(input_at: f64, shown_at: f64) {
    if shown_at > input_at {
        let nanos = ((shown_at - input_at) * 1e9) as u64;
        SHOWN.fetch_add(1, Relaxed);
        DELAY_NANOS.fetch_add(nanos, Relaxed);
        LONGEST_DELAY_NANOS.fetch_max(nanos, Relaxed);
        let last = f64::from_bits(LAST_SHOWN_AT.swap(shown_at.to_bits(), Relaxed));
        if last > 0. && shown_at > last {
            static REFRESH: OnceLock<f64> = OnceLock::new();
            let refresh = 1. / *REFRESH.get_or_init(|| trial("GECKON_REFRESH_HZ").unwrap_or(120) as f64);
            let beats = (shown_at - last) / refresh;
            OFF_BEAT_NANOS.fetch_add(((beats - beats.round()).abs() * refresh * 1e9) as u64, Relaxed);
        }
    }
}

/// Where geckon's startup log wants to hear of the moments inside GPUI on
/// the way to the first frame on screen: the moment's name, and how long
/// before the call it came. Unset, and so free, unless the log is kept.
static STARTUP: OnceLock<fn(&'static str, Duration)> = OnceLock::new();
/// How many frames have been sent to the screen, counted only while the
/// startup log is kept.
static FRAMES_SENT: AtomicU64 = AtomicU64::new(0);
/// The first frames are followed to the screen, for the startup log: the
/// first one sent is not always the first one shown.
const FRAMES_FOLLOWED: u64 = 8;

/// Asks for the moments on the way to the first frame on screen to be told
/// to `mark`: the shaders loaded, the pipelines and the renderer made, the
/// window shown and first active, and the first frame sent and shown.
/// `mark` may be called from any thread.
pub fn on_startup(mark: fn(&'static str, Duration)) {
    STARTUP.set(mark).ok();
}

/// Tells the startup log, if one is kept, that `moment` has come.
pub(crate) fn startup(moment: &'static str) {
    if let Some(mark) = STARTUP.get() {
        mark(moment, Duration::ZERO);
    }
}

/// Which frame, counting from zero, is about to be sent to the screen, if
/// it is one of the first and the startup log is kept.
pub(crate) fn sending_startup_frame() -> Option<u64> {
    STARTUP.get()?;
    let frame = FRAMES_SENT.fetch_add(1, Relaxed);
    (frame < FRAMES_FOLLOWED).then_some(frame)
}

/// The display says it showed one of the first frames at `shown_at` on its
/// clock, or, with zero, that the frame was never shown. Frames sent before
/// the app is active are never reported as shown, though the window shows
/// the last of them when it comes on screen; the first reported is the one
/// drawn after the window became active.
pub(crate) fn startup_frame_shown(frame: u64, shown_at: f64) {
    if shown_at > 0. {
        #[cfg(target_os = "macos")]
        if let Some(mark) = STARTUP.get() {
            let ago = (unsafe { CACurrentMediaTime() } - shown_at).max(0.);
            mark("first frame shown", Duration::from_secs_f64(ago));
        }
    } else if frame == 0 {
        startup("first frame sent was not shown");
    }
}
