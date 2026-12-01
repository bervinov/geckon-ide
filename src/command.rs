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
#[cfg(unix)]
pub fn run(
    command: &str,
    folder: &Path,
    timeout: Duration,
    cancelled: &AtomicBool,
) -> io::Result<Finished> {
    use std::os::unix::process::CommandExt;

    // A login shell, so that PATH is what the user has in a terminal even
    // when geckon was started from the Dock.
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".to_string());
    let (mut reader, writer) = io::pipe()?;
    let mut child = {
        let mut shell = Command::new(shell);
        shell
            .args(["-l", "-c", command])
            .current_dir(folder)
            .stdin(Stdio::null())
            .stdout(writer.try_clone()?)
            .stderr(writer)
            // Its own process group, so that the whole tree can be killed.
            .process_group(0);
        shell.spawn()?
        // Dropping the `Command` closes this side's copies of the pipe, so
        // reading ends when the last process holding it exits.
    };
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
        output: shorten(&String::from_utf8_lossy(&bytes)),
        exit_code: status.code(),
        timed_out,
    })
}

#[cfg(not(unix))]
pub fn run(_: &str, _: &Path, _: Duration, _: &AtomicBool) -> io::Result<Finished> {
    Err(io::Error::other("running commands is not supported on this system"))
}

/// Cuts the middle out of output too long to keep whole.
fn shorten(output: &str) -> String {
    if output.len() <= KEPT_HEAD_BYTES + KEPT_TAIL_BYTES {
        return output.to_string();
    }
    let mut head = KEPT_HEAD_BYTES;
    while !output.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = output.len() - KEPT_TAIL_BYTES;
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
        let shortened = shorten(&output);
        assert!(shortened.len() < 40_000);
        assert!(shortened.starts_with("first\n") && shortened.ends_with("last\n"));
        assert!(shortened.contains("bytes of output left out"));
        assert_eq!(shorten("short"), "short");
    }
}
