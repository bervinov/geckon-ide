//! Go's tests: `go test -json`, read event by event, and the one test at
//! the cursor.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde_json::Value;

use super::{inside, kept, last_lines, quoted, Failure, Outcome, Picked, MAX_UNREAD_LINES};
use crate::syntax::Scope;

/// The test function at the cursor, run alone in its package.
pub(super) fn picked(root: &Path, file: &Path, scopes: &[Scope]) -> Result<Picked, String> {
    let folder = file.parent().and_then(|folder| folder.strip_prefix(root).ok()).ok_or_else(|| "The file is not in the folder.".to_string())?;
    if !file.to_string_lossy().ends_with("_test.go") {
        return Err("The cursor is not in a test: Go's tests are in files whose names end in _test.go.".to_string());
    }
    let Some(test) = scopes.iter().find(|scope| scope.kind == "function_declaration" && is_test(&scope.name)) else {
        return Err("The cursor is not in a test (a function whose name starts with Test).".to_string());
    };
    let package = match folder.to_string_lossy() {
        inside if inside.is_empty() => ".".to_string(),
        inside => format!("./{inside}"),
    };
    Ok(Picked {
        command: format!("go test -json -run {} {}", quoted(&format!("^{}$", test.name)), quoted(&package)),
        name: test.name.clone(),
    })
}

/// Whether Go takes a function of this name for a test: `Test`, then
/// nothing or anything but a small letter.
fn is_test(name: &str) -> bool {
    name.strip_prefix("Test").is_some_and(|rest| !rest.starts_with(|ch: char| ch.is_lowercase()))
}

/// What one test did, as its events tell it.
#[derive(Default)]
struct Test {
    output: Vec<String>,
    /// `pass`, `fail` or `skip`, once it has finished.
    ended: Option<String>,
}

/// The events of `go test -json`, one a line: each test's output and how it
/// ended, each package's, and the compiler's errors for a package that does
/// not build. A test with subtests is counted by them, not again itself.
pub(super) fn read(root: &Path, output: &str, succeeded: bool) -> Outcome {
    let module = fs::read_to_string(root.join("go.mod")).ok().and_then(|text| {
        text.lines().find_map(|line| line.trim().strip_prefix("module ").map(|name| name.trim().trim_matches('"').to_string()))
    });
    let mut tests: BTreeMap<(String, String), Test> = BTreeMap::new();
    let mut packages: BTreeMap<String, (Vec<String>, Option<String>)> = BTreeMap::new();
    let mut built: Vec<(String, String)> = Vec::new();
    let mut other = Vec::new();
    for line in output.lines() {
        let Some(event) = serde_json::from_str::<Value>(line).ok().filter(Value::is_object) else {
            other.push(line);
            continue;
        };
        let text = |key: &str| event[key].as_str().unwrap_or_default().to_string();
        let action = text("Action");
        if action == "build-output" {
            built.push((text("ImportPath"), text("Output")));
            continue;
        }
        let package = text("Package");
        match event["Test"].as_str() {
            Some(name) => {
                let test = tests.entry((package, name.to_string())).or_default();
                match action.as_str() {
                    "output" => test.output.push(text("Output")),
                    "pass" | "fail" | "skip" => test.ended = Some(action),
                    _ => {}
                }
            }
            None => {
                let entry = packages.entry(package).or_default();
                match action.as_str() {
                    "output" => entry.0.push(text("Output")),
                    "pass" | "fail" | "skip" => entry.1 = Some(action),
                    _ => {}
                }
            }
        }
    }

    let parents: BTreeSet<(String, String)> = tests
        .keys()
        .filter_map(|(package, name)| name.rsplit_once('/').map(|(parent, _)| (package.clone(), parent.to_string())))
        .collect();
    let (mut passed, mut ignored, mut failures) = (0, 0, Vec::new());
    let mut packages_with_failures = BTreeSet::new();
    for ((package, name), test) in &tests {
        if parents.contains(&(package.clone(), name.clone())) {
            continue;
        }
        let failed = match test.ended.as_deref() {
            Some("pass") => {
                passed += 1;
                false
            }
            Some("skip") => {
                ignored += 1;
                false
            }
            Some(_) => true,
            // It never finished: its package was stopped under it, as a
            // time limit or a call of os.Exit does.
            None => packages.get(package).is_some_and(|(_, ended)| ended.as_deref() == Some("fail")),
        };
        if failed {
            let folder = folder_of(module.as_deref(), package);
            failures.push(Failure { name: name.clone(), place: place_of(root, &folder, &test.output), message: message_of(&test.output) });
            packages_with_failures.insert(package.clone());
        }
    }

    // The compiler's errors, each with its place, as `go` gives them from
    // the folder the tests are run in.
    let errors: Vec<Failure> = built
        .iter()
        .filter_map(|(package, line)| {
            let line = line.trim_end();
            let (place, said) = line.split_once(": ")?;
            let mut parts = place.rsplitn(3, ':');
            let (column, row, path) = (parts.next()?, parts.next()?, parts.next()?);
            (path.ends_with(".go") && row.parse::<usize>().is_ok() && column.parse::<usize>().is_ok()).then(|| Failure {
                name: said.to_string(),
                place: Some(place.strip_prefix("./").unwrap_or(place).to_string()),
                message: format!("{} does not build.", package.split(" [").next().unwrap_or(package)),
            })
        })
        .collect();

    // A package that failed with no test of its own failing: it did not
    // build, or something outside a test stopped it.
    let built_packages: BTreeSet<&str> = built.iter().map(|(package, _)| package.split(" [").next().unwrap_or(package)).collect();
    for (package, (lines, ended)) in &packages {
        if ended.as_deref() == Some("fail") && !packages_with_failures.contains(package) && !built_packages.contains(package.as_str()) {
            let lines: Vec<&str> = lines.iter().map(|line| line.trim_end()).filter(|line| !line.starts_with("FAIL") && !line.starts_with("ok ")).collect();
            failures.push(Failure { name: package.clone(), place: None, message: kept(&lines) });
        }
    }

    if passed + ignored + failures.len() == 0 && (!succeeded || !errors.is_empty()) {
        let mut said: Vec<String> = other.iter().map(|line| line.to_string()).collect();
        said.extend(built.iter().map(|(_, line)| line.trim_end().to_string()));
        said.extend(packages.values().flat_map(|(lines, _)| lines.iter().map(|line| line.trim_end().to_string())));
        return Outcome::Broken { said: last_lines(&said.join("\n"), MAX_UNREAD_LINES), errors };
    }
    let mut all = errors;
    all.extend(failures);
    Outcome::Ran { passed, failures: all, ignored }
}

/// The folder of a package, from the folder the module is in, if it is in
/// the module.
fn folder_of(module: Option<&str>, package: &str) -> Option<String> {
    let module = module?;
    if package == module {
        return Some(String::new());
    }
    package.strip_prefix(module)?.strip_prefix('/').map(str::to_string)
}

/// Where a test failed: the first `file_test.go:12:` it logged, which is
/// from its package's folder, or else the first line of a panic's trace
/// in the folder, which is a whole path.
fn place_of(root: &Path, folder: &Option<String>, output: &[String]) -> Option<String> {
    let logged = output.iter().find_map(|line| {
        let (place, _) = line.trim_start().split_once(": ")?;
        let (file, row) = place.rsplit_once(':')?;
        (file.ends_with(".go") && !file.contains('/') && row.parse::<usize>().is_ok()).then(|| place.to_string())
    });
    if let Some(place) = logged {
        return Some(match folder.as_deref() {
            Some("") | None => place,
            Some(folder) => format!("{folder}/{place}"),
        });
    }
    output.iter().find_map(|line| {
        let frame = line.trim().split(" +0x").next()?;
        let (path, row) = frame.rsplit_once(':')?;
        if !path.ends_with(".go") || row.parse::<usize>().is_err() {
            return None;
        }
        inside(root, path).map(|path| format!("{path}:{row}"))
    })
}

/// What a test said, without the lines that only say it ran, paused,
/// went on or ended, and without a panic's trace, whose place is told
/// apart.
fn message_of(output: &[String]) -> String {
    let said: Vec<&str> = output
        .iter()
        .map(|line| line.trim_end())
        .take_while(|line| !line.starts_with("goroutine "))
        .filter(|line| !["=== RUN", "=== PAUSE", "=== CONT", "=== NAME", "--- FAIL", "--- PASS", "--- SKIP"].iter().any(|start| line.trim_start().starts_with(start)))
        .map(str::trim)
        .collect();
    kept(&said)
}

#[cfg(test)]
mod tests {
    use super::super::testing::{found, ran};
    use super::super::{command, picked, read, Runner};
    use super::*;
    use crate::project::testing::TempProject;

    const SUMS_TEST: &str = "package sums\n\nimport \"testing\"\n\nfunc TestAdd(t *testing.T) {\n\tif Add(1, 2) != 3 {\n\t\tt.Fatal(\"bad\")\n\t}\n}\n\nfunc TestWrong(t *testing.T) {\n\tgot := Add(2, 2)\n\tif got != 5 {\n\t\tt.Errorf(\"Add(2, 2) = %d, want 5\", got)\n\t}\n}\n\nfunc TestSkipped(t *testing.T) { t.Skip(\"later\") }\n\nfunc TestTable(t *testing.T) {\n\tt.Run(\"one\", func(t *testing.T) {})\n\tt.Run(\"two\", func(t *testing.T) { t.Error(\"two is wrong\") })\n}\n\nfunc TestPanics(t *testing.T) {\n\tvar m map[string]int\n\tm[\"a\"] = 1\n}\n";

    fn module() -> TempProject {
        TempProject::new(&[
            ("go.mod", "module example.com/sums\n\ngo 1.22\n"),
            ("sums.go", "package sums\n\nfunc Add(a, b int) int { return a + b }\n"),
            ("sums_test.go", SUMS_TEST),
            ("sub/sub.go", "package sub\n\nfunc Half(n int) int { return n / 2 }\n"),
            ("sub/sub_test.go", "package sub\n\nimport \"testing\"\n\nfunc TestHalf(t *testing.T) {\n\tif Half(4) != 2 {\n\t\tt.Fatal(\"no\")\n\t}\n}\n"),
        ])
    }

    fn failure<'a>(outcome: &'a Outcome, name: &str) -> &'a Failure {
        let Outcome::Ran { failures, .. } = outcome else { panic!("not run: {outcome:?}") };
        failures.iter().find(|failure| failure.name == name).unwrap_or_else(|| panic!("no failure {name} in {failures:?}"))
    }

    #[test]
    fn go_failures_are_read_with_their_place_and_message() {
        if !found("go") {
            return;
        }
        let folder = module();
        assert_eq!(super::super::runner(&folder.root), Some(Runner::Go));
        let (output, succeeded) = ran(&folder, &command(Runner::Go, None));
        let outcome = read(Runner::Go, &folder.root, &output, succeeded);
        let Outcome::Ran { passed, failures, ignored } = &outcome else { panic!("not run: {outcome:?}") };
        // TestAdd, TestTable/one and TestHalf; TestTable is counted by its subtests.
        assert_eq!((*passed, failures.len(), *ignored), (3, 3, 1), "{failures:?}");
        let wrong = failure(&outcome, "TestWrong");
        assert_eq!((wrong.place.as_deref(), wrong.message.as_str()), (Some("sums_test.go:14"), "sums_test.go:14: Add(2, 2) = 4, want 5"));
        assert_eq!(failure(&outcome, "TestTable/two").place.as_deref(), Some("sums_test.go:22"));
        let panicked = failure(&outcome, "TestPanics");
        assert_eq!(panicked.place.as_deref(), Some("sums_test.go:27"));
        assert!(panicked.message.starts_with("panic: assignment to entry in nil map"), "{panicked:?}");

        // A package that does not build is told by its errors, with their
        // places; the others' tests still count.
        folder.write("sub/sub_test.go", "package sub\n\nimport \"testing\"\n\nfunc TestHalf(t *testing.T) {\n\tif Halve(4) != 2 {\n\t\tt.Fatal(\"no\")\n\t}\n}\n");
        let (output, succeeded) = ran(&folder, &command(Runner::Go, None));
        let outcome = read(Runner::Go, &folder.root, &output, succeeded);
        let error = failure(&outcome, "undefined: Halve");
        assert_eq!((error.place.as_deref(), error.message.as_str()), (Some("sub/sub_test.go:6:5"), "example.com/sums/sub does not build."));
        assert!(matches!(outcome, Outcome::Ran { passed: 2, .. }), "{outcome:?}");

        // With nothing that builds, the run is broken.
        folder.write("sums_test.go", "package sums\n\nfunc TestNothing(t *testing.T) {}\n");
        let (output, succeeded) = ran(&folder, &command(Runner::Go, Some("TestHalf")));
        let outcome = read(Runner::Go, &folder.root, &output, succeeded);
        let Outcome::Broken { said, errors } = &outcome else { panic!("not broken: {outcome:?}") };
        assert!(errors.iter().any(|error| error.name == "undefined: testing" && error.place.as_deref() == Some("sums_test.go:3:21")), "{errors:?}");
        assert!(said.contains("undefined: Halve"), "{said}");
    }

    #[test]
    fn the_go_test_at_the_cursor_is_run_alone_in_its_package() {
        let folder = module();
        let test = |name: &str| Scope { kind: "function_declaration", name: name.to_string(), marks: Vec::new() };
        let pick = |file: &str, scopes: &[Scope]| picked(Runner::Go, &folder.root, &folder.path(file), scopes);
        assert_eq!(pick("sub/sub_test.go", &[test("TestHalf")]).unwrap(), Picked { name: "TestHalf".into(), command: "go test -json -run '^TestHalf$' './sub'".into() });
        assert_eq!(pick("sums_test.go", &[test("TestWrong")]).unwrap().command, "go test -json -run '^TestWrong$' '.'");
        assert!(pick("sums_test.go", &[test("Testify")]).is_err());
        assert!(pick("sums_test.go", &[test("helper")]).is_err());
        assert!(pick("sums.go", &[test("TestAdd")]).is_err());
        assert!(is_test("Test") && is_test("Test_add") && is_test("TestÄ") && !is_test("Tester"));

        if !found("go") {
            return;
        }
        let (output, succeeded) = ran(&folder, &pick("sums_test.go", &[test("TestWrong")]).unwrap().command);
        let outcome = read(Runner::Go, &folder.root, &output, succeeded);
        assert!(matches!(&outcome, Outcome::Ran { passed: 0, failures, ignored: 0 } if failures.len() == 1 && failures[0].name == "TestWrong"), "{outcome:?}");
    }
}
