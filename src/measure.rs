//! Not tests: timings of the work that grows with what is opened, taken
//! without a screen. Each prints a table and checks nothing. Run them with
//! `cargo test --release --offline -- --ignored measure_ --nocapture
//! --test-threads 1`; the numbers are what `ROADMAP.md` quotes.

use std::time::{Duration, Instant};

use crate::buffer::Buffer;
use crate::project::testing::TempProject;

/// Runs `work` and says how long it took.
fn timed<T>(what: &str, work: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let done = work();
    println!("{what:<58} {:>10}", shown(start.elapsed()));
    done
}

/// The middle of `runs` timings of `work`, which is told which run it is.
fn typical(what: &str, runs: usize, mut work: impl FnMut(usize)) {
    let mut times: Vec<Duration> = (0..runs)
        .map(|run| {
            let start = Instant::now();
            work(run);
            start.elapsed()
        })
        .collect();
    times.sort();
    println!("{what:<58} {:>10}  (median of {runs}, slowest {})", shown(times[runs / 2]), shown(times[runs - 1]));
}

fn shown(time: Duration) -> String {
    match time.as_micros() {
        micros if micros < 1_000 => format!("{micros} µs"),
        micros if micros < 1_000_000 => format!("{:.1} ms", micros as f64 / 1_000.),
        micros => format!("{:.2} s", micros as f64 / 1_000_000.),
    }
}

/// What this process has in memory, in megabytes, as the system counts it.
fn resident_megabytes() -> f64 {
    let said = std::process::Command::new("ps").args(["-o", "rss=", "-p", &std::process::id().to_string()]).output().unwrap();
    String::from_utf8_lossy(&said.stdout).trim().parse::<f64>().unwrap_or(0.) / 1024.
}

/// What this process has in memory that is its own, in megabytes: the
/// footprint the Activity Monitor shows. Unlike the resident size it leaves
/// out memory the process has given back but the system has not yet taken.
fn footprint_megabytes() -> f64 {
    unsafe extern "C" {
        fn proc_pid_rusage(pid: i32, flavor: i32, buffer: *mut u64) -> i32;
    }
    // `rusage_info_v2`: a 16-byte identifier, then counters of 8 bytes, of
    // which the eighth is the footprint.
    const RUSAGE_INFO_V2: i32 = 2;
    let mut info = [0u64; 32];
    let pid = std::process::id() as i32;
    if unsafe { proc_pid_rusage(pid, RUSAGE_INFO_V2, info.as_mut_ptr()) } != 0 {
        return 0.;
    }
    info[9] as f64 / 1_048_576.
}

/// About `megabytes` of text that reads like code, made of geckon's own.
fn code_text(megabytes: usize) -> String {
    let piece = concat!(include_str!("workspace.rs"), include_str!("editor.rs"));
    let mut text = String::with_capacity(megabytes << 20);
    while text.len() < megabytes << 20 {
        text.push_str(piece);
    }
    text
}

#[test]
#[ignore]
fn measure_a_hundred_megabyte_file() {
    let folder = TempProject::new(&[]);
    let text = code_text(100);
    println!("\nA file of {:.0} MB, {} lines", text.len() as f64 / 1_048_576., text.lines().count());
    for name in ["big.txt", "big.rs"] {
        let path = folder.path(name);
        std::fs::write(&path, &text).unwrap();
        let (before, footprint_before) = (resident_megabytes(), footprint_megabytes());
        let mut buffer = timed(&format!("open {name}"), || Buffer::open(&path).unwrap());
        println!("{:<58} {:>7.0} MB", "  memory taken by it", resident_megabytes() - before);
        println!("{:<58} {:>7.0} MB", "  memory taken by it, as its footprint", footprint_megabytes() - footprint_before);
        timed("  count its lines", || buffer.line_count());
        let middle = buffer.len() / 2;
        let middle = (middle..).find(|at| text.is_char_boundary(*at)).unwrap();
        typical("  type a character in the middle", 50, |_| buffer.replace(middle..middle, "x"));
        typical("  undo one step", 20, |_| {
            buffer.undo();
        });
        timed("  the whole text as one string", || buffer.text().len());
        timed("  find every \"fn \" (up to 10,000)", || crate::search::find_all(&buffer.text(), "fn ", 10_000).len());
        timed("  save", || buffer.save().unwrap());
        drop(buffer);
    }
}

/// Makes `count` files in folders of a hundred, each a few hundred bytes
/// of code, of which one in a thousand says `needle_of_hay`.
fn make_repository(folder: &TempProject, count: usize) {
    for file in 0..count {
        let dir = folder.root.join(format!("module_{:04}", file / 100));
        if file % 100 == 0 {
            std::fs::create_dir_all(&dir).unwrap();
        }
        let rare = if file % 1000 == 0 { "    needle_of_hay();\n" } else { "" };
        let body = format!("//! Part {file} of a large program.\n\npub fn work_{file}(input: usize) -> usize {{\n    let total = input * {file};\n{rare}    total + 1\n}}\n");
        std::fs::write(dir.join(format!("file_{file}.rs")), body).unwrap();
    }
}

#[test]
#[ignore]
fn measure_a_very_large_repository() {
    use std::sync::atomic::AtomicBool;

    const FILES: usize = 100_000;
    let folder = TempProject::new(&[]);
    timed(&format!("make {FILES} files"), || make_repository(&folder, FILES));
    // A file written in the last moments is not kept in memory by a
    // search, so the measurements wait for the last of them to settle.
    std::thread::sleep(crate::search::cache::SETTLE);
    println!("\nA folder of {FILES} files in {} folders", FILES / 100);
    let files = std::sync::Arc::new(timed("list the files, as opening the folder does", || crate::project::walk(&folder.root)));
    assert_eq!(files.len(), FILES);
    typical("list them again, the disk's cache warm", 5, |_| {
        crate::project::walk(&folder.root);
    });
    for query in ["f", "work", "mod12file", "module_0999/file_99999.rs"] {
        typical(&format!("go to file: match {query:?}"), 9, |_| {
            crate::picker::match_files(&files, query);
        });
    }
    // The picker matches as the query is typed, each key starting from what
    // the key before matched.
    for typed in ["mod12file", "module_0999/file_99999.rs"] {
        let mut times = Vec::new();
        for _ in 0..5 {
            let mut previous = crate::picker::FileMatches::find(&files, "", None);
            for end in 1..=typed.len() {
                let start = Instant::now();
                previous = crate::picker::FileMatches::find(&files, &typed[..end], Some(&previous));
                times.push(start.elapsed());
            }
        }
        times.sort();
        let what = format!("go to file: type {typed:?}, per key");
        println!("{what:<58} {:>10}  (median of {}, slowest {})", shown(times[times.len() / 2]), times.len(), shown(times[times.len() - 1]));
    }
    let unsaved = std::collections::HashMap::new();
    for (query, is_regex) in [("needle_of_hay", false), ("input", false), (r"work_\d+7\(", true)] {
        let matcher = crate::search::Matcher::new(query, is_regex).unwrap();
        typical(&format!("find in files: {query:?}"), 3, |_| {
            crate::search::search_files(&folder.root, &files, &unsaved, &matcher, 2_000, &AtomicBool::new(false));
        });
    }
    measure_kept_text(&folder.root, &files, &[("needle_of_hay", false), ("input", false), (r"work_\d+7\(", true)]);

    // Git is asked what changed every time a file is saved or the folder changes.
    let git = |args: &[&str]| assert!(std::process::Command::new("git").arg("-C").arg(&folder.root).args(args).output().unwrap().status.success());
    timed("git: make it a repository and commit everything", || {
        git(&["init", "-q", "-b", "trunk"]);
        git(&["add", "-A"]);
        git(&["-c", "user.name=m", "-c", "user.email=m@example.com", "commit", "-q", "-m", "all"]);
    });
    typical("git: what changed, with nothing changed", 5, |_| {
        crate::git::snapshot(&folder.root);
    });
    folder.write("module_0500/file_50000.rs", "changed\n");
    typical("git: what changed, with one file changed", 5, |_| {
        crate::git::snapshot(&folder.root);
    });
    typical("git: the last 500 commits", 5, |_| {
        crate::git::history(&folder.root, None, 500);
    });
}

/// Find in files with the text of the files kept in memory (see
/// `search::TextCache`): what the text takes, what checking that it is
/// current costs, and the first search, which reads every file, against
/// the next ones, which check each file's stamp, and the next ones while a
/// watcher keeps the text current.
fn measure_kept_text(root: &std::path::Path, files: &std::sync::Arc<Vec<std::path::PathBuf>>, queries: &[(&str, bool)]) {
    use std::sync::atomic::AtomicBool;

    use crate::search::cache::{DEFAULT_CAP_BYTES, SETTLE, TextCache};

    println!("\nFind in files, the text kept in memory");
    let before = resident_megabytes();
    let cache = TextCache::new(DEFAULT_CAP_BYTES, SETTLE);
    timed("read every file into memory, as the background does", || cache.fill(root, files, || false));
    let held = cache.held();
    println!("{:<58} {:>7.1} MB", format!("  kept: {} files, counted as", held.files), held.bytes as f64 / 1_048_576.);
    println!("{:<58} {:>7.1} MB", "  memory taken, as the system counts it", resident_megabytes() - before);
    typical("check every file's stamp, a folder at a time", 7, |_| {
        let mut texts = cache.reader(root, files);
        for index in 0..files.len() {
            texts.text(index);
        }
    });
    typical("  the same, one stat a file (not used; for comparison)", 3, |_| {
        for path in files.iter() {
            std::fs::metadata(root.join(path)).ok();
        }
    });

    let unsaved = std::collections::HashMap::new();
    let search = |cache: &TextCache, matcher: &crate::search::Matcher| {
        crate::search::search_files_in(cache, root, files, &unsaved, matcher, 2_000, &AtomicBool::new(false));
    };
    let matchers: Vec<_> = queries.iter().map(|(query, is_regex)| (query, crate::search::Matcher::new(query, *is_regex).unwrap())).collect();
    for (query, matcher) in &matchers {
        typical(&format!("{query:?}: the first search, nothing kept yet"), 3, |_| {
            search(&TextCache::new(DEFAULT_CAP_BYTES, SETTLE), matcher);
        });
        typical("  searched again, each file's stamp checked", 7, |_| search(&cache, matcher));
    }
    cache.set_watched(root, true);
    search(&cache, &matchers[0].1);
    for (query, matcher) in &matchers {
        typical(&format!("{query:?}: searched again, a watcher keeping it current"), 7, |_| search(&cache, matcher));
    }
}

#[test]
#[ignore]
fn measure_geckon_itself() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let files = std::sync::Arc::new(timed("list geckon's own files", || crate::project::walk(root)));
    println!("\ngeckon's own folder: {} files", files.len());
    measure_kept_text(root, &files, &[("needle_of_hay", false)]);
}

/// Real code rather than made-up files: the folder `GECKON_MEASURE_FOLDER`
/// names, read and never written, the cargo registry's sources for one
/// (tens of thousands of files, some of them large). Skipped when the
/// variable is not set.
#[test]
#[ignore]
fn measure_a_real_folder() {
    let Some(root) = std::env::var_os("GECKON_MEASURE_FOLDER").map(std::path::PathBuf::from) else {
        println!("GECKON_MEASURE_FOLDER names no folder; nothing measured");
        return;
    };
    let files = std::sync::Arc::new(timed("list the files, as opening the folder does", || crate::project::walk(&root)));
    println!("\n{}: {} files", root.display(), files.len());
    typical("list them again, the disk's cache warm", 5, |_| {
        crate::project::walk(&root);
    });
    for query in ["lib", "serde/src/de", "mod.rs"] {
        typical(&format!("go to file: match {query:?}"), 9, |_| {
            crate::picker::match_files(&files, query);
        });
    }
    measure_kept_text(&root, &files, &[("unsafe impl Send for", false), ("deserialize", false), (r"fn \w+_unchecked\(", true)]);
}

/// What the allocator has handed out and not yet been given back, in bytes,
/// over every zone of it.
fn heap_bytes() -> usize {
    #[repr(C)]
    #[derive(Default)]
    struct Statistics {
        blocks_in_use: u32,
        size_in_use: usize,
        max_size_in_use: usize,
        size_allocated: usize,
    }
    unsafe extern "C" {
        fn malloc_zone_statistics(zone: *mut std::ffi::c_void, statistics: *mut Statistics);
    }
    let mut statistics = Statistics::default();
    // SAFETY: a null zone asks for the sum over all zones; the answer is
    // written into a value of the layout `malloc_statistics_t` has.
    unsafe { malloc_zone_statistics(std::ptr::null_mut(), &mut statistics) };
    statistics.size_in_use
}

/// Asks the allocator to give the system back the pages it holds free.
fn give_back() {
    unsafe extern "C" {
        fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
    }
    // SAFETY: a null zone means every zone, and a goal of 0 means all it can.
    unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) };
}

/// The memory taken from one step of opening a folder to the next: what
/// the allocator handed out, what the system counts against the process,
/// and what it would count once the allocator gave back its free pages.
struct MemorySteps {
    heap: usize,
    footprint: f64,
}

impl MemorySteps {
    fn start() -> Self {
        give_back();
        Self { heap: heap_bytes(), footprint: footprint_megabytes() }
    }

    fn step(&mut self, what: &str) {
        let (heap, footprint) = (heap_bytes(), footprint_megabytes());
        give_back();
        let given_back = footprint_megabytes();
        println!(
            "{what:<52} {:>8.1} {:>10.1} {:>10.1}",
            (heap as f64 - self.heap as f64) / 1_048_576.,
            footprint - self.footprint,
            given_back - self.footprint,
        );
        self.heap = heap;
        self.footprint = given_back;
    }
}

/// Processor time this process has used, and how often its threads were
/// woken, so far.
fn processor_and_wakeups() -> (Duration, u64) {
    unsafe extern "C" {
        fn proc_pid_rusage(pid: i32, flavor: i32, buffer: *mut u64) -> i32;
    }
    // SAFETY: `getrusage` fills the value it is given.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
    let time = |time: libc::timeval| Duration::from_micros(time.tv_sec as u64 * 1_000_000 + time.tv_usec as u64);
    // `rusage_info_v2`: after the 16-byte identifier and the two times come
    // the wake-ups from idle and those from interrupts.
    let mut info = [0u64; 32];
    // SAFETY: the buffer is larger than `rusage_info_v2`.
    unsafe { proc_pid_rusage(std::process::id() as i32, 2, info.as_mut_ptr()) };
    (time(usage.ru_utime) + time(usage.ru_stime), info[4] + info[5])
}

/// Where the memory goes with a folder of 100,000 small text files open,
/// the folder `scripts/versus.sh` opens in geckon and in Zed: the list of
/// files, the watcher, and the text kept for find in files, in the order
/// the window comes to them, then what going to a file and searching
/// leave behind. And whether anything wakes up once the text is kept.
#[test]
#[ignore]
fn measure_memory_of_a_large_folder() {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    use crate::search::cache::SETTLE;

    let folder = TempProject::new(&[]);
    for dir in 0..1000 {
        let path = folder.root.join(format!("f{dir}"));
        std::fs::create_dir(&path).unwrap();
        for file in 0..100 {
            std::fs::write(path.join(format!("{file}.txt")), format!("line one of {dir}/{file}\nline two\n")).unwrap();
        }
    }
    std::thread::sleep(SETTLE);
    println!("\nMemory with a folder of 100,000 small files open, in MB");
    println!("{:<52} {:>8} {:>10} {:>10}", "", "heap", "footprint", "given back");
    let mut memory = MemorySteps::start();
    let files = Arc::new(crate::project::walk(&folder.root));
    assert_eq!(files.len(), 100_000);
    memory.step("the list of files");
    let places = crate::workspace::places_to_watch(&folder.root, &files);
    memory.step("the folders looked at without a watcher");
    let (sender, _batches) = futures::channel::mpsc::unbounded();
    let watcher = crate::watcher::Watcher::start(&folder.root, sender).unwrap();
    memory.step("the watcher");
    // As the window does: the background thread reads every file in.
    let cache = crate::search::text_cache();
    crate::search::warm(folder.root.clone(), files.clone());
    let started = Instant::now();
    while cache.held().files < files.len() {
        assert!(started.elapsed() < Duration::from_secs(600), "the text was never all kept");
        std::thread::sleep(Duration::from_millis(50));
    }
    println!("{:<52} {:>8} {:>10}", "  (kept in the background in)", "", shown(started.elapsed()));
    let held = cache.held();
    memory.step(&format!("the text kept ({} files, counted {:.1} MB)", held.files, held.bytes as f64 / 1_048_576.));

    // Nothing is to run once it is all kept: the background thread waits
    // for the next folder without looking.
    std::thread::sleep(Duration::from_millis(500));
    let (time, wakeups) = processor_and_wakeups();
    let idle = Duration::from_secs(5);
    std::thread::sleep(idle);
    let (time_after, wakeups_after) = processor_and_wakeups();
    println!(
        "{:<52} {:>8} {:>10}",
        format!("idle for {} s: processor time, wake-ups", idle.as_secs()),
        shown(time_after - time),
        wakeups_after - wakeups
    );
    memory.step("  (idle)");

    {
        let mut previous = crate::picker::FileMatches::find(&files, "", None);
        let typed = "f12/3.txt";
        for end in 1..=typed.len() {
            previous = crate::picker::FileMatches::find(&files, &typed[..end], Some(&previous));
        }
    }
    memory.step("go to file, typed and closed");
    let unsaved = std::collections::HashMap::new();
    let matcher = crate::search::Matcher::new("needle", false).unwrap();
    crate::search::search_files_in(cache, &folder.root, &files, &unsaved, &matcher, 2_000, &AtomicBool::new(false));
    memory.step("searched, each file's stamp checked");
    cache.set_watched(&folder.root, true);
    for _ in 0..2 {
        crate::search::search_files_in(cache, &folder.root, &files, &unsaved, &matcher, 2_000, &AtomicBool::new(false));
    }
    memory.step("searched, watched");
    cache.set_watched(&folder.root, false);
    cache.forget(std::slice::from_ref(&folder.root));
    drop((places, watcher, files));
    memory.step("all of it let go");
    println!("{:<52} {:>8} {:>10.1}", "footprint of the whole process", "", footprint_megabytes());
}

/// The middle, lowest and highest of `runs` timings of `work`, as shown.
fn spread(runs: usize, mut work: impl FnMut()) -> String {
    let mut times: Vec<Duration> = (0..runs)
        .map(|_| {
            let start = Instant::now();
            work();
            start.elapsed()
        })
        .collect();
    times.sort();
    format!("{} ({}-{})", shown(times[runs / 2]), shown(times[0]), shown(times[runs - 1]))
}

/// What keeping the folder's text costs and saves at one cap: the folder
/// `GECKON_MEASURE_FOLDER`, the cap `GECKON_MEASURE_CAP_MB` (256 if not
/// set). One cap a run, each in a process of its own, since the memory the
/// system counts against a process follows the most it ever took.
#[test]
#[ignore]
fn measure_kept_text_at_a_cap() {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    use crate::search::cache::{SETTLE, TextCache};

    let Some(root) = std::env::var_os("GECKON_MEASURE_FOLDER").map(std::path::PathBuf::from) else {
        println!("GECKON_MEASURE_FOLDER names no folder; nothing measured");
        return;
    };
    let cap: usize = std::env::var("GECKON_MEASURE_CAP_MB").ok().and_then(|cap| cap.parse().ok()).unwrap_or(256);
    let files = Arc::new(crate::project::walk(&root));
    let unsaved = std::collections::HashMap::new();
    let matcher = crate::search::Matcher::new("unsafe impl Send for", false).unwrap();
    give_back();
    let before = footprint_megabytes();
    let cache = TextCache::new(cap << 20, SETTLE);
    let start = Instant::now();
    cache.fill(&root, &files, || false);
    let filled = start.elapsed();
    let held = cache.held();
    let footprint = footprint_megabytes() - before;
    let search = || {
        crate::search::search_files_in(&cache, &root, &files, &unsaved, &matcher, 2_000, &AtomicBool::new(false));
    };
    let stamped = spread(7, search);
    cache.set_watched(&root, true);
    search();
    let watched = spread(7, search);
    let after = footprint_megabytes() - before;
    // The folder listed again, as after any change to it: what the filling
    // then does before it finds there is no more room.
    let refilled = spread(7, || cache.fill(&root, &Arc::new(files.to_vec()), || false));
    println!(
        "cap {cap} MB, {} files: kept {} files, counted {:.1} MB; footprint {footprint:.1} MB once filled, {after:.1} MB after searching; filled in {}; searched again {stamped}; watched {watched}; filled again for a new list {refilled}",
        files.len(),
        held.files,
        held.bytes as f64 / 1_048_576.,
        shown(filled),
    );
}

/// Sets the priority of the calling thread, as macOS knows it.
fn set_priority(class: libc::qos_class_t) {
    // SAFETY: changes only the calling thread's own priority.
    unsafe { libc::pthread_set_qos_class_self_np(class, 0) };
}

/// The value at `fraction` of the way through `times`, which are sorted.
fn at_fraction(times: &[Duration], fraction: f64) -> Duration {
    times.get(((times.len() as f64 - 1.) * fraction).round() as usize).copied().unwrap_or_default()
}

/// What filling the kept text in the background costs the foreground, at
/// several paces and priorities, while it reads 100,000 small files: going
/// to a file (on all cores), searching another folder of 5,000 files from
/// disk, and how late a 1 ms timer fires on a thread of its own; and how
/// long each takes to keep them all. `GECKON_MEASURE_ROUNDS` rounds (5 if
/// not set), each going through every pace once, so that whatever else the
/// machine does falls on all of them alike. Each figure is the median of
/// the rounds' medians, with the lowest and highest of them.
#[test]
#[ignore]
fn measure_what_filling_costs_the_foreground() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use libc::qos_class_t::{QOS_CLASS_BACKGROUND, QOS_CLASS_DEFAULT, QOS_CLASS_USER_INTERACTIVE, QOS_CLASS_UTILITY};

    use crate::search::cache::{DEFAULT_CAP_BYTES, Pace, SETTLE, TextCache};

    let folder = TempProject::new(&[]);
    make_repository(&folder, 100_000);
    let other = TempProject::new(&[]);
    make_repository(&other, 5_000);
    std::thread::sleep(SETTLE);
    let files = Arc::new(crate::project::walk(&folder.root));
    let other_files = Arc::new(crate::project::walk(&other.root));
    let rounds: usize = std::env::var("GECKON_MEASURE_ROUNDS").ok().and_then(|rounds| rounds.parse().ok()).unwrap_or(5);
    // Long enough for a few dozen searches; a filling that takes longer is
    // stopped there, and its time told from how far it got.
    let window = Duration::from_secs(4);
    let pace = |stride, pause_micros| Pace { stride, pause: Duration::from_micros(pause_micros) };
    let paces = [
        ("nothing filling", None, Pace::BACKGROUND),
        ("background, 1 ms rest every 32 files", Some(QOS_CLASS_BACKGROUND), pace(32, 1_000)),
        ("background, no rest", Some(QOS_CLASS_BACKGROUND), pace(32, 0)),
        ("utility, 1 ms rest every 32 files", Some(QOS_CLASS_UTILITY), pace(32, 1_000)),
        ("utility, 1 ms rest every 128 files", Some(QOS_CLASS_UTILITY), pace(128, 1_000)),
        ("utility, 1 ms rest every 256 files", Some(QOS_CLASS_UTILITY), pace(256, 1_000)),
        ("utility, 1 ms rest every 512 files", Some(QOS_CLASS_UTILITY), pace(512, 1_000)),
        ("utility, no rest", Some(QOS_CLASS_UTILITY), pace(32, 0)),
        ("default, no rest", Some(QOS_CLASS_DEFAULT), pace(32, 0)),
    ];
    let matcher = crate::search::Matcher::new("needle_of_hay", false).unwrap();
    let unsaved = std::collections::HashMap::new();
    // The foreground's own thread, as the window's main thread is.
    set_priority(QOS_CLASS_USER_INTERACTIVE);
    // For each pace, each round: go to file, a search, the timer's
    // lateness at the median and at 99%, and the time to keep everything.
    let mut figures: Vec<Vec<[Duration; 5]>> = vec![Vec::new(); paces.len()];
    for _ in 0..rounds {
        for (index, (_, priority, pace)) in paces.iter().enumerate() {
            let cache = TextCache::new(DEFAULT_CAP_BYTES, SETTLE);
            let stop = AtomicBool::new(false);
            let filled = AtomicBool::new(priority.is_none());
            let started = Instant::now();
            let (mut going, mut searching, mut late, fill_time) = std::thread::scope(|scope| {
                let filler = priority.map(|priority| {
                    let (cache, stop, filled, root, files) = (&cache, &stop, &filled, &folder.root, &files);
                    scope.spawn(move || {
                        set_priority(priority);
                        cache.fill_at(root, files, *pace, || stop.load(Ordering::SeqCst));
                        filled.store(true, Ordering::SeqCst);
                        started.elapsed()
                    })
                });
                let timer = scope.spawn(|| {
                    set_priority(QOS_CLASS_USER_INTERACTIVE);
                    let mut late = Vec::new();
                    while !stop.load(Ordering::SeqCst) {
                        let start = Instant::now();
                        std::thread::sleep(Duration::from_millis(1));
                        late.push(start.elapsed().saturating_sub(Duration::from_millis(1)));
                    }
                    late
                });
                let (mut going, mut searching) = (Vec::new(), Vec::new());
                // While the filling runs, and no longer than the window.
                while started.elapsed() < window && (going.is_empty() || !filled.load(Ordering::SeqCst)) {
                    for _ in 0..5 {
                        let start = Instant::now();
                        crate::picker::match_files(&files, "mod12file");
                        going.push(start.elapsed());
                    }
                    let start = Instant::now();
                    let nothing_kept = TextCache::new(0, SETTLE);
                    crate::search::search_files_in(&nothing_kept, &other.root, &other_files, &unsaved, &matcher, 2_000, &AtomicBool::new(false));
                    searching.push(start.elapsed());
                }
                stop.store(true, Ordering::SeqCst);
                let fill_time = filler.map(|filler| filler.join().unwrap());
                (going, searching, timer.join().unwrap(), fill_time)
            });
            going.sort();
            searching.sort();
            late.sort();
            // Kept in the time it ran, and so how long all would take.
            let kept = cache.held().files.max(1);
            let all = fill_time.map_or(Duration::ZERO, |time| time.mul_f64(files.len() as f64 / kept as f64));
            figures[index].push([at_fraction(&going, 0.5), at_fraction(&searching, 0.5), at_fraction(&late, 0.5), at_fraction(&late, 0.99), all]);
        }
    }
    println!("\nWhat filling costs the foreground, 100,000 small files, {rounds} rounds");
    println!("{:<40} {:>22} {:>22} {:>22} {:>22} {:>22}", "", "go to file", "search 5,000 files", "1 ms timer: late", "late, 99%", "keeping all takes");
    for (index, (name, _, _)) in paces.iter().enumerate() {
        let mut line = format!("{name:<40}");
        for figure in 0..5 {
            let mut times: Vec<Duration> = figures[index].iter().map(|round| round[figure]).collect();
            times.sort();
            line += &format!(" {:>22}", format!("{} ({}-{})", shown(times[rounds / 2]), shown(times[0]), shown(times[rounds - 1])));
        }
        println!("{line}");
    }
}
