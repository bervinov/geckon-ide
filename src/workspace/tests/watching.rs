//! The watcher at work in a window: what something else changes in the
//! open folder shows within moments, told by the system. The clock that
//! paces the window's looks at the disk is not moved in these tests, so
//! nothing here is found by looking.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use super::*;
use crate::project::WatchInTests;

/// The longest a test waits for the watcher. Changes are seen in tens of
/// milliseconds; the margin is for a machine busy with other work.
const PATIENCE: Duration = Duration::from_secs(5);

/// Lets real time pass, the main thread taking in what arrives, until
/// `done` says so. Says how long that took.
fn wait_until(what: &str, cx: &mut TestAppContext, mut done: impl FnMut(&mut TestAppContext) -> bool) -> Duration {
    let start = Instant::now();
    loop {
        cx.run_until_parked();
        if done(cx) {
            return start.elapsed();
        }
        assert!(start.elapsed() < PATIENCE, "waited in vain for {what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Opens `path` in a window whose folder is watched, once the watcher has
/// started.
fn open_watched(path: &Path, cx: &mut TestAppContext) -> WindowHandle<Workspace> {
    cx.update(|cx| cx.set_global(WatchInTests));
    let window = open(path, cx);
    wait_until("the watcher to start", cx, |cx| window.update(cx, |workspace, _, cx| workspace.project.read(cx).is_watched()).unwrap());
    window
}

/// Writes a file from another thread, as another program would.
fn write_elsewhere(path: PathBuf, text: &'static str) {
    std::thread::spawn(move || std::fs::write(path, text).unwrap()).join().unwrap();
}

fn files(window: WindowHandle<Workspace>, cx: &mut TestAppContext) -> Vec<String> {
    let files = window.update(cx, |workspace, _, cx| workspace.project.read(cx).files()).unwrap();
    files.iter().map(|file| file.display().to_string()).collect()
}

#[gpui::test]
fn a_file_written_by_another_program_shows_in_its_tab_within_moments(cx: &mut TestAppContext) {
    let folder = TempProject::new(&[("a.rs", "fn a() {}\n"), ("b.rs", "fn b() {}\n")]);
    let elsewhere = TempProject::new(&[("notes.md", "one\n")]);
    let window = open_watched(&folder.root, cx);
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    for name in ["b.rs", "a.rs"] {
        window.update(&mut cx, |workspace, window, cx| workspace.open_path(&folder.path(name), window, cx)).unwrap();
    }
    window.update(&mut cx, |_, window, _| window.activate_window()).unwrap();
    cx.run_until_parked();

    write_elsewhere(folder.path("a.rs"), "fn changed() {}\n");
    wait_until("a.rs to be read again", &mut cx, |cx| file_text(window, cx) == "fn changed() {}\n");
    assert_eq!(tabs(window, &mut cx), ["b.rs", "[a.rs]"]);

    // Unsaved changes are never replaced: the user is told, as before.
    cx.simulate_input("mine ");
    write_elsewhere(folder.path("a.rs"), "theirs\n");
    let told = "a.rs has changed on disk while it has unsaved changes here. Saving it will ask which to keep.";
    wait_until("the user to be told", &mut cx, |cx| error_of(window, cx).as_deref() == Some(told));
    assert_eq!(file_text(window, &mut cx), "mine fn changed() {}\n");
    cx.simulate_keystrokes("cmd-s");
    cx.simulate_prompt_answer("Reload from Disk");
    cx.run_until_parked();
    assert_eq!(file_text(window, &mut cx), "theirs\n");

    // A window that is not in front is kept current all the same.
    window.update(&mut cx, |workspace, window, cx| workspace.open_path(&folder.path("b.rs"), window, cx)).unwrap();
    cx.deactivate_window();
    write_elsewhere(folder.path("b.rs"), "while away\n");
    wait_until("b.rs to be read again", &mut cx, |cx| file_text(window, cx) == "while away\n");

    // A file outside the folder is not watched: it is looked at every
    // little while, as before, while the window is in front.
    window.update(&mut cx, |_, window, _| window.activate_window()).unwrap();
    window.update(&mut cx, |workspace, window, cx| workspace.open_path(&elsewhere.path("notes.md"), window, cx)).unwrap();
    cx.run_until_parked();
    write_elsewhere(elsewhere.path("notes.md"), "two\n");
    a_moment_passes(&mut cx);
    assert_eq!(file_text(window, &mut cx), "two\n");
}

#[gpui::test]
fn files_made_removed_and_renamed_reach_the_list_of_files(cx: &mut TestAppContext) {
    let folder = TempProject::new(&[(".gitignore", "*.log\n"), ("a.rs", ""), ("sub/c.rs", "")]);
    let window = open_watched(&folder.root, cx);
    cx.run_until_parked();
    assert_eq!(files(window, cx), [".gitignore", "a.rs", "sub/c.rs"]);

    std::thread::spawn({
        let path = folder.path("sub/d.rs");
        move || std::fs::write(path, "").unwrap()
    });
    wait_until("a new file to be listed", cx, |cx| files(window, cx).contains(&"sub/d.rs".to_string()));
    std::fs::remove_file(folder.path("sub/c.rs")).unwrap();
    wait_until("a removed file to go", cx, |cx| files(window, cx) == [".gitignore", "a.rs", "sub/d.rs"]);

    // A new folder is listed with what is in it, minus what is ignored.
    for (path, text) in [("new/x.rs", ""), ("new/deep/y.rs", ""), ("new/z.log", "")] {
        folder.write(path, text);
    }
    wait_until("a new folder to be listed", cx, |cx| files(window, cx) == [".gitignore", "a.rs", "new/deep/y.rs", "new/x.rs", "sub/d.rs"]);
    std::fs::rename(folder.path("new"), folder.path("moved")).unwrap();
    wait_until("a renamed folder to be followed", cx, |cx| files(window, cx) == [".gitignore", "a.rs", "moved/deep/y.rs", "moved/x.rs", "sub/d.rs"]);
    std::fs::remove_dir_all(folder.path("moved")).unwrap();
    wait_until("a removed folder to go", cx, |cx| files(window, cx) == [".gitignore", "a.rs", "sub/d.rs"]);

    // What is ignored changes: the folder is listed again.
    folder.write("b.log", "");
    folder.write(".gitignore", "");
    wait_until("the new rules to hold", cx, |cx| files(window, cx) == [".gitignore", "a.rs", "b.log", "sub/d.rs"]);
}

#[gpui::test]
fn a_burst_of_files_written_where_git_ignores_costs_the_window_nothing(cx: &mut TestAppContext) {
    // `target/` is made after the watcher starts, so the system tells of
    // what is written there and it is dropped here. (One there from the
    // start is left out of what the system tells at all.)
    let folder = TempProject::new(&[(".gitignore", "target/\n"), ("a.rs", "")]);
    let window = open_watched(&folder.root, cx);
    let project = window.update(cx, |workspace, _, _| workspace.project.clone()).unwrap();
    let heard: Rc<RefCell<Vec<String>>> = Rc::default();
    let _listening = cx.update(|cx| {
        let heard = heard.clone();
        cx.subscribe(&project, move |_, event, _| match event {
            ProjectEvent::ChangedOnDisk(changes) => heard.borrow_mut().extend(changes.paths.iter().map(|path| path.display().to_string())),
            ProjectEvent::FilesChanged => heard.borrow_mut().push("files changed".into()),
            _ => {}
        })
    });
    cx.run_until_parked();
    let revision = project.read_with(cx, |project, _| project.revision());

    let target = folder.path("target/debug");
    let done = folder.path("done.rs");
    let start = Instant::now();
    std::thread::spawn(move || {
        std::fs::create_dir_all(&target).unwrap();
        for file in 0..10_000 {
            std::fs::write(target.join(format!("unit-{file}.o")), "").unwrap();
        }
        std::fs::write(done, "").unwrap();
    })
    .join()
    .unwrap();
    let written = start.elapsed();
    wait_until("the file written after the burst", cx, |cx| files(window, cx).contains(&"done.rs".to_string()));
    println!("10,000 ignored files written in {written:?}, the next one seen {:?} after the first", start.elapsed());

    // The window heard of one file and of nothing in `target/`. On a busy
    // machine the system may drop events in such a burst and ask for
    // everything to be looked at again; that costs a listing or two, not
    // work for each file.
    let done = folder.path("done.rs").display().to_string();
    let heard = heard.borrow();
    assert!(heard.len() <= 8 && heard.iter().all(|what| *what == done || what == "files changed"), "{heard:?}");
    let after = project.read_with(cx, |project, _| project.revision());
    assert!(after - revision <= 8, "the project changed {} times", after - revision);
}

#[gpui::test]
fn what_git_says_follows_commits_and_checkouts_made_outside(cx: &mut TestAppContext) {
    let folder = TempProject::new(&[("a.rs", "one\n")]);
    crate::git::testing::init_repo(&folder);
    crate::git::testing::set_author(&folder);
    let window = open_watched(&folder.root, cx);
    let project = window.update(cx, |workspace, _, _| workspace.project.clone()).unwrap();
    let status = |cx: &mut TestAppContext| project.read_with(cx, |project, _| project.git_status(&folder.path("a.rs")));
    wait_until("git to be asked", cx, |cx| project.read_with(cx, |project, _| project.branch() == Some("trunk")));

    folder.write("a.rs", "two\n");
    wait_until("a.rs to show as changed", cx, |cx| status(cx) == Some(crate::git::FileStatus::Modified));
    let git = |args: &[&str]| assert!(std::process::Command::new("git").arg("-C").arg(&folder.root).args(args).output().unwrap().status.success());
    git(&["commit", "-q", "-am", "second"]);
    wait_until("the commit to be seen", cx, |cx| status(cx).is_none());
    git(&["checkout", "-q", "-b", "other"]);
    wait_until("the checkout to be seen", cx, |cx| project.read_with(cx, |project, _| project.branch() == Some("other")));
}

#[gpui::test]
fn the_search_trusts_what_it_keeps_only_while_the_folder_is_watched(cx: &mut TestAppContext) {
    let folder = TempProject::new(&[("a.rs", "")]);
    let other = TempProject::new(&[("b.rs", "")]);
    let window = open_watched(&folder.root, cx);
    let cache = crate::search::text_cache();
    assert!(cache.is_watched(&folder.root));

    // Another folder is opened: nobody tells of the first one's changes
    // any more, and the second is trusted once its own watcher runs.
    let project = window.update(cx, |workspace, _, _| workspace.project.clone()).unwrap();
    project.update(cx, |project, cx| project.set_root(&other.root, cx).unwrap());
    assert!(!cache.is_watched(&folder.root));
    wait_until("the other folder to be watched", cx, |cx| project.read_with(cx, |project, _| project.is_watched()));
    assert!(cache.is_watched(&other.root));
}

/// Not a test: how soon a file written by another program shows in its
/// tab. Run with `cargo test --release --offline -- --ignored
/// measure_a_write_reaching_its_tab --nocapture`.
#[gpui::test]
#[ignore]
fn measure_a_write_reaching_its_tab(cx: &mut TestAppContext) {
    let folder = TempProject::new(&[("a.rs", "fn a() {}\n")]);
    let window = open_watched(&folder.root, cx);
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    window.update(&mut cx, |workspace, window, cx| workspace.open_path(&folder.path("a.rs"), window, cx)).unwrap();
    cx.run_until_parked();
    // The moment the tab took in the new text. Tests run on one thread,
    // so the git that is asked afterwards, which in the app runs on
    // another, would otherwise be counted in.
    let editor = window.update(&mut cx, |workspace, _, cx| workspace.active_editor(cx).unwrap()).unwrap();
    let seen: Rc<RefCell<Option<(Instant, String)>>> = Rc::default();
    let _observing = cx.update(|_, cx| {
        let seen = seen.clone();
        cx.observe(&editor, move |editor, cx| *seen.borrow_mut() = Some((Instant::now(), editor.read(cx).text())))
    });
    let mut delays: Vec<Duration> = (0..21)
        .map(|run| {
            std::thread::sleep(Duration::from_millis(50));
            cx.run_until_parked();
            let text = format!("fn a_{run}() {{}}\n");
            let start = Instant::now();
            std::fs::write(folder.path("a.rs"), &text).unwrap();
            loop {
                cx.run_until_parked();
                if let Some((when, shown)) = seen.borrow().as_ref()
                    && *shown == text
                {
                    return *when - start;
                }
                assert!(start.elapsed() < PATIENCE);
                std::thread::sleep(Duration::from_micros(100));
            }
        })
        .collect();
    delays.sort();
    println!("from a write to its tab: median {:?}, fastest {:?}, slowest {:?}", delays[10], delays[0], delays[20]);
}
