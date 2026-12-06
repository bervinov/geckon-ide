//! Running a shell command for the model, with a time limit and a way to
//! stop it.

use std::io::{self, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// How much of a command's output is kept: the start and the end, which is
/// where builds and test runs say what matters.
const KEPT_HEAD_BYTES: usize = 8_000;
const KEPT_TAIL_BYTES: usize = 24_000;
/// How much of the output of [`run_whole`] is kept: what goes past it is
/// a runaway, not a report.
const WHOLE_HEAD_BYTES: usize = 8_000;
const WHOLE_TAIL_BYTES: usize = 64_000_000;

#[derive(Debug, PartialEq)]
pub struct Finished {
    /// What the command printed, standard output and errors together.
    pub output: String,
    /// The exit code, or `None` if the command was killed.
    pub exit_code: Option<i32>,
    pub timed_out: bool,
}

/// Runs `command` in the user's shell with `folder` as the working directory
/// and waits for it. The command gets no input. It is killed, together with
/// whatever it started, when `timeout` runs out or `cancelled` is set.
pub fn run(command: &str, folder: &Path, timeout: Duration, cancelled: &AtomicBool) -> io::Result<Finished> {
    run_keeping(command, folder, timeout, cancelled, (KEPT_HEAD_BYTES, KEPT_TAIL_BYTES))
}

/// [`run`], keeping the whole of the output up to 64 MB rather than its
/// start and end: for output that is read, such as a test runner's report
/// in JSON, where what matters can be anywhere.
pub fn run_whole(command: &str, folder: &Path, timeout: Duration, cancelled: &AtomicBool) -> io::Result<Finished> {
    run_keeping(command, folder, timeout, cancelled, (WHOLE_HEAD_BYTES, WHOLE_TAIL_BYTES))
}

#[cfg(unix)]
fn run_keeping(
    command: &str,
    folder: &Path,
    timeout: Duration,
    cancelled: &AtomicBool,
    kept: (usize, usize),
) -> io::Result<Finished> {
    let (mut reader, mut child) = start(command, folder)?;
    let output = thread::spawn(move || {
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).ok();
        bytes
    });

    let started = Instant::now();
    let mut timed_out = false;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        timed_out = started.elapsed() >= timeout;
        if timed_out || cancelled.load(Ordering::Relaxed) {
            // A negative id addresses the process group.
            Command::new("/bin/kill")
                .args(["-KILL", "--", &format!("-{}", child.id())])
                .status()
                .ok();
            break child.wait()?;
        }
        thread::sleep(Duration::from_millis(20));
    };
    let bytes = output.join().unwrap_or_default();
    Ok(Finished {
        output: shorten(&String::from_utf8_lossy(&bytes), kept),
        exit_code: status.code(),
        timed_out,
    })
}

/// Starts `command` in the user's shell, in a process group of its own,
/// with its output and errors going down one pipe, whose reading end is
/// returned.
#[cfg(unix)]
fn start(command: &str, folder: &Path) -> io::Result<(io::PipeReader, std::process::Child)> {
    use std::os::unix::process::CommandExt;

    // A login shell, so that PATH is what the user has in a terminal even
    // when geckon was started from the Dock.
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".to_string());
    let (reader, writer) = io::pipe()?;
    let mut shell = Command::new(shell);
    shell
        .args(["-l", "-c", command])
        .current_dir(folder)
        .stdin(Stdio::null())
        .stdout(writer.try_clone()?)
        .stderr(writer)
        // Its own process group, so that the whole tree can be killed.
        .process_group(0);
    let child = shell.spawn()?;
    // Dropping the `Command` closes this side's copies of the pipe, so
    // reading ends when the last process holding it exits.
    Ok((reader, child))
}

/// What one run of a command cost.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Cost {
    /// From its start to its end, by the clock.
    pub time: Duration,
    /// Processor time, of the command and of what it started and waited
    /// for, on every core together: more than `time` when it ran on several.
    pub processor: Duration,
    /// The most memory any one of its processes held, in bytes.
    pub memory: u64,
}

/// [`run`], and what the run cost. The end of the command is waited for,
/// not looked for every so often, so the time is exact; what the command
/// leaves running is killed when its shell ends.
#[cfg(unix)]
pub fn run_timed(command: &str, folder: &Path, timeout: Duration, cancelled: &AtomicBool) -> io::Result<(Finished, Cost)> {
    use std::os::unix::process::ExitStatusExt;
    use std::sync::{Condvar, Mutex};

    let started = Instant::now();
    let (mut reader, child) = start(command, folder)?;
    let output = thread::spawn(move || {
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).ok();
        bytes
    });
    let id = child.id() as libc::pid_t;
    // A negative id addresses the process group.
    let kill = || unsafe { libc::kill(-id, libc::SIGKILL) };

    // Whether the shell has ended. Held while the watch below kills, so
    // that nothing is killed once the shell's id may be someone else's.
    let ended = (Mutex::new(false), Condvar::new());
    let timed_out = AtomicBool::new(false);
    let waited = thread::scope(|scope| {
        scope.spawn(|| {
            let mut over = ended.0.lock().unwrap();
            while !*over {
                let late = started.elapsed() >= timeout;
                if late || cancelled.load(Ordering::Relaxed) {
                    timed_out.store(late, Ordering::Relaxed);
                    kill();
                    return;
                }
                over = ended.1.wait_timeout(over, Duration::from_millis(20)).unwrap().0;
            }
        });
        // First without taking the shell's end, which keeps its id its own
        // while the clock is read and what it left running is killed.
        let outcome = loop {
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            if unsafe { libc::waitid(libc::P_PID, id as libc::id_t, &mut info, libc::WEXITED | libc::WNOWAIT) } == 0 {
                break Ok(started.elapsed());
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                break Err(error);
            }
        };
        *ended.0.lock().unwrap() = true;
        ended.1.notify_all();
        kill();
        let time = outcome?;
        let mut status = 0;
        let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
        loop {
            if unsafe { libc::wait4(id, &mut status, 0, &mut usage) } == id {
                break;
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
        Ok((time, status, usage))
    });
    let (time, status, usage) = waited?;
    let bytes = output.join().unwrap_or_default();
    let spent = |time: libc::timeval| Duration::new(time.tv_sec as u64, time.tv_usec as u32 * 1000);
    // macOS counts the most memory held in bytes, the others in kilobytes.
    let unit = if cfg!(target_os = "macos") { 1 } else { 1024 };
    let finished = Finished {
        output: shorten(&String::from_utf8_lossy(&bytes), (KEPT_HEAD_BYTES, KEPT_TAIL_BYTES)),
        exit_code: std::process::ExitStatus::from_raw(status).code(),
        timed_out: timed_out.load(Ordering::Relaxed),
    };
    let cost = Cost {
        time,
        processor: spent(usage.ru_utime) + spent(usage.ru_stime),
        memory: usage.ru_maxrss.max(0) as u64 * unit,
    };
    Ok((finished, cost))
}

#[cfg(not(unix))]
pub fn run_timed(_: &str, _: &Path, _: Duration, _: &AtomicBool) -> io::Result<(Finished, Cost)> {
    Err(io::Error::other("running commands is not supported on this system"))
}

#[cfg(not(unix))]
fn run_keeping(_: &str, _: &Path, _: Duration, _: &AtomicBool, _: (usize, usize)) -> io::Result<Finished> {
    Err(io::Error::other("running commands is not supported on this system"))
}

/// Cuts the middle out of output too long to keep whole, keeping as many
/// bytes of its start and of its end as `kept` says.
fn shorten(output: &str, (kept_head, kept_tail): (usize, usize)) -> String {
    if output.len() <= kept_head + kept_tail {
        return output.to_string();
    }
    let mut head = kept_head;
    while !output.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = output.len() - kept_tail;
    while !output.is_char_boundary(tail) {
        tail += 1;
    }
    format!(
        "{}\n[… {} bytes of output left out …]\n{}",
        &output[..head],
        tail - head,
        &output[tail..]
    )
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::project::testing::TempProject;

    fn run_in(folder: &TempProject, command: &str) -> Finished {
        let never = AtomicBool::new(false);
        run(command, &folder.root, Duration::from_secs(30), &never).unwrap()
    }

    #[test]
    fn a_command_runs_in_the_folder_and_reports_back() {
        let folder = TempProject::new(&[("note.txt", "hello\n")]);
        let finished = run_in(&folder, "cat note.txt; echo oops >&2; exit 3");
        assert_eq!(finished.exit_code, Some(3));
        assert!(!finished.timed_out);
        // Output and errors come back together.
        assert!(finished.output.contains("hello\n") && finished.output.contains("oops\n"), "{finished:?}");

        let finished = run_in(&folder, "echo made > new.txt");
        assert_eq!(finished.exit_code, Some(0));
        assert_eq!(folder.read("new.txt"), "made\n");
        // There is nothing to read from, so a command cannot hang on input.
        assert_eq!(run_in(&folder, "cat").exit_code, Some(0));
    }

    #[test]
    fn a_timed_run_says_what_the_command_cost() {
        let folder = TempProject::new(&[("note.txt", "hello\n")]);
        let never = AtomicBool::new(false);
        let timed = |command: &str| run_timed(command, &folder.root, Duration::from_secs(30), &never).unwrap();

        // Waiting costs time and no processor.
        let (finished, idle) = timed("cat note.txt; sleep 0.3");
        assert_eq!((finished.exit_code, finished.timed_out), (Some(0), false));
        assert_eq!(finished.output, "hello\n");
        assert!(idle.time >= Duration::from_millis(300) && idle.time < Duration::from_secs(5), "{idle:?}");
        assert!(idle.processor < Duration::from_millis(250), "{idle:?}");
        assert!(idle.memory > 100_000, "{idle:?}");

        // Work costs processor, and what the shell started counts as its own.
        let (finished, busy) = timed("/bin/sh -c 'i=0; while [ $i -lt 200000 ]; do i=$((i+1)); done'; exit 4");
        assert_eq!(finished.exit_code, Some(4));
        assert!(busy.processor > idle.processor + Duration::from_millis(20), "{busy:?} {idle:?}");
        assert!(busy.processor <= busy.time + Duration::from_millis(50), "{busy:?}");
    }

    #[test]
    fn a_timed_run_ends_with_its_shell_or_when_its_time_is_up() {
        let folder = TempProject::new(&[]);
        let never = AtomicBool::new(false);
        // What the command leaves behind holds the output open; it goes
        // with the shell rather than keep the run waiting.
        let started = Instant::now();
        let (finished, cost) = run_timed("sleep 30 & echo left", &folder.root, Duration::from_secs(60), &never).unwrap();
        assert!(started.elapsed() < Duration::from_secs(10));
        assert_eq!((finished.exit_code, finished.output.as_str()), (Some(0), "left\n"));
        assert!(cost.time < Duration::from_secs(5));

        let started = Instant::now();
        let (finished, _) = run_timed("echo started; sleep 30; echo late", &folder.root, Duration::from_millis(400), &never).unwrap();
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(finished.timed_out && finished.exit_code.is_none());
        assert!(finished.output.contains("started") && !finished.output.contains("late"));

        let stopped = AtomicBool::new(true);
        let started = Instant::now();
        let (finished, _) = run_timed("sleep 30", &folder.root, Duration::from_secs(60), &stopped).unwrap();
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(!finished.timed_out && finished.exit_code.is_none());
    }

    #[test]
    fn a_command_is_killed_when_its_time_is_up_or_it_is_stopped() {
        let folder = TempProject::new(&[]);
        let never = AtomicBool::new(false);
        let started = Instant::now();
        // The sleep is a child of the shell and holds the output pipe open:
        // only killing the whole group ends the wait.
        let finished = run("echo started; sleep 30; echo late", &folder.root, Duration::from_millis(400), &never).unwrap();
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(finished.timed_out);
        assert_eq!(finished.exit_code, None);
        assert!(finished.output.contains("started") && !finished.output.contains("late"));

        let stopped = AtomicBool::new(true);
        let started = Instant::now();
        let finished = run("sleep 30", &folder.root, Duration::from_secs(60), &stopped).unwrap();
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(!finished.timed_out && finished.exit_code.is_none());
    }

    #[test]
    fn long_output_keeps_its_start_and_end() {
        let output = format!("first\n{}last\n", "x".repeat(100_000));
        let shortened = shorten(&output, (KEPT_HEAD_BYTES, KEPT_TAIL_BYTES));
        assert!(shortened.len() < 40_000);
        assert!(shortened.starts_with("first\n") && shortened.ends_with("last\n"));
        assert!(shortened.contains("bytes of output left out"));
        assert_eq!(shorten("short", (KEPT_HEAD_BYTES, KEPT_TAIL_BYTES)), "short");
    }

    #[test]
    fn output_that_is_read_is_kept_whole() {
        let folder = TempProject::new(&[]);
        let never = AtomicBool::new(false);
        let finished = run_whole("printf 'first\\n'; head -c 100000 /dev/zero | tr '\\0' x; printf 'last\\n'", &folder.root, Duration::from_secs(30), &never).unwrap();
        assert_eq!(finished.output.len(), 100_011);
        assert!(finished.output.starts_with("first\n") && finished.output.ends_with("last\n"));
    }
}
