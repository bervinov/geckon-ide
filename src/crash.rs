//! A log of the times geckon went down: when, where and with what message,
//! and how the program got there.
//!
//! It is written by the hook that runs when the program panics, before
//! anything else happens to the process, into a file beside the session.
//! Nothing of the user's text goes into it: a panic says where in geckon's
//! own code it happened and what that code had to say. The unsaved text is
//! looked after elsewhere, in [`crate::recovery`].

use std::backtrace::Backtrace;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// The log is cut back to its end when it grows past this.
const MAX_LOG_BYTES: u64 = 1024 * 1024;
/// How much of its end is kept then.
const KEPT_LOG_BYTES: usize = 256 * 1024;

/// Where the log is kept, given where the session is.
pub fn log_beside(session_file: &Path) -> PathBuf {
    session_file.with_file_name("crash.log")
}

/// From now on a panic is written down in `file` before the program goes
/// on to whatever a panic leads to.
pub fn install(file: PathBuf) {
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        let message = match (panic.payload().downcast_ref::<&str>(), panic.payload().downcast_ref::<String>()) {
            (Some(message), _) => message.to_string(),
            (_, Some(message)) => message.clone(),
            _ => "a panic that says nothing".to_string(),
        };
        let place = panic.location().map(|place| format!("{}:{}:{}", place.file(), place.line(), place.column()));
        let thread = std::thread::current();
        let entry = entry(SystemTime::now(), thread.name().unwrap_or("unnamed"), place.as_deref(), &message, &Backtrace::force_capture().to_string());
        // A log that cannot be written is not worth a second panic.
        append(&file, &entry).ok();
        before(panic);
    }));
}

/// What the log says of one crash.
fn entry(when: SystemTime, thread: &str, place: Option<&str>, message: &str, trace: &str) -> String {
    let seconds = when.duration_since(UNIX_EPOCH).map(|since| since.as_secs()).unwrap_or(0);
    format!(
        "==== {} UTC, geckon {} ====\nthread: {thread}\nat: {}\nmessage: {message}\n{}\n\n",
        date_and_time(seconds),
        env!("CARGO_PKG_VERSION"),
        place.unwrap_or("an unknown place"),
        trace.trim_end(),
    )
}

/// Adds an entry to the end of the log, first cutting a log that has grown
/// too long back to its last entries.
fn append(file: &Path, entry: &str) -> io::Result<()> {
    if let Some(folder) = file.parent() {
        fs::create_dir_all(folder)?;
    }
    if fs::metadata(file).is_ok_and(|log| log.len() > MAX_LOG_BYTES) {
        let log = fs::read(file)?;
        let end = &log[log.len() - KEPT_LOG_BYTES..];
        // From the first whole entry in what is kept.
        let start = end.windows(5).position(|bytes| bytes == b"\n====").map_or(0, |at| at + 1);
        fs::write(file, &end[start..])?;
    }
    fs::OpenOptions::new().create(true).append(true).open(file)?.write_all(entry.as_bytes())
}

/// Seconds since 1970 as a date and a time of day, in UTC.
fn date_and_time(seconds: u64) -> String {
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    // The civil calendar from a count of days, after Howard Hinnant's
    // `civil_from_days`: years are taken to start in March, so that the
    // leap day is the last day of one.
    let shifted = days + 719_468;
    let (era, day_of_era) = (shifted / 146_097, shifted % 146_097);
    let year_of_era = (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 { shifted_month + 3 } else { shifted_month - 9 };
    let year = year_of_era + era * 400 + u64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}", rest / 3600, rest % 3600 / 60, rest % 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::testing::TempProject;

    #[test]
    fn seconds_are_told_as_a_date() {
        assert_eq!(date_and_time(0), "1970-01-01 00:00:00");
        assert_eq!(date_and_time(951_782_400), "2000-02-29 00:00:00");
        assert_eq!(date_and_time(1_709_251_199), "2024-02-29 23:59:59");
        assert_eq!(date_and_time(1_796_400_245), "2026-12-04 16:04:05");
    }

    #[test]
    fn crashes_are_added_to_the_log_and_an_old_log_is_cut_back() {
        let state = TempProject::new(&[]);
        let file = log_beside(&state.path("state/session.json"));
        let when = UNIX_EPOCH + std::time::Duration::from_secs(1_796_400_245);
        let first = entry(when, "main", Some("src/editor.rs:10:5"), "index out of bounds", "0: geckon::editor::Editor::insert\n1: main\n");
        assert!(first.starts_with("==== 2026-12-04 16:04:05 UTC, geckon "));
        assert!(first.contains("thread: main\nat: src/editor.rs:10:5\nmessage: index out of bounds\n0: geckon::editor::Editor::insert\n1: main\n\n"));
        // The folder is made if it is not there, and entries follow one another.
        append(&file, &first).unwrap();
        let second = entry(when, "worker", None, "second", "");
        append(&file, &second).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), format!("{first}{second}"));
        assert!(second.contains("at: an unknown place\n"));

        // A log grown too long keeps whole entries from its end.
        let long = entry(when, "main", None, &"x".repeat(100_000), "");
        for _ in 0..11 {
            append(&file, &long).unwrap();
        }
        assert!(fs::metadata(&file).unwrap().len() > MAX_LOG_BYTES);
        append(&file, &second).unwrap();
        let log = fs::read_to_string(&file).unwrap();
        assert!(log.len() < KEPT_LOG_BYTES + second.len() + 1);
        assert!(log.starts_with("==== 2026-12-04"));
        assert!(log.ends_with(&second));
        assert_eq!(log.matches("====").count() % 2, 0);
    }

    #[test]
    fn a_panic_is_written_down_by_the_hook() {
        let state = TempProject::new(&[]);
        let file = state.path("crash.log");
        // The hook is the whole process's: it is put back as it was, and
        // only this thread's panic is looked for in the log.
        let before = std::panic::take_hook();
        install(file.clone());
        let outcome = std::thread::Builder::new()
            .name("doomed".to_string())
            .spawn(|| panic!("the reason it went down"))
            .unwrap()
            .join();
        drop(std::panic::take_hook());
        std::panic::set_hook(before);
        assert!(outcome.is_err());
        let log = fs::read_to_string(&file).unwrap();
        assert!(log.contains("thread: doomed\n"), "{log}");
        assert!(log.contains("message: the reason it went down\n"));
        assert!(log.contains("src/crash.rs:"));
    }
}
