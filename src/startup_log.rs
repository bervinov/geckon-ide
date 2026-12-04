//! A record of where the time goes between the process starting and the
//! first frame on screen, phase by phase.
//!
//! It is kept only when the environment variable `GECKON_STARTUP_LOG` names
//! a file; each launch adds a block of lines to it. Otherwise every call here
//! returns at once. With `GECKON_QUIT_AFTER_FIRST_FRAME` set as well, the app
//! quits by itself once the first frame is on screen and the folder has been
//! listed, so that launches can be timed with nobody at the machine.

use std::fs::OpenOptions;
use std::io::Write;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui::App;

/// The environment variable that names the file.
const VARIABLE: &str = "GECKON_STARTUP_LOG";
/// The environment variable that asks the app to quit after its first frame.
const QUIT_VARIABLE: &str = "GECKON_QUIT_AFTER_FIRST_FRAME";

/// The moment the log is written, if the folder has not been listed by then.
const PATIENCE: Duration = Duration::from_secs(3);
/// How often the main thread looks whether the log is complete.
const LOOK: Duration = Duration::from_millis(5);
/// How long after the first frame was sent the display is waited for.
const UNSEEN: Duration = Duration::from_millis(200);

struct Log {
    file: std::path::PathBuf,
    /// When `start` was called, at the top of `main`.
    began: Instant,
    /// How long the process had been running by then, as far as the system
    /// can say: what the loader and the code before `main` took.
    before_main: Option<Duration>,
    /// Each phase once, at its first moment, measured from `began`.
    marks: Mutex<Vec<(&'static str, Duration)>>,
}

static LOG: OnceLock<Log> = OnceLock::new();

/// Begins the log, if the environment asks for one. To be called first in
/// `main`, so that the time before it is told apart from the time after.
pub fn start() {
    let Some(file) = std::env::var_os(VARIABLE).filter(|file| !file.is_empty()) else {
        return;
    };
    let began = Instant::now();
    let before_main = process_age();
    let log = Log { file: file.into(), began, before_main, marks: Mutex::default() };
    if LOG.set(log).is_ok() {
        gpui::frame_stats::on_startup(mark_before);
    }
}

/// Whether a log is being kept.
pub fn is_on() -> bool {
    LOG.get().is_some()
}

/// Notes that `phase` has come, the first time only. Costs next to nothing
/// when no log is kept, and may be called from any thread.
pub fn mark(phase: &'static str) {
    mark_before(phase, Duration::ZERO);
}

/// Notes that `phase` came `ago` before now, the first time only.
fn mark_before(phase: &'static str, ago: Duration) {
    let Some(log) = LOG.get() else {
        return;
    };
    let at = log.began.elapsed().saturating_sub(ago);
    let mut marks = log.marks.lock().unwrap_or_else(PoisonError::into_inner);
    if !marks.iter().any(|(seen, _)| *seen == phase) {
        marks.push((phase, at));
    }
}

fn has(phase: &str) -> bool {
    LOG.get().is_some_and(|log| log.marks.lock().unwrap_or_else(PoisonError::into_inner).iter().any(|(seen, _)| *seen == phase))
}

/// Writes the log once the first frame is on screen and the folder, if one
/// was opened, has been listed, and quits then if the environment asks for
/// it. To be called once the window is open.
pub fn finish_when_shown(cx: &mut App) {
    if !is_on() {
        return;
    }
    let quit = std::env::var_os(QUIT_VARIABLE).is_some_and(|value| !value.is_empty());
    cx.spawn(async move |cx| {
        let waited = Instant::now();
        let mut sent_at = None;
        loop {
            cx.background_executor().timer(LOOK).await;
            if sent_at.is_none() && has("first frame sent") {
                sent_at = Some(Instant::now());
            }
            // The display never says it showed a frame while the screen is
            // locked, so then a frame sent a while ago is taken as shown.
            let shown = has("first frame shown") || sent_at.is_some_and(|at| at.elapsed() > UNSEEN);
            // Not every launch opens a folder; those that do are timed until
            // its files are known too, which is when the tree is complete.
            let listed = has("folder listed") || !has("folder listing");
            if (shown && listed) || waited.elapsed() > PATIENCE {
                break;
            }
        }
        write();
        if quit {
            cx.update(|cx| cx.quit()).ok();
        }
    })
    .detach();
}

/// Adds this launch's block to the file.
fn write() {
    let Some(log) = LOG.get() else {
        return;
    };
    let marks = log.marks.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let started = now.saturating_sub(log.began.elapsed() + log.before_main.unwrap_or_default());
    let text = block(started, std::process::id(), log.before_main, &marks);
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&log.file) {
        file.write_all(text.as_bytes()).ok();
    }
}

/// One launch: a line with when the process started, in seconds since 1970,
/// and its number; then each phase with the time since the process started
/// and since the phase before, in milliseconds. When the system did not say
/// when the process started, times are from `main`.
fn block(started: Duration, pid: u32, before_main: Option<Duration>, marks: &[(&'static str, Duration)]) -> String {
    let offset = before_main.unwrap_or_default();
    let mut marks = marks.to_vec();
    marks.sort_by_key(|(_, at)| *at);
    let mut text = format!("launch {:.4} pid {pid}\n", started.as_secs_f64());
    let mut last = Duration::ZERO;
    let mut line = |phase: &str, at: Duration| {
        let step = at.saturating_sub(last);
        text.push_str(&format!("{:8.1} {:+7.1}  {phase}\n", ms(at), ms(step)));
        last = at;
    };
    if before_main.is_some() {
        line("process started", Duration::ZERO);
    }
    line("main", offset);
    for (phase, at) in marks {
        line(phase, offset + at);
    }
    text
}

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.
}

/// How long ago the system started this process.
#[cfg(target_os = "macos")]
fn process_age() -> Option<Duration> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // The process's own record, which holds when it was started on the
    // clock of the wall; there is no other clock it is kept by.
    let filled = unsafe {
        libc::proc_pidinfo(std::process::id() as libc::c_int, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size)
    };
    if filled != size {
        return None;
    }
    let started = UNIX_EPOCH + Duration::from_secs(info.pbi_start_tvsec) + Duration::from_micros(info.pbi_start_tvusec);
    SystemTime::now().duration_since(started).ok()
}

#[cfg(not(target_os = "macos"))]
fn process_age() -> Option<Duration> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_block_gives_each_phase_from_the_start_and_from_the_one_before() {
        let marks = [("window shown", Duration::from_millis(60)), ("app made", Duration::from_millis(20))];
        assert_eq!(
            block(Duration::from_millis(1_700_000_000_250), 42, Some(Duration::from_millis(15)), &marks),
            "launch 1700000000.2500 pid 42\n     0.0    +0.0  process started\n    15.0   +15.0  main\n    35.0   +20.0  app made\n    75.0   +40.0  window shown\n"
        );
        assert_eq!(block(Duration::ZERO, 7, None, &[]), "launch 0.0000 pid 7\n     0.0    +0.0  main\n");
    }

    #[test]
    fn the_process_knows_how_long_it_has_been_running() {
        #[cfg(target_os = "macos")]
        assert!(process_age().is_some_and(|age| age < Duration::from_secs(3600)));
    }

    #[test]
    fn nothing_is_noted_when_no_log_is_kept() {
        assert!(!is_on());
        mark("main");
        assert!(!has("main"));
    }
}
