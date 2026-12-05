//! JavaScript's tests, through the project's own `npm test`: Jest, read
//! from its report in JSON, and Node's own runner, read from its report in
//! TAP; and the one test at the cursor in either.

use std::path::Path;

use serde_json::Value;

use super::{kept, last_lines, quoted, regex_escaped, relative, Failure, Outcome, Picked, Runner, MAX_UNREAD_LINES};
use crate::syntax::Scope;

/// Jest's run, its report in JSON on a line of its own, each test with the
/// line it is written on.
pub(super) const JEST: &str = "npm test --silent -- --json --testLocationInResults";

/// Node's run, its report in TAP, of the tests whose whole names (their
/// groups' and their own, a space between) match `pattern`, or of all.
///
/// The options go in `NODE_OPTIONS` rather than after `npm test --`: Node
/// takes options only before the files it is given, and a test script that
/// names its files would leave them after. `NODE_OPTIONS` quotes in double
/// quotes, with a backslash before a quote or a backslash.
pub(super) fn node_command(pattern: Option<&str>) -> String {
    let mut options = "--test-reporter=tap".to_string();
    if let Some(pattern) = pattern {
        options.push_str(&format!(" --test-name-pattern=\"{}\"", pattern.replace('\\', "\\\\").replace('"', "\\\"")));
    }
    format!("NODE_OPTIONS={} npm test --silent", quoted(&options))
}

/// The test, or group of tests, at the cursor: the `describe`, `test` and
/// `it` calls around it with a name in quotes, run alone by their whole
/// name.
pub(super) fn picked(runner: Runner, root: &Path, file: &Path, scopes: &[Scope]) -> Result<Picked, String> {
    let calls: Vec<&Scope> = scopes.iter().filter(|scope| scope.kind == "call_expression").collect();
    let Some(innermost) = calls.last() else {
        return Err("The cursor is not in a test: a describe, test or it called with a name in quotes.".to_string());
    };
    let name = calls.iter().map(|scope| scope.name.as_str()).collect::<Vec<_>>().join(" ");
    let group = innermost.marks.first().is_some_and(|call| call == "describe");
    let command = match runner {
        Runner::Jest => {
            let relative = file.strip_prefix(root).map_err(|_| "The file is not in the folder.".to_string())?;
            // Jest matches the whole name, so a group's ends where its
            // tests' names go on.
            let pattern = format!("^{}{}", regex_escaped(&name), if group { "( |$)" } else { "$" });
            format!("{JEST} {} -t {}", quoted(&regex_escaped(&relative.to_string_lossy())), quoted(&pattern))
        }
        // Node runs every test of a group whose name matches.
        _ => node_command(Some(&format!("^{}$", regex_escaped(&name)))),
    };
    Ok(Picked { name, command })
}

/// Jest's report: the line of JSON that counts the tests, and in it each
/// test file's tests, those that failed with what they said and where.
pub(super) fn read_jest(root: &Path, output: &str, succeeded: bool) -> Outcome {
    let report = output.lines().filter(|line| line.starts_with('{') && line.contains("\"numTotalTests\"")).find_map(|line| serde_json::from_str::<Value>(line).ok());
    let Some(report) = report else {
        return match succeeded {
            true => Outcome::Unread { succeeded, output: last_lines(output, MAX_UNREAD_LINES) },
            false => Outcome::Broken { said: last_lines(output, MAX_UNREAD_LINES), errors: Vec::new() },
        };
    };
    let count = |key: &str| report[key].as_u64().unwrap_or(0) as usize;
    let mut failures = Vec::new();
    // Test files that could not be run, such as one that does not parse.
    let mut broken = Vec::new();
    for file in report["testResults"].as_array().into_iter().flatten() {
        let path = file["name"].as_str().unwrap_or_default();
        let shown = relative(root, path);
        let tests = file["assertionResults"].as_array().cloned().unwrap_or_default();
        if tests.is_empty() && file["status"] == "failed" {
            let message = without_colours(file["message"].as_str().unwrap_or_default());
            let lines: Vec<&str> = message.lines().collect();
            broken.push(Failure { name: shown.clone(), place: line_in(&message, path).map(|line| format!("{shown}:{line}")).or(Some(shown)), message: kept(&lines) });
            continue;
        }
        for test in tests.iter().filter(|test| test["status"] == "failed") {
            let mut names: Vec<&str> = test["ancestorTitles"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            names.push(test["title"].as_str().unwrap_or_default());
            let said = test["failureMessages"].as_array().and_then(|messages| messages.first()).and_then(Value::as_str).map(without_colours).unwrap_or_default();
            let line = line_in(&said, path).or_else(|| test["location"]["line"].as_u64().map(|line| line as usize));
            // The message without its stack, whose place is told apart.
            let message: Vec<&str> = said.lines().take_while(|line| !line.trim_start().starts_with("at ")).collect();
            failures.push(Failure { name: names.join(" › "), place: Some(line.map(|line| format!("{shown}:{line}")).unwrap_or(shown.clone())), message: kept(&message) });
        }
    }
    if count("numTotalTests") == 0 && !broken.is_empty() {
        let said = broken.iter().map(|failure| format!("{}\n{}", failure.name, failure.message)).collect::<Vec<_>>().join("\n\n");
        return Outcome::Broken { said, errors: broken };
    }
    broken.extend(failures);
    Outcome::Ran { passed: count("numPassedTests"), failures: broken, ignored: count("numPendingTests") + count("numTodoTests") }
}

/// The line of `file` the first frame of a stack in it is on:
/// `at f (/path/file.js:12:5)` or `at /path/file.js:12:5`.
fn line_in(stack: &str, file: &str) -> Option<usize> {
    if file.is_empty() {
        return None;
    }
    stack.lines().find_map(|line| {
        let after = &line[line.find(file)? + file.len()..];
        after.strip_prefix(':')?.split(|ch: char| !ch.is_ascii_digit()).next()?.parse().ok()
    })
}

/// `text` without the escapes that colour it in a terminal.
fn without_colours(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' {
            // ESC [ … a letter
            for next in chars.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            plain.push(ch);
        }
    }
    plain
}

/// One result of Node's TAP report: `ok` or `not ok`, its name and the
/// names of the groups it is in, and the fields under it.
struct TapResult {
    ok: bool,
    names: Vec<String>,
    fields: Vec<(String, String)>,
    /// The lines of comment just before it, where Node puts what a file
    /// that could not be run said.
    comments: Vec<String>,
}

impl TapResult {
    fn field(&self, key: &str) -> Option<&str> {
        self.fields.iter().find(|(name, _)| name == key).map(|(_, value)| value.as_str())
    }
}

/// Node's TAP report: a result for each test and group, those in a group
/// four spaces further in, each with its fields (where it is written, its
/// error and stack) between `---` and `...`; and the counts at the end.
pub(super) fn read_tap(root: &Path, output: &str, succeeded: bool) -> Outcome {
    let lines: Vec<&str> = output.lines().collect();
    let count = |key: &str| {
        lines.iter().rev().find_map(|line| line.strip_prefix("# ")?.strip_prefix(key)?.strip_prefix(' ')?.trim().parse::<usize>().ok())
    };
    let Some(total) = count("tests") else {
        return match succeeded {
            true => Outcome::Unread { succeeded, output: last_lines(output, MAX_UNREAD_LINES) },
            false => Outcome::Broken { said: last_lines(output, MAX_UNREAD_LINES), errors: Vec::new() },
        };
    };

    let mut results = Vec::new();
    // The names of the groups open at each depth.
    let mut groups: Vec<String> = Vec::new();
    let mut comments: Vec<String> = Vec::new();
    let mut at = 0;
    while at < lines.len() {
        let line = lines[at];
        at += 1;
        let indent = line.len() - line.trim_start().len();
        let depth = indent / 4;
        let text = line.trim_start();
        if let Some(name) = text.strip_prefix("# Subtest: ") {
            groups.truncate(depth);
            groups.push(name.to_string());
            continue;
        }
        if let Some(comment) = text.strip_prefix("# ") {
            comments.push(comment.to_string());
            continue;
        }
        let (ok, rest) = match (text.strip_prefix("ok "), text.strip_prefix("not ok ")) {
            (Some(rest), _) => (true, rest),
            (_, Some(rest)) => (false, rest),
            _ => continue,
        };
        let name = rest.split_once(" - ").map(|(_, name)| name).unwrap_or(rest);
        let name = name.split(" # ").next().unwrap_or(name).to_string();
        groups.truncate(depth);
        let mut names = groups.clone();
        names.push(name);
        // The fields, two spaces further in than the result.
        let mut fields = Vec::new();
        if lines.get(at).is_some_and(|next| next.trim() == "---") {
            at += 1;
            let inner = indent + 2;
            while at < lines.len() && lines[at].trim() != "..." {
                let line = lines[at];
                at += 1;
                let Some((key, value)) = line.get(inner..).filter(|_| line.len() - line.trim_start().len() == inner).and_then(|field| field.split_once(':')) else {
                    continue;
                };
                let value = value.trim();
                let value = if value.starts_with('|') {
                    // A block: the lines further in.
                    let mut block = Vec::new();
                    while at < lines.len() && (lines[at].trim().is_empty() || lines[at].len() - lines[at].trim_start().len() > inner) {
                        block.push(lines[at].trim());
                        at += 1;
                    }
                    block.join("\n").trim_end().to_string()
                } else if let Some(quoted) = value.strip_prefix('\'').and_then(|value| value.strip_suffix('\'')) {
                    quoted.replace("''", "'")
                } else {
                    value.to_string()
                };
                fields.push((key.to_string(), value));
            }
            at += 1;
        }
        results.push(TapResult { ok, names, fields, comments: std::mem::take(&mut comments) });
    }

    let failures = results
        .iter()
        .filter(|result| !result.ok && result.field("type") != Some("suite") && result.field("failureType") != Some("subtestsFailed"))
        .map(|result| {
            let location = result.field("location").unwrap_or_default();
            let file = location.rsplitn(3, ':').nth(2).unwrap_or(location);
            let line = result.field("stack").and_then(|stack| line_in(stack, file)).or_else(|| location.rsplit(':').nth(1).and_then(|line| line.parse().ok()));
            let shown = relative(root, file);
            let place = (!file.is_empty()).then(|| line.map(|line| format!("{shown}:{line}")).unwrap_or(shown));
            let error = result.field("error").unwrap_or_default();
            // A file that could not be run says why in the comments over it,
            // down to where its stack starts.
            let message = if error == "test failed" && !result.comments.is_empty() {
                let said: Vec<&str> = result.comments.iter().map(String::as_str).take_while(|line| !line.trim_start().starts_with("at ")).collect();
                kept(&said)
            } else {
                let said: Vec<&str> = error.lines().collect();
                kept(&said)
            };
            Failure { name: result.names.join(" > "), place, message }
        })
        .collect::<Vec<_>>();
    let passed = count("pass").unwrap_or(0);
    let ignored = count("skipped").unwrap_or(0) + count("todo").unwrap_or(0);
    if total == 0 && !succeeded && failures.is_empty() {
        return Outcome::Broken { said: last_lines(output, MAX_UNREAD_LINES), errors: Vec::new() };
    }
    Outcome::Ran { passed, failures, ignored }
}

#[cfg(test)]
mod tests {
    use super::super::testing::{found, ran};
    use super::super::{command, picked, read, runner};
    use super::*;
    use crate::project::testing::TempProject;

    const SUMS_TEST: &str = "const test = require('node:test');\nconst { describe, it } = require('node:test');\nconst assert = require('node:assert');\nconst { add } = require('../sums');\n\ntest('adds', () => {\n  assert.strictEqual(add(1, 2), 3);\n});\n\ntest('adds wrong', () => {\n  const got = add(2, 2);\n  assert.strictEqual(got, 5);\n});\n\ndescribe('more sums', () => {\n  it('works with zero', () => {\n    assert.strictEqual(add(0, 0), 0);\n  });\n  it('fails on \"negatives\"', () => {\n    assert.equal(add(-1, -1), 2, 'negatives add up');\n  });\n});\n\ntest('throws', () => {\n  throw new Error('boom');\n});\n\ntest.skip('later', () => {});\n";

    fn node_project(script: &str) -> TempProject {
        let package = serde_json::json!({ "name": "sums", "version": "1.0.0", "scripts": { "test": script } }).to_string();
        TempProject::new(&[("package.json", &package), ("sums.js", "exports.add = (a, b) => a + b;\n"), ("test/sums.test.js", SUMS_TEST)])
    }

    fn failure<'a>(outcome: &'a Outcome, name: &str) -> &'a Failure {
        let Outcome::Ran { failures, .. } = outcome else { panic!("not run: {outcome:?}") };
        failures.iter().find(|failure| failure.name == name).unwrap_or_else(|| panic!("no failure {name} in {failures:?}"))
    }

    fn call(name: &str, call: &str) -> Scope {
        Scope { kind: "call_expression", name: name.to_string(), marks: vec![call.to_string()] }
    }

    #[test]
    fn the_runner_of_an_npm_project_is_known_from_its_test_script() {
        let with = |script: &str| runner(&node_project(script).root);
        assert_eq!(with("jest"), Some(Runner::Jest));
        assert_eq!(with("cross-env CI=1 jest --coverage"), Some(Runner::Jest));
        assert_eq!(with("tsc && node --test"), Some(Runner::NodeTest));
        assert_eq!(with("node --import tsx --test 'test/**/*.ts'"), Some(Runner::NodeTest));
        assert_eq!(with("mocha"), Some(Runner::Npm));
        assert_eq!(with("node test.js"), Some(Runner::Npm));
        assert_eq!(command(Runner::Jest, Some("adds")), "npm test --silent -- --json --testLocationInResults -t 'adds'");
        assert_eq!(command(Runner::NodeTest, None), "NODE_OPTIONS='--test-reporter=tap' npm test --silent");
        assert_eq!(command(Runner::NodeTest, Some(r#"say "hi" \o/"#)), r#"NODE_OPTIONS='--test-reporter=tap --test-name-pattern="say \"hi\" \\o/"' npm test --silent"#);
    }

    #[test]
    fn node_test_failures_are_read_with_their_place_and_message() {
        if !found("node") || !found("npm") {
            return;
        }
        // A script that names its files, after which Node would take no
        // options.
        let folder = node_project("node --test 'test/**/*.test.js'");
        let (output, succeeded) = ran(&folder, &command(Runner::NodeTest, None));
        let outcome = read(Runner::NodeTest, &folder.root, &output, succeeded);
        let Outcome::Ran { passed, failures, ignored } = &outcome else { panic!("not run: {outcome:?}\n{output}") };
        assert_eq!((*passed, failures.len(), *ignored), (2, 3, 1), "{failures:?}");
        let wrong = failure(&outcome, "adds wrong");
        assert_eq!(wrong.place.as_deref(), Some("test/sums.test.js:12"));
        assert!(wrong.message.contains("4 !== 5"), "{wrong:?}");
        let negatives = failure(&outcome, "more sums > fails on \"negatives\"");
        assert_eq!((negatives.place.as_deref(), negatives.message.as_str()), (Some("test/sums.test.js:20"), "negatives add up"));
        assert_eq!(failure(&outcome, "throws").message, "boom");

        // One test, by its whole name, quotes and all.
        let one = picked(Runner::NodeTest, &folder.root, &folder.path("test/sums.test.js"), &[call("more sums", "describe"), call("fails on \"negatives\"", "it")]).unwrap();
        assert_eq!(one.name, "more sums fails on \"negatives\"");
        let (output, succeeded) = ran(&folder, &one.command);
        let outcome = read(Runner::NodeTest, &folder.root, &output, succeeded);
        assert!(matches!(&outcome, Outcome::Ran { passed: 0, failures, ignored: 0 } if failures.len() == 1), "{outcome:?}");
        // A group runs all of its tests.
        let group = picked(Runner::NodeTest, &folder.root, &folder.path("test/sums.test.js"), &[call("more sums", "describe")]).unwrap();
        let (output, succeeded) = ran(&folder, &group.command);
        assert!(matches!(read(Runner::NodeTest, &folder.root, &output, succeeded), Outcome::Ran { passed: 1, ref failures, .. } if failures.len() == 1));

        // A file that does not parse is a failure that says why.
        folder.write("test/broken.test.js", "const x = ;\n");
        let (output, succeeded) = ran(&folder, &command(Runner::NodeTest, None));
        let outcome = read(Runner::NodeTest, &folder.root, &output, succeeded);
        let broken = failure(&outcome, "test/broken.test.js");
        assert_eq!(broken.place.as_deref(), Some("test/broken.test.js:1"));
        assert!(broken.message.contains("SyntaxError: Unexpected token ';'"), "{broken:?}");

        assert!(picked(Runner::NodeTest, &folder.root, &folder.path("sums.js"), &[]).is_err());
    }

    #[test]
    fn jest_failures_are_read_from_its_report() {
        let root = Path::new("/p");
        let report = serde_json::json!({
            "numFailedTestSuites": 2, "numPassedTests": 3, "numFailedTests": 1, "numPendingTests": 1, "numTodoTests": 1, "numTotalTests": 6,
            "success": false,
            "testResults": [
                {
                    "name": "/p/src/sums.test.js", "status": "failed", "message": "",
                    "assertionResults": [
                        { "ancestorTitles": ["sums"], "title": "adds", "fullName": "sums adds", "status": "passed", "failureMessages": [], "location": { "line": 3, "column": 3 } },
                        {
                            "ancestorTitles": ["sums", "negatives"], "title": "adds them", "fullName": "sums negatives adds them", "status": "failed",
                            "failureMessages": ["Error: \u{1b}[2mexpect(\u{1b}[22m\u{1b}[31mreceived\u{1b}[39m\u{1b}[2m).\u{1b}[22mtoBe\u{1b}[2m(\u{1b}[22m\u{1b}[32mexpected\u{1b}[39m\u{1b}[2m)\u{1b}[22m\n\nExpected: \u{1b}[32m2\u{1b}[39m\nReceived: \u{1b}[31m-2\u{1b}[39m\n    at Object.toBe (/p/src/sums.test.js:9:24)\n    at Promise.then.completed (/p/node_modules/jest-circus/build/utils.js:298:28)"],
                            "location": { "line": 8, "column": 5 }
                        },
                        { "ancestorTitles": [], "title": "later", "status": "pending", "failureMessages": [] }
                    ]
                },
                {
                    "name": "/p/src/broken.test.js", "status": "failed", "assertionResults": [],
                    "message": "  \u{1b}[1m● \u{1b}[22mTest suite failed to run\n\n    SyntaxError: /p/src/broken.test.js: Unexpected token (3:10)\n\n      1 | const x = ;\n"
                }
            ]
        });
        let output = format!("console.log\n    noise from a test\n{report}\n");
        let outcome = read(Runner::Jest, root, &output, false);
        let Outcome::Ran { passed, failures, ignored } = &outcome else { panic!("not run: {outcome:?}") };
        assert_eq!((*passed, *ignored), (3, 2));
        assert_eq!(failures.len(), 2, "{failures:?}");
        let adds = failure(&outcome, "sums › negatives › adds them");
        assert_eq!(adds.place.as_deref(), Some("src/sums.test.js:9"));
        assert_eq!(adds.message, "Error: expect(received).toBe(expected)\nExpected: 2\nReceived: -2");
        let broken = failure(&outcome, "src/broken.test.js");
        assert!(broken.message.contains("SyntaxError: /p/src/broken.test.js: Unexpected token (3:10)"), "{broken:?}");

        // No report at all: what it printed is what there is.
        assert!(matches!(read(Runner::Jest, root, "sh: jest: command not found\n", false), Outcome::Broken { .. }));
        // Only files that could not be run: broken, with them as errors.
        let none = serde_json::json!({ "numTotalTests": 0, "numPassedTests": 0, "testResults": [{ "name": "/p/a.test.js", "status": "failed", "assertionResults": [], "message": "Cannot find module" }] });
        assert!(matches!(read(Runner::Jest, root, &none.to_string(), false), Outcome::Broken { ref errors, .. } if errors.len() == 1));
    }

    #[test]
    fn the_jest_test_at_the_cursor_is_run_by_its_file_and_whole_name() {
        let folder = node_project("jest");
        let file = folder.path("src/sums.test.js");
        let one = picked(Runner::Jest, &folder.root, &file, &[call("sums (big)", "describe"), call("adds", "it")]).unwrap();
        assert_eq!(one.command, "npm test --silent -- --json --testLocationInResults 'src/sums\\.test\\.js' -t '^sums \\(big\\) adds$'");
        let group = picked(Runner::Jest, &folder.root, &file, &[call("sums", "describe")]).unwrap();
        assert!(group.command.ends_with("-t '^sums( |$)'"), "{}", group.command);
        assert!(picked(Runner::Jest, &folder.root, &file, &[Scope { kind: "function_declaration", name: "helper".into(), marks: Vec::new() }]).is_err());
    }
}
