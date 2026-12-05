//! Running a project's tests and telling what failed: which test, where,
//! and what it said, read out of what the test runner prints, so that the
//! assistant gets a list to work through rather than a page of output.

use std::fs;
use std::path::Path;

use crate::syntax::Scope;

mod go;
mod js;

/// A way of running a project's tests that geckon knows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Runner {
    Cargo,
    Pytest,
    /// `go test`, whose report is read in JSON.
    Go,
    /// Jest, through the project's own `npm test`, read in JSON.
    Jest,
    /// Node's own test runner (`node --test`), through the project's own
    /// `npm test`, read in TAP.
    NodeTest,
    /// The project's own `npm test` with some other runner, whose output is
    /// not read further.
    Npm,
}

/// How the tests of the project in `root` are run, if geckon knows.
pub fn runner(root: &Path) -> Option<Runner> {
    if root.join("Cargo.toml").is_file() {
        return Some(Runner::Cargo);
    }
    if root.join("go.mod").is_file() {
        return Some(Runner::Go);
    }
    let python_config = ["pytest.ini", "pyproject.toml", "setup.cfg", "tox.ini", "conftest.py"];
    let says_pytest = |file: &&str| fs::read_to_string(root.join(file)).is_ok_and(|text| *file == "pytest.ini" || *file == "conftest.py" || text.contains("pytest"));
    if python_config.iter().any(says_pytest) {
        return Some(Runner::Pytest);
    }
    let package = fs::read_to_string(root.join("package.json")).ok()?;
    let package = serde_json::from_str::<serde_json::Value>(&package).ok()?;
    let script = package["scripts"]["test"].as_str()?;
    let words: Vec<&str> = script.split(|ch: char| ch.is_whitespace() || matches!(ch, ';' | '&' | '|')).collect();
    if words.iter().any(|word| *word == "jest" || word.ends_with("/jest")) {
        Some(Runner::Jest)
    } else if words.contains(&"node") && words.contains(&"--test") {
        Some(Runner::NodeTest)
    } else {
        Some(Runner::Npm)
    }
}

/// The command line that runs the tests, or those whose names contain
/// `filter`.
pub fn command(runner: Runner, filter: Option<&str>) -> String {
    let filter = filter.map(str::trim).filter(|filter| !filter.is_empty());
    if runner == Runner::NodeTest {
        return js::node_command(filter);
    }
    match (runner, filter.map(quoted)) {
        // Every test is run even after one fails, so that all of the
        // failures are known at once.
        (Runner::Cargo, None) => "cargo test --no-fail-fast".to_string(),
        (Runner::Cargo, Some(filter)) => format!("cargo test --no-fail-fast {filter}"),
        (Runner::Pytest, None) => "python3 -m pytest -q -rf".to_string(),
        (Runner::Pytest, Some(filter)) => format!("python3 -m pytest -q -rf -k {filter}"),
        (Runner::Go, None) => "go test -json ./...".to_string(),
        (Runner::Go, Some(filter)) => format!("go test -json -run {filter} ./..."),
        (Runner::Jest, None) => js::JEST.to_string(),
        (Runner::Jest, Some(filter)) => format!("{} -t {filter}", js::JEST),
        (Runner::Npm, None) => "npm test --silent".to_string(),
        (Runner::Npm, Some(filter)) => format!("npm test --silent -- {filter}"),
        (Runner::NodeTest, _) => unreachable!("handled above"),
    }
}

/// One test, or the tests of one module or class, to run alone.
#[derive(Clone, Debug, PartialEq)]
pub struct Picked {
    /// What it is called, for the user.
    pub name: String,
    pub command: String,
}

/// The test around a place in `file`, a file of the folder `root` run by
/// `runner`, from the scopes the syntax tree finds there, the outermost
/// first: the test function, or else the module of tests (Rust) or the
/// `Test` class (pytest). Says why not, if there is none.
pub fn picked(runner: Runner, root: &Path, file: &Path, scopes: &[Scope]) -> Result<Picked, String> {
    match runner {
        Runner::Cargo => picked_in_rust(root, file, scopes),
        Runner::Pytest => picked_in_pytest(root, file, scopes),
        Runner::Go => go::picked(root, file, scopes),
        Runner::Jest | Runner::NodeTest => js::picked(runner, root, file, scopes),
        Runner::Npm => Err("geckon cannot pick one test of this npm project: it reads Jest and node --test, and this project's test script runs neither. Cmd-Shift-T runs them all.".to_string()),
    }
}

fn picked_in_rust(root: &Path, file: &Path, scopes: &[Scope]) -> Result<Picked, String> {
    let is_test = |scope: &Scope| scope.kind == "function_item" && scope.marks.iter().any(|mark| is_test_attribute(mark));
    let modules = |scopes: &[Scope]| scopes.iter().filter(|scope| scope.kind == "mod_item").map(|scope| scope.name.clone()).collect::<Vec<_>>();
    let (crate_folder, package) = crate_of(root, file).ok_or_else(|| "The file is not in a Cargo package of the folder.".to_string())?;
    let mut path = file_modules(&crate_folder, file);
    let package = match crate_folder == root {
        true => String::new(),
        false => format!("-p {} ", quoted(&package)),
    };
    // The innermost test function; inside it, a closure or a nested
    // function is still the test's.
    if let Some(at) = scopes.iter().position(is_test) {
        path.extend(modules(&scopes[..at]));
        path.push(scopes[at].name.clone());
        let name = path.join("::");
        return Ok(Picked { command: format!("cargo test --no-fail-fast {package}{} -- --exact", quoted(&name)), name });
    }
    if scopes.iter().any(|scope| scope.kind == "function_item") {
        return Err("The cursor is in a function that is not a test (#[test]).".to_string());
    }
    let inline = modules(scopes);
    if inline.is_empty() {
        return Err("The cursor is not in a test or a module of tests.".to_string());
    }
    path.extend(inline);
    let name = path.join("::");
    Ok(Picked { command: format!("cargo test --no-fail-fast {package}{}", quoted(&format!("{name}::"))), name })
}

/// An attribute that makes a test: `#[test]`, `#[tokio::test]`,
/// `#[gpui::test(iterations = 30)]`, any whose path ends in `test`.
fn is_test_attribute(mark: &str) -> bool {
    let inner = mark.trim().trim_start_matches("#[").trim_end_matches(']');
    let path = inner.split(['(', '=', ' ']).next().unwrap_or_default();
    path.rsplit("::").next() == Some("test")
}

/// The folder of the Cargo package `file` is in, the nearest with a
/// `Cargo.toml` that has a package, no higher than `root`, and the
/// package's name.
fn crate_of(root: &Path, file: &Path) -> Option<(std::path::PathBuf, String)> {
    let mut folder = file.parent();
    while let Some(at) = folder.filter(|at| at.starts_with(root)) {
        if let Ok(manifest) = fs::read_to_string(at.join("Cargo.toml"))
            && let Some(name) = package_name(&manifest)
        {
            return Some((at.to_path_buf(), name));
        }
        folder = at.parent();
    }
    None
}

/// The `name` in the `[package]` table of a `Cargo.toml`.
fn package_name(manifest: &str) -> Option<String> {
    let mut in_package = false;
    for line in manifest.lines().map(str::trim) {
        if line.starts_with('[') {
            in_package = line == "[package]";
        } else if in_package
            && let Some((key, value)) = line.split_once('=')
            && key.trim() == "name"
        {
            return Some(value.trim().trim_matches(['"', '\'']).to_string());
        }
    }
    None
}

/// The modules a file of a package is, from the root of its crate:
/// `src/a/b.rs` and `src/a/b/mod.rs` are `a::b`; `src/lib.rs`,
/// `src/main.rs` and the first file of a binary, test, example or bench
/// are the root.
fn file_modules(crate_folder: &Path, file: &Path) -> Vec<String> {
    let Ok(relative) = file.strip_prefix(crate_folder) else {
        return Vec::new();
    };
    let mut parts: Vec<String> = relative.with_extension("").iter().map(|part| part.to_string_lossy().into_owned()).collect();
    let first = |index: usize| parts.get(index).map(String::as_str);
    // What comes before the crate's own files: the folder, and a target's name.
    let skipped = match (first(0), first(1)) {
        (Some("src"), Some("bin")) => 3,
        (Some("tests" | "examples" | "benches"), _) => 2,
        (Some("src"), _) => 1,
        _ => 0,
    };
    parts.drain(..skipped.min(parts.len()));
    if let [only] = parts.as_slice()
        && (only == "lib" || only == "main")
    {
        parts.clear();
    }
    if parts.last().is_some_and(|last| last == "mod") {
        parts.pop();
    }
    parts
}

fn picked_in_pytest(root: &Path, file: &Path, scopes: &[Scope]) -> Result<Picked, String> {
    let relative = file.strip_prefix(root).map_err(|_| "The file is not in the folder.".to_string())?;
    let mut node = vec![relative.to_string_lossy().into_owned()];
    let classes = |scopes: &[Scope]| scopes.iter().filter(|scope| scope.kind == "class_definition").map(|scope| scope.name.clone()).collect::<Vec<_>>();
    let test = scopes.iter().position(|scope| scope.kind == "function_definition" && scope.name.starts_with("test"));
    match test {
        Some(at) => {
            node.extend(classes(&scopes[..at]));
            node.push(scopes[at].name.clone());
        }
        None => {
            let at = scopes.iter().rposition(|scope| scope.kind == "class_definition" && scope.name.starts_with("Test"));
            let Some(at) = at.filter(|_| !scopes.iter().any(|scope| scope.kind == "function_definition")) else {
                return Err("The cursor is not in a test (a function whose name starts with test) or a Test class.".to_string());
            };
            node.extend(classes(&scopes[..=at]));
        }
    }
    let name = node.join("::");
    Ok(Picked { command: format!("python3 -m pytest -q -rf {}", quoted(&name)), name })
}

/// `text` as a regular expression that matches it and nothing else.
fn regex_escaped(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        if "\\.+*?()|[]{}^$".contains(ch) {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}

/// `path`, as a runner names it, from the folder `root`, if it is in it.
/// Runners give the real path, which may differ from the folder's as it
/// was opened: /private/var for /var on a Mac.
fn inside(root: &Path, path: &str) -> Option<String> {
    let path = Path::new(path.strip_prefix("file://").unwrap_or(path));
    let real = root.canonicalize().ok();
    [Some(root), real.as_deref()].into_iter().flatten().find_map(|root| path.strip_prefix(root).ok()).map(|inside| inside.to_string_lossy().into_owned())
}

/// `path` from the folder `root` if it is in it, or else as it is.
fn relative(root: &Path, path: &str) -> String {
    inside(root, path).unwrap_or_else(|| path.strip_prefix("file://").unwrap_or(path).to_string())
}

/// A word for the shell, in single quotes.
fn quoted(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

/// A test that failed.
#[derive(Clone, Debug, PartialEq)]
pub struct Failure {
    pub name: String,
    /// Where it failed, as path:line, if the runner said.
    pub place: Option<String>,
    /// What it said of the failure.
    pub message: String,
}

/// What a run of the tests came to.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// They ran: how many passed, the failures, and how many were left out.
    Ran { passed: usize, failures: Vec<Failure>, ignored: usize },
    /// They could not be run, for instance because the code does not build:
    /// what the runner said of that, and the compiler's errors one by one
    /// where it gave them, each with its place.
    Broken { said: String, errors: Vec<Failure> },
    /// The runner's output is not read: whether it succeeded, and its end.
    Unread { succeeded: bool, output: String },
}

/// The most lines of a message kept for one failure.
const MAX_MESSAGE_LINES: usize = 12;
/// The most lines of output handed over when it is not read.
const MAX_UNREAD_LINES: usize = 80;

/// What a run in the folder `root` printed, read as `runner` prints it.
pub fn read(runner: Runner, root: &Path, output: &str, succeeded: bool) -> Outcome {
    match runner {
        Runner::Cargo => read_cargo(output, succeeded),
        Runner::Pytest => read_pytest(output, succeeded),
        Runner::Go => go::read(root, output, succeeded),
        Runner::Jest => js::read_jest(root, output, succeeded),
        Runner::NodeTest => js::read_tap(root, output, succeeded),
        Runner::Npm => Outcome::Unread { succeeded, output: last_lines(output, MAX_UNREAD_LINES) },
    }
}

fn read_cargo(output: &str, succeeded: bool) -> Outcome {
    let (mut passed, mut ignored, mut results) = (0, 0, 0);
    for line in output.lines() {
        let Some(counts) = line.trim().strip_prefix("test result: ") else {
            continue;
        };
        results += 1;
        for part in counts.split(';') {
            let mut words = part.split_whitespace().rev();
            let (Some(kind), Some(count)) = (words.next(), words.next()) else {
                continue;
            };
            let count: usize = count.parse().unwrap_or(0);
            match kind {
                "passed" => passed += count,
                "ignored" => ignored += count,
                _ => {}
            }
        }
    }
    if results == 0 {
        if succeeded {
            return Outcome::Ran { passed: 0, failures: Vec::new(), ignored: 0 };
        }
        let errors = compiler_errors(output);
        let said = match errors.is_empty() {
            true => last_lines(output, MAX_UNREAD_LINES),
            false => errors.iter().map(|error| format!("{}\n  at {}", error.name, error.place.as_deref().unwrap_or_default())).collect::<Vec<_>>().join("\n"),
        };
        return Outcome::Broken { said, errors };
    }

    // Each failure has a section of its own, "---- name stdout ----", with
    // where it panicked and what it said.
    let mut failures: Vec<Failure> = Vec::new();
    let mut lines = output.lines().peekable();
    while let Some(line) = lines.next() {
        let Some(name) = line.strip_prefix("---- ").and_then(|rest| rest.strip_suffix(" stdout ----")) else {
            continue;
        };
        let mut section = Vec::new();
        while let Some(next) = lines.peek() {
            if next.starts_with("---- ") || next.trim() == "failures:" {
                break;
            }
            section.push(lines.next().unwrap_or_default());
        }
        let (place, message) = panic_of(&section);
        failures.push(Failure { name: name.to_string(), place, message });
    }
    // A failure without a section, such as one only listed, still counts.
    let mut in_list = false;
    for line in output.lines() {
        let name = line.trim();
        if name == "failures:" {
            in_list = true;
        } else if in_list && line.starts_with("    ") && !name.is_empty() && !name.contains(' ') {
            if !failures.iter().any(|failure| failure.name == name) {
                failures.push(Failure { name: name.to_string(), place: None, message: String::new() });
            }
        } else if !name.is_empty() {
            in_list = false;
        }
    }
    Outcome::Ran { passed, failures, ignored }
}

/// Where a test's thread panicked, and with what message, from the lines
/// of its section. Rust has said it two ways:
/// `thread 'x' panicked at src/a.rs:3:5:` with the message on the lines
/// after, and, before 1.73, `thread 'x' panicked at 'message', src/a.rs:3:5`.
fn panic_of(section: &[&str]) -> (Option<String>, String) {
    let Some(at) = section.iter().position(|line| line.contains("panicked at ")) else {
        return (None, kept(section));
    };
    let said = &section[at][section[at].find("panicked at ").unwrap_or(0) + "panicked at ".len()..];
    let place_of = |text: &str| {
        // path:line:column → path:line
        let mut parts: Vec<&str> = text.trim().trim_end_matches(':').rsplitn(3, ':').collect();
        parts.reverse();
        match parts.as_slice() {
            [path, line, _column] if line.parse::<usize>().is_ok() => Some(format!("{path}:{line}")),
            _ => None,
        }
    };
    if let Some((message, place)) = said.strip_prefix('\'').and_then(|quoted| quoted.rsplit_once("', ")) {
        return (place_of(place), message.to_string());
    }
    let rest: Vec<&str> = section[at + 1..].iter().copied().take_while(|line| !line.starts_with("note: ")).collect();
    (place_of(said), kept(&rest))
}

/// The lines of a message worth keeping, joined.
fn kept(lines: &[&str]) -> String {
    let lines: Vec<&str> = lines.iter().map(|line| line.trim_end()).filter(|line| !line.trim().is_empty()).collect();
    let mut message = lines.iter().take(MAX_MESSAGE_LINES).copied().collect::<Vec<_>>().join("\n");
    if lines.len() > MAX_MESSAGE_LINES {
        message.push_str(&format!("\n({} more lines)", lines.len() - MAX_MESSAGE_LINES));
    }
    message
}

/// The errors the compiler gave, each as a failure: what it said, where
/// (path:line:column, as the compiler gives it) and the code it showed.
fn compiler_errors(output: &str) -> Vec<Failure> {
    let lines: Vec<&str> = output.lines().collect();
    let mut errors = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if !line.starts_with("error") || line.starts_with("error: could not compile") || line.starts_with("error: aborting") {
            continue;
        }
        let at = lines[index + 1..].iter().take(3).position(|next| next.trim().starts_with("--> "));
        let (place, message) = match at {
            Some(at) => {
                let after = index + 1 + at;
                let shown: Vec<&str> = lines[after + 1..].iter().copied().take_while(|next| !next.trim().is_empty()).collect();
                (lines[after].trim().strip_prefix("--> ").map(str::to_string), kept(&shown))
            }
            None => (None, String::new()),
        };
        errors.push(Failure { name: line.to_string(), place, message });
    }
    errors
}

/// The file and the line, if it has one, of a place as a failure gives it:
/// `path`, `path:line` or `path:line:column`.
pub fn place_parts(place: &str) -> (&str, Option<usize>) {
    let number = |part: &str| part.parse::<usize>().ok().filter(|line| *line > 0);
    let Some((rest, last)) = place.rsplit_once(':').filter(|(_, last)| number(last).is_some()) else {
        return (place, None);
    };
    match rest.rsplit_once(':') {
        Some((path, line)) if number(line).is_some() => (path, number(line)),
        _ => (rest, number(last)),
    }
}

/// The pytest summary: `FAILED tests/test_a.py::test_b - AssertionError: …`
/// for each failure, and a last line that counts.
fn read_pytest(output: &str, succeeded: bool) -> Outcome {
    let failures: Vec<Failure> = output
        .lines()
        .filter_map(|line| line.strip_prefix("FAILED "))
        .map(|failed| {
            let (name, message) = failed.split_once(" - ").unwrap_or((failed, ""));
            let file = name.split("::").next().filter(|file| file.ends_with(".py"));
            let place = file.map(|file| match pytest_line(output, name, file) {
                Some(line) => format!("{file}:{line}"),
                None => file.to_string(),
            });
            Failure { name: name.to_string(), place, message: message.to_string() }
        })
        .collect();
    let counted = |kind: &str| -> usize {
        let last = output.lines().rev().find(|line| line.contains(" in ") && (line.contains("passed") || line.contains("failed") || line.contains("error")));
        last.and_then(|line| {
            let words: Vec<&str> = line.trim_matches(|ch: char| ch == '=' || ch.is_whitespace()).split([' ', ',']).filter(|word| !word.is_empty()).collect();
            words.windows(2).find(|pair| pair[1].starts_with(kind)).and_then(|pair| pair[0].parse().ok())
        })
        .unwrap_or(0)
    };
    let errors = counted("error");
    let broken = !succeeded && failures.is_empty() && (errors > 0 || counted("passed") == 0);
    if broken {
        return Outcome::Broken { said: last_lines(output, MAX_UNREAD_LINES), errors: Vec::new() };
    }
    Outcome::Ran { passed: counted("passed"), failures, ignored: counted("skipped") }
}

/// The line of `file` a pytest failure stopped at, from its traceback: the
/// section under a header of underscores that names the test, whose last
/// line in the test's file reads `file:line: Error`.
fn pytest_line(output: &str, name: &str, file: &str) -> Option<usize> {
    let test = name.rsplit("::").next()?;
    let lines: Vec<&str> = output.lines().collect();
    let is_header = |line: &str| line.starts_with("___") || line.starts_with("===");
    let header = lines.iter().position(|line| {
        let named = line.trim_matches(|ch: char| ch == '_' || ch == ' ');
        line.starts_with("___") && (named == test || named.ends_with(&format!(".{test}")))
    })?;
    let section = lines[header + 1..].iter().take_while(|line| !is_header(line));
    section
        .filter_map(|line| line.strip_prefix(file)?.strip_prefix(':')?.split_once(':')?.0.parse::<usize>().ok())
        .last()
}

/// The last `count` lines of `text`.
fn last_lines(text: &str, count: usize) -> String {
    let lines: Vec<&str> = text.trim_end().lines().collect();
    lines[lines.len().saturating_sub(count)..].join("\n")
}

/// What the assistant is told of a run.
pub fn told(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Ran { passed, failures, ignored } => {
            let ignored = if *ignored > 0 { format!(" ({ignored} ignored)") } else { String::new() };
            if failures.is_empty() {
                return match passed {
                    0 => format!("No tests ran{ignored}. Check the filter, or whether the project has tests."),
                    1 => format!("The 1 test passed{ignored}."),
                    passed => format!("All {passed} tests passed{ignored}."),
                };
            }
            let mut told = format!("{} of {} tests failed{ignored}.\n", failures.len(), failures.len() + passed);
            for failure in failures {
                told.push_str(&format!("\nFAILED {}", failure.name));
                if let Some(place) = &failure.place {
                    told.push_str(&format!("  at {place}"));
                }
                told.push('\n');
                for line in failure.message.lines() {
                    told.push_str(&format!("  {line}\n"));
                }
            }
            told
        }
        Outcome::Broken { said, .. } => format!("The tests could not be run:\n{said}\n"),
        Outcome::Unread { succeeded: true, output } => format!("The tests passed.\n{output}\n"),
        Outcome::Unread { succeeded: false, output } => format!("The tests failed.\n{output}\n"),
    }
}

/// The first line of [`told`], for a card.
pub fn headline(outcome: &Outcome) -> String {
    told(outcome).lines().next().unwrap_or_default().to_string()
}

/// What tests of the runners share: running a command as the panel does,
/// and whether a tool is on the user's PATH, without which the tests that
/// run it say so and check no further.
#[cfg(test)]
mod testing {
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    use crate::project::testing::TempProject;

    /// What `command` printed in `folder`, and whether it succeeded.
    pub fn ran(folder: &TempProject, command: &str) -> (String, bool) {
        let finished = crate::command::run_whole(command, &folder.root, Duration::from_secs(300), &AtomicBool::new(false)).unwrap();
        (finished.output, finished.exit_code == Some(0))
    }

    pub fn found(tool: &str) -> bool {
        let folder = TempProject::new(&[]);
        let (_, found) = ran(&folder, &format!("command -v {tool}"));
        if !found {
            eprintln!("{tool} is not on the PATH, so its tests are not run");
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::testing::TempProject;

    #[test]
    fn the_runner_is_known_from_the_project() {
        let cargo = TempProject::new(&[("Cargo.toml", "[package]\n")]);
        let pytest = TempProject::new(&[("pyproject.toml", "[tool.pytest.ini_options]\n")]);
        let npm = TempProject::new(&[("package.json", r#"{"scripts": {"test": "vitest"}}"#)]);
        let npm_without = TempProject::new(&[("package.json", r#"{"scripts": {"build": "tsc"}}"#)]);
        let nothing = TempProject::new(&[("README", "")]);
        assert_eq!(runner(&cargo.root), Some(Runner::Cargo));
        assert_eq!(runner(&pytest.root), Some(Runner::Pytest));
        assert_eq!(runner(&npm.root), Some(Runner::Npm));
        assert_eq!(runner(&npm_without.root), None);
        assert_eq!(runner(&nothing.root), None);
        assert_eq!(command(Runner::Cargo, Some("average")), "cargo test --no-fail-fast 'average'");
        assert_eq!(command(Runner::Pytest, Some("it's")), r"python3 -m pytest -q -rf -k 'it'\''s'");
        assert_eq!(command(Runner::Npm, Some("  ")), "npm test --silent");
    }

    #[test]
    fn cargo_failures_are_read_with_their_place_and_message() {
        let output = "\
   Compiling app v0.1.0 (/work)
    Finished `test` profile [unoptimized + debuginfo] target(s) in 0.40s
     Running unittests src/lib.rs (target/debug/deps/app-1)

running 4 tests
test tests::sum ... ok
test tests::average ... FAILED
test tests::empty ... FAILED
test tests::slow ... ignored

failures:

---- tests::average stdout ----

thread 'tests::average' panicked at src/lib.rs:12:9:
assertion `left == right` failed
  left: 3
 right: 4
note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace

---- tests::empty stdout ----
thread 'tests::empty' panicked at 'attempt to divide by zero', src/lib.rs:3:5


failures:
    tests::average
    tests::empty

test result: FAILED. 1 passed; 2 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.00s

error: test failed, to rerun pass `--lib`
   Doc-tests app

running 1 test
test src/lib.rs - average (line 5) ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.10s
";
        let outcome = read(Runner::Cargo, Path::new("/p"), output, false);
        assert_eq!(
            outcome,
            Outcome::Ran {
                passed: 2,
                failures: vec![
                    Failure { name: "tests::average".into(), place: Some("src/lib.rs:12".into()), message: "assertion `left == right` failed\n  left: 3\n right: 4".into() },
                    Failure { name: "tests::empty".into(), place: Some("src/lib.rs:3".into()), message: "attempt to divide by zero".into() },
                ],
                ignored: 1,
            }
        );
        assert_eq!(
            told(&outcome),
            "2 of 4 tests failed (1 ignored).\n\
             \nFAILED tests::average  at src/lib.rs:12\n  assertion `left == right` failed\n    left: 3\n   right: 4\n\
             \nFAILED tests::empty  at src/lib.rs:3\n  attempt to divide by zero\n"
        );
        assert_eq!(told(&read(Runner::Cargo, Path::new("/p"), "test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\n", true)), "All 5 tests passed.");
    }

    #[test]
    fn code_that_does_not_build_is_told_by_its_errors() {
        let output = "\
   Compiling app v0.1.0 (/work)
error[E0308]: mismatched types
 --> src/lib.rs:2:5
  |
2 |     \"x\"
  |     ^^^ expected `i32`, found `&str`

error: could not compile `app` (lib test) due to 1 previous error
";
        let outcome = read(Runner::Cargo, Path::new("/p"), output, false);
        let Outcome::Broken { said, errors } = &outcome else { panic!("not broken: {outcome:?}") };
        assert_eq!(said, "error[E0308]: mismatched types\n  at src/lib.rs:2:5");
        assert_eq!(
            errors,
            &[Failure {
                name: "error[E0308]: mismatched types".into(),
                place: Some("src/lib.rs:2:5".into()),
                message: "  |\n2 |     \"x\"\n  |     ^^^ expected `i32`, found `&str`".into(),
            }]
        );
        assert!(told(&outcome).starts_with("The tests could not be run:\nerror[E0308]"));
    }

    #[test]
    fn pytest_failures_are_read_from_its_summary() {
        let output = "\
.F.F                                                                     [100%]
=========================== short test summary info ============================
FAILED tests/test_stats.py::test_average - assert 3 == 4
FAILED tests/test_stats.py::test_empty - ZeroDivisionError: division by zero
2 failed, 2 passed in 0.05s
";
        let outcome = read(Runner::Pytest, Path::new("/p"), output, false);
        assert_eq!(
            outcome,
            Outcome::Ran {
                passed: 2,
                failures: vec![
                    Failure { name: "tests/test_stats.py::test_average".into(), place: Some("tests/test_stats.py".into()), message: "assert 3 == 4".into() },
                    Failure { name: "tests/test_stats.py::test_empty".into(), place: Some("tests/test_stats.py".into()), message: "ZeroDivisionError: division by zero".into() },
                ],
                ignored: 0,
            }
        );
        assert_eq!(read(Runner::Pytest, Path::new("/p"), "....  [100%]\n4 passed, 1 skipped in 0.02s\n", true), Outcome::Ran { passed: 4, failures: Vec::new(), ignored: 1 });
        assert!(matches!(read(Runner::Pytest, Path::new("/p"), "ERROR collecting tests/test_a.py\n1 error in 0.1s\n", false), Outcome::Broken { .. }));
    }

    #[test]
    fn a_pytest_failure_has_the_line_its_traceback_ends_on() {
        let output = "\
.F.F                                                                     [100%]
=================================== FAILURES ===================================
_________________________________ test_average _________________________________

    def test_average():
>       assert average([1, 2]) == 4
E       assert 1.5 == 4

tests/test_stats.py:7: AssertionError
___________________________ TestEmpty.test_nothing _____________________________

    def test_nothing(self):
>       helpers.divide(1, 0)

tests/test_stats.py:12: 
_ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _

    def divide(a, b):
>       return a / b
E       ZeroDivisionError: division by zero

tests/helpers.py:2: ZeroDivisionError
=========================== short test summary info ============================
FAILED tests/test_stats.py::test_average - assert 1.5 == 4
FAILED tests/test_stats.py::TestEmpty::test_nothing - ZeroDivisionError: division by zero
FAILED tests/test_other.py::test_gone - assert False
2 failed, 2 passed in 0.05s
";
        let Outcome::Ran { failures, .. } = read(Runner::Pytest, Path::new("/p"), output, false) else { panic!("not read") };
        let places: Vec<Option<&str>> = failures.iter().map(|failure| failure.place.as_deref()).collect();
        assert_eq!(places, [Some("tests/test_stats.py:7"), Some("tests/test_stats.py:12"), Some("tests/test_other.py")]);
    }

    fn scope(kind: &'static str, name: &str, marks: &[&str]) -> Scope {
        Scope { kind, name: name.to_string(), marks: marks.iter().map(|mark| mark.to_string()).collect() }
    }

    #[test]
    fn the_test_at_the_cursor_is_picked_with_its_whole_path() {
        let folder = TempProject::new(&[
            ("Cargo.toml", "[package]\nname = \"app\"\n\n[dependencies]\nname = \"not this\"\n"),
            ("src/lib.rs", ""),
            ("src/net/mod.rs", ""),
            ("src/net/wire.rs", ""),
            ("src/bin/tool/parse.rs", ""),
            ("tests/round_trip.rs", ""),
            ("crates/core/Cargo.toml", "[package]\nname = 'core-bits'\n"),
            ("crates/core/src/lib.rs", ""),
        ]);
        let pick = |file: &str, scopes: &[Scope]| picked(Runner::Cargo, &folder.root, &folder.path(file), scopes);
        let test = scope("function_item", "sends", &["#[gpui::test(iterations = 30)]"]);
        let tests = scope("mod_item", "tests", &["#[cfg(test)]"]);
        let closure_in_test = [tests.clone(), test.clone(), scope("function_item", "inner", &[])];
        assert_eq!(
            pick("src/net/wire.rs", &closure_in_test).unwrap(),
            Picked { name: "net::wire::tests::sends".into(), command: "cargo test --no-fail-fast 'net::wire::tests::sends' -- --exact".into() }
        );
        let name = |file: &str, scopes: &[Scope]| pick(file, scopes).map(|picked| picked.name);
        assert_eq!(name("src/lib.rs", &[tests.clone(), test.clone()]).unwrap(), "tests::sends");
        assert_eq!(name("src/net/mod.rs", &[test.clone()]).unwrap(), "net::sends");
        assert_eq!(name("src/bin/tool/parse.rs", &[test.clone()]).unwrap(), "parse::sends");
        assert_eq!(name("tests/round_trip.rs", &[test.clone()]).unwrap(), "sends");
        // A member crate other than the folder's own is named.
        assert_eq!(
            pick("crates/core/src/lib.rs", &[tests.clone(), scope("function_item", "adds", &["#[test]"])]).unwrap().command,
            "cargo test --no-fail-fast -p 'core-bits' 'tests::adds' -- --exact"
        );
        // Outside a test, its module; a function that is not a test is not.
        assert_eq!(
            pick("src/net/wire.rs", &[tests.clone()]).unwrap(),
            Picked { name: "net::wire::tests".into(), command: "cargo test --no-fail-fast 'net::wire::tests::'".into() }
        );
        assert!(pick("src/lib.rs", &[tests.clone(), scope("function_item", "helper", &["#[inline]"])]).unwrap_err().contains("not a test"));
        assert!(pick("src/lib.rs", &[]).is_err());
        assert!(picked(Runner::Npm, &folder.root, &folder.path("src/lib.rs"), &[test]).is_err());
    }

    #[test]
    fn the_pytest_test_at_the_cursor_is_picked_by_its_node_id() {
        let folder = TempProject::new(&[("tests/test_sums.py", "")]);
        let file = folder.path("tests/test_sums.py");
        let class = scope("class_definition", "TestSums", &[]);
        let test = scope("function_definition", "test_big", &["@pytest.mark.slow"]);
        assert_eq!(
            picked(Runner::Pytest, &folder.root, &file, &[class.clone(), test, scope("function_definition", "helper", &[])]).unwrap(),
            Picked { name: "tests/test_sums.py::TestSums::test_big".into(), command: "python3 -m pytest -q -rf 'tests/test_sums.py::TestSums::test_big'".into() }
        );
        assert_eq!(picked(Runner::Pytest, &folder.root, &file, &[class.clone()]).unwrap().name, "tests/test_sums.py::TestSums");
        assert!(picked(Runner::Pytest, &folder.root, &file, &[class, scope("function_definition", "setup_method", &[])]).is_err());
    }

    #[test]
    fn a_place_is_split_into_its_file_and_line() {
        assert_eq!(place_parts("src/lib.rs:12"), ("src/lib.rs", Some(12)));
        assert_eq!(place_parts("src/lib.rs:2:5"), ("src/lib.rs", Some(2)));
        assert_eq!(place_parts("tests/test_a.py"), ("tests/test_a.py", None));
        assert_eq!(place_parts("/a:b/c.rs:3"), ("/a:b/c.rs", Some(3)));
        assert_eq!(place_parts("C:x"), ("C:x", None));
    }
}
