//! The text of the open folder's files, kept in memory once read, so that
//! searching the folder again scans memory instead of opening every file.
//!
//! Opening a file is what a search of a large folder spends its time on:
//! about 20 µs a file on macOS, where matching its text takes well under
//! one, and more threads do not make the opening faster. Searches fill the
//! cache as they read, and so does a thread of background priority after a
//! folder is listed (`warm`).
//!
//! A kept text is used only while its file is as it was when it was read:
//! its size, both of its times and its inode must be what the disk says
//! now. The disk is asked a folder at a time, with one `getattrlistbulk`
//! call for all of a folder's files, which costs about a third of a `stat`
//! a file and spreads over a few threads, since no file is opened. While a
//! watcher keeps the cache current (`set_watched`), even that is skipped.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, Metadata};
use std::io::Read;
use std::ops::Range;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::MAX_SEARCHED_BYTES;

/// How much text is kept at most. A folder of 100,000 source files holds
/// about 15 MB of it, so this is room for very large projects; past it,
/// what is already kept stays and the rest is read from disk each time.
pub const DEFAULT_CAP_BYTES: usize = 256 * 1024 * 1024;
/// What keeping a file costs besides its text and its path: the map's
/// slot, the stamp and the allocations' own bookkeeping.
const ENTRY_OVERHEAD: usize = 96;
/// A file written more recently than this is not kept. Some file systems
/// keep times to the second, so a file written twice within one second,
/// at the same size, would look unchanged to a stamp taken between the two
/// writes. Git guards against the same with its "racily clean" entries.
pub(crate) const SETTLE: Duration = Duration::from_secs(2);
/// The files whose stamps are asked for at once start at this many, and
/// each batch is this many times the one before, until one takes all the
/// rest: a search that stops early asks for few, and a long one asks for
/// most at once, which spreads best over the threads (100,000 files: 113
/// ms in batches of at most 8,192, 55-65 ms this way).
const FIRST_BATCH: usize = 256;
const BATCH_GROWTH: usize = 4;
const LAST_BATCH: usize = 16_384;
/// A folder is listed whole once this many of its files are wanted at
/// once; for fewer, each is asked about alone.
const LIST_AT: usize = 4;
/// Threads that ask the disk for stamps. Four measured fastest on a
/// 12-core Mac (100,000 files in 1,000 folders: 95 ms on one, 37 ms on
/// four, 43 ms on eight).
const STAMP_THREADS: usize = 4;
/// The background thread waits this long after a folder is listed, so
/// that it does not compete with opening the window.
const WARM_DELAY: Duration = Duration::from_secs(1);
/// ...and rests this long after every few files it reads.
const WARM_PAUSE: Duration = Duration::from_millis(1);
const WARM_STRIDE: usize = 32;
/// The text of a folder that has not been searched or opened for this long
/// is let go when another one is opened.
const FOLDER_KEPT_FOR: Duration = Duration::from_secs(10 * 60);

/// What identifies one state of a file: if any of it differs, the file may
/// have been written. The change time cannot be set by programs, so a file
/// whose modification time was put back is still seen to have changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Stamp {
    len: u64,
    modified: (i64, i64),
    changed: (i64, i64),
    inode: u64,
}

impl Stamp {
    fn of(metadata: &Metadata) -> Self {
        Self {
            len: metadata.len(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
            inode: metadata.ino(),
        }
    }

    /// Whether the file was last touched long enough ago that a stamp of
    /// it tells one content from another.
    fn settled(&self, settle: Duration) -> bool {
        if settle.is_zero() {
            return true;
        }
        let at = |(seconds, nanos): (i64, i64)| {
            let since_epoch = Duration::new(seconds.max(0) as u64, nanos.clamp(0, 999_999_999) as u32);
            UNIX_EPOCH + since_epoch
        };
        let newest = at(self.modified).max(at(self.changed));
        SystemTime::now().duration_since(newest).is_ok_and(|age| age >= settle)
    }
}

/// A file as it was read: its stamp, and its text if it is searched at all
/// (not if it is too large, binary or not UTF-8).
#[derive(Clone)]
struct Kept {
    stamp: Stamp,
    text: Option<Arc<String>>,
    /// The round of watching in which the file was last read or found
    /// unchanged; 0 if none was under way.
    round: u64,
}

impl Kept {
    fn cost(&self, path: &Path) -> usize {
        ENTRY_OVERHEAD + path.as_os_str().len() + self.text.as_ref().map_or(0, |text| text.capacity())
    }
}

/// The files kept of one open folder, by path relative to it.
struct Folder {
    files: HashMap<PathBuf, Kept>,
    bytes: usize,
    used: Instant,
}

impl Folder {
    fn new() -> Self {
        Self {
            files: HashMap::new(),
            bytes: 0,
            used: Instant::now(),
        }
    }

    fn remove(&mut self, path: &Path) {
        if let Some(kept) = self.files.remove(path) {
            self.bytes -= kept.cost(path);
        }
    }
}

#[derive(Default)]
struct State {
    folders: HashMap<PathBuf, Folder>,
}

impl State {
    fn bytes(&self) -> usize {
        self.folders.values().map(|folder| folder.bytes).sum()
    }
}

/// How much a cache holds.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[cfg_attr(not(test), expect(dead_code, reason = "only measured, so far"))]
pub struct Held {
    /// Files known, with their text or as not searched.
    pub files: usize,
    /// What they cost, text and bookkeeping.
    pub bytes: usize,
}

pub struct TextCache {
    cap: usize,
    settle: Duration,
    state: Mutex<State>,
    /// Goes up whenever files are forgotten. A text read while it went up
    /// may be older than what the watcher said, so it is not kept.
    forgotten: AtomicU64,
    /// The round of watching under way for each folder a watcher keeps
    /// current. A text of that folder found or read in its round needs no
    /// stamp; a folder not here is not watched, and every text is checked.
    /// Kept by folder, since two windows may have two folders open and only
    /// one of them watched.
    watched: Mutex<HashMap<PathBuf, u64>>,
    rounds: AtomicU64,
    /// How many searches are reading files; the background thread waits
    /// for them rather than read the same files at the same time.
    searching: AtomicUsize,
}

/// The cache every search of the editor shares.
pub fn shared() -> &'static TextCache {
    static SHARED: LazyLock<TextCache> = LazyLock::new(|| TextCache::new(DEFAULT_CAP_BYTES, SETTLE));
    &SHARED
}

impl TextCache {
    /// A cache that keeps at most `cap` bytes, and no file written less
    /// than `settle` ago.
    pub fn new(cap: usize, settle: Duration) -> Self {
        Self {
            cap,
            settle,
            state: Mutex::default(),
            forgotten: AtomicU64::new(0),
            watched: Mutex::default(),
            rounds: AtomicU64::new(0),
            searching: AtomicUsize::new(0),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // A panic elsewhere leaves the maps whole: each change to them is
        // made under the lock in one go.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[cfg_attr(not(test), expect(dead_code, reason = "only measured, so far"))]
    pub fn held(&self) -> Held {
        let state = self.state();
        Held {
            files: state.folders.values().map(|folder| folder.files.len()).sum(),
            bytes: state.bytes(),
        }
    }

    /// Lets go of what is kept of each of `paths`, absolute, and of
    /// everything under each of them. A watcher calls this for whatever it
    /// is told was made, removed or renamed. Something may be kept under a
    /// path that is kept as a file too: a file made a folder before the
    /// folder was watched leaves what was kept of the file behind.
    pub fn forget(&self, paths: &[PathBuf]) {
        self.let_go(paths, true);
    }

    /// Lets go of what is kept of each of `files`, absolute, which were
    /// written to in place: they are files, and were before, so nothing
    /// kept under them can be in use. Cheaper than `forget`, which looks
    /// through everything kept for what is under each path.
    pub fn forget_written(&self, files: &[PathBuf]) {
        self.let_go(files, false);
    }

    fn let_go(&self, paths: &[PathBuf], with_inside: bool) {
        let mut state = self.state();
        self.forgotten.fetch_add(1, Ordering::SeqCst);
        for (root, folder) in &mut state.folders {
            let mut under = HashSet::new();
            for path in paths {
                let Ok(relative) = path.strip_prefix(root) else {
                    continue;
                };
                let kept = folder.files.contains_key(relative);
                if kept {
                    folder.remove(relative);
                }
                if with_inside || !kept {
                    under.insert(relative);
                }
            }
            if !under.is_empty() {
                // Each kept path's folders are looked up, rather than each
                // path compared with each of `under`: a checkout tells of
                // a thousand paths at once.
                let gone: Vec<PathBuf> = folder
                    .files
                    .keys()
                    .filter(|path| path.ancestors().skip(1).any(|folder| under.contains(folder)))
                    .cloned()
                    .collect();
                for path in gone {
                    folder.remove(&path);
                }
            }
        }
    }

    /// Has every text kept of `root` checked against the disk once more
    /// before it is used, as when the folder was first watched, if it is
    /// watched: the watcher may not have told of every change before now,
    /// as when what is ignored, which it does not tell of, changed.
    pub fn check_again(&self, root: &Path) {
        let mut rounds = self.watched.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(round) = rounds.get_mut(root) {
            *round = self.rounds.fetch_add(1, Ordering::SeqCst) + 1;
        }
    }

    /// Says whether a watcher keeps what is kept of `root` current: calls
    /// `forget` for every change, soon enough that no search could see the
    /// file first. While one does, kept texts are used without asking the
    /// disk. Turn it on once the watcher is running: what was kept before
    /// that is still checked once, as a change made before the watcher
    /// started was never reported.
    pub fn set_watched(&self, root: &Path, watched: bool) {
        let mut rounds = self.watched.lock().unwrap_or_else(PoisonError::into_inner);
        if watched {
            rounds.insert(root.to_path_buf(), self.rounds.fetch_add(1, Ordering::SeqCst) + 1);
        } else {
            rounds.remove(root);
        }
    }

    /// Whether a watcher keeps what is kept of `root` current.
    #[cfg(test)]
    pub fn is_watched(&self, root: &Path) -> bool {
        self.round(root) != 0
    }

    /// The round of watching under way for `root`, or 0 if it is not watched.
    fn round(&self, root: &Path) -> u64 {
        self.watched.lock().unwrap_or_else(PoisonError::into_inner).get(root).copied().unwrap_or(0)
    }

    /// Reads the files of one search, in their order. See `Reader`.
    pub(crate) fn reader<'a>(&'a self, root: &'a Path, files: &'a [PathBuf]) -> Reader<'a> {
        self.searching.fetch_add(1, Ordering::SeqCst);
        Reader {
            cache: self,
            root,
            files,
            batch: 0..0,
            batch_size: FIRST_BATCH,
            ready: Vec::new(),
            listed: HashMap::new(),
        }
    }

    /// Reads `path`, under `root`, from disk, and keeps what was read if
    /// there is room. `None` if the file is not searched.
    fn read(&self, root: &Path, path: &Path) -> Option<Arc<String>> {
        let forgotten = self.forgotten.load(Ordering::SeqCst);
        let round = self.round(root);
        match read_file(&root.join(path)) {
            Some((stamp, text)) if stamp.settled(self.settle) => {
                let text = text.map(Arc::new);
                self.keep(root, path, Kept { stamp, text: text.clone(), round }, forgotten);
                text
            }
            read => {
                // Gone, unreadable or written a moment ago: whatever was
                // kept of it is of no use.
                if let Some(folder) = self.state().folders.get_mut(root) {
                    folder.remove(path);
                }
                read.and_then(|(_, text)| text).map(Arc::new)
            }
        }
    }

    /// Keeps `kept` for `path`, unless files were forgotten since it was
    /// read or there is no room. Says whether there was room.
    fn keep(&self, root: &Path, path: &Path, kept: Kept, forgotten: u64) -> bool {
        let mut state = self.state();
        if self.forgotten.load(Ordering::SeqCst) != forgotten {
            return true;
        }
        let total = state.bytes();
        if !state.folders.contains_key(root) {
            state.folders.insert(root.to_path_buf(), Folder::new());
        }
        let Some(folder) = state.folders.get_mut(root) else {
            return true;
        };
        let before = folder.files.get(path).map_or(0, |old| old.cost(path));
        let cost = kept.cost(path);
        if total - before + cost > self.cap {
            // What was kept of the file is out of date, and the new text
            // does not fit: neither stays.
            folder.remove(path);
            return false;
        }
        folder.bytes = folder.bytes - before + cost;
        folder.files.insert(path.to_path_buf(), kept);
        true
    }

    /// Reads into the cache the files of `files`, under `root`, that it
    /// does not hold yet, until `stop` says to or there is no more room.
    /// Gives way to searches, and rests now and then: this is the work done
    /// in the background after a folder is listed.
    pub(crate) fn fill(&self, root: &Path, files: &[PathBuf], stop: impl Fn() -> bool) {
        {
            // Another folder's text goes once it has not been used for a
            // while, to make room for this one's.
            let mut state = self.state();
            state
                .folders
                .retain(|folder_root, folder| folder_root == root || folder.used.elapsed() < FOLDER_KEPT_FOR);
            state.folders.entry(root.to_path_buf()).or_insert_with(Folder::new).used = Instant::now();
        }
        for stride in files.chunks(WARM_STRIDE) {
            while self.searching.load(Ordering::SeqCst) > 0 {
                if stop() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            if stop() {
                return;
            }
            let missing: Vec<&PathBuf> = {
                let state = self.state();
                let held = state.folders.get(root).map(|folder| &folder.files);
                stride.iter().filter(|path| !held.is_some_and(|held| held.contains_key(*path))).collect()
            };
            for path in missing {
                let forgotten = self.forgotten.load(Ordering::SeqCst);
                let round = self.round(root);
                let Some((stamp, text)) = read_file(&root.join(path)) else {
                    continue;
                };
                if stamp.settled(self.settle) && !self.keep(root, path, Kept { stamp, text: text.map(Arc::new), round }, forgotten) {
                    return;
                }
            }
            std::thread::sleep(WARM_PAUSE);
        }
    }
}

/// Reads a file's stamp and, unless it is too large, binary or not UTF-8,
/// its text. `None` if it cannot be opened or read.
fn read_file(path: &Path) -> Option<(Stamp, Option<String>)> {
    let mut file = File::open(path).ok()?;
    // The stamp comes from the open file, before reading: a write during
    // the read leaves a later stamp on disk, so the text is read again.
    let metadata = file.metadata().ok()?;
    let stamp = Stamp::of(&metadata);
    if metadata.len() > MAX_SEARCHED_BYTES {
        return Some((stamp, None));
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize + 1);
    file.read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_SEARCHED_BYTES || bytes.contains(&0) {
        return Some((stamp, None));
    }
    Some((stamp, String::from_utf8(bytes).ok()))
}

/// What a search can take from the cache for one file.
enum Ready {
    /// The kept text, still what is on disk.
    Text(Arc<String>),
    /// The file is still one that is not searched.
    Skip,
    /// Nothing kept, or what is kept is out of date.
    Read,
}

/// Hands one search the text of its files, one at a time and in order:
/// kept text where it is still current, read from disk (and kept) where it
/// is not. Files are checked in batches ahead of the one asked for.
pub(crate) struct Reader<'a> {
    cache: &'a TextCache,
    root: &'a Path,
    files: &'a [PathBuf],
    batch: Range<usize>,
    batch_size: usize,
    ready: Vec<Ready>,
    /// The stamps of the folders listed so far in this search, by folder
    /// relative to `root`; `None` where listing failed and files are asked
    /// about one by one.
    listed: HashMap<PathBuf, Option<Listing>>,
}

impl Drop for Reader<'_> {
    fn drop(&mut self) {
        self.cache.searching.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Reader<'_> {
    /// The text of `files[index]`, or `None` if it is not searched (too
    /// large, binary, not UTF-8 or not there).
    pub fn text(&mut self, index: usize) -> Option<Arc<String>> {
        if !self.batch.contains(&index) {
            self.check(index);
        }
        match std::mem::replace(&mut self.ready[index - self.batch.start], Ready::Read) {
            Ready::Text(text) => Some(text),
            Ready::Skip => None,
            Ready::Read => self.cache.read(self.root, &self.files[index]),
        }
    }

    /// Finds out which of the next batch of files, from `start`, are kept
    /// and unchanged.
    fn check(&mut self, start: usize) {
        let end = start.saturating_add(self.batch_size).min(self.files.len());
        self.batch_size = match self.batch_size {
            LAST_BATCH.. => usize::MAX,
            size => size * BATCH_GROWTH,
        };
        self.batch = start..end;
        let paths = &self.files[start..end];
        let round = self.cache.round(self.root);
        let kept: Vec<Option<Kept>> = {
            let mut state = self.cache.state();
            match state.folders.get_mut(self.root) {
                Some(folder) => {
                    folder.used = Instant::now();
                    paths.iter().map(|path| folder.files.get(path).cloned()).collect()
                }
                None => vec![None; paths.len()],
            }
        };
        // What a watcher has vouched for needs no stamp; the rest does.
        let unsure: Vec<usize> = (0..paths.len())
            .filter(|at| kept[*at].as_ref().is_some_and(|kept| round == 0 || kept.round != round))
            .collect();
        let stamps = self.stamps(&unsure);
        let mut confirmed = Vec::new();
        let mut unsure = unsure.iter().zip(stamps).peekable();
        self.ready = kept
            .into_iter()
            .enumerate()
            .map(|(at, kept)| {
                let Some(kept) = kept else {
                    return Ready::Read;
                };
                if unsure.peek().is_some_and(|(unsure_at, _)| **unsure_at == at) {
                    let (_, stamp) = unsure.next().unwrap();
                    if stamp != Some(kept.stamp) {
                        return Ready::Read;
                    }
                    if round != 0 {
                        confirmed.push((at, kept.stamp));
                    }
                }
                match kept.text {
                    Some(text) => Ready::Text(text),
                    None => Ready::Skip,
                }
            })
            .collect();
        if !confirmed.is_empty() {
            // Found unchanged while watched: from now on the watcher
            // answers for them.
            let mut state = self.cache.state();
            if let Some(folder) = state.folders.get_mut(self.root) {
                for (at, stamp) in confirmed {
                    if let Some(kept) = folder.files.get_mut(&paths[at]).filter(|kept| kept.stamp == stamp) {
                        kept.round = round;
                    }
                }
            }
        }
    }

    /// The stamps on disk now of the batch's files at `unsure`, in order;
    /// `None` for one that is not a file there.
    fn stamps(&mut self, unsure: &[usize]) -> Vec<Option<Stamp>> {
        let (start, files, root) = (self.batch.start, self.files, self.root);
        let folder_of = |at: usize| files[start + at].parent().unwrap_or(Path::new(""));
        // The list is sorted, so a folder's files mostly come one after
        // another: they are taken a run at a time, which saves looking the
        // folder up for each file.
        let mut runs: Vec<(&Path, Range<usize>)> = Vec::new();
        for (index, at) in unsure.iter().enumerate() {
            let folder = folder_of(*at);
            match runs.last_mut() {
                Some((last, run)) if *last == folder => run.end = index + 1,
                _ => runs.push((folder, index..index + 1)),
            }
        }
        // The folders to list: those with enough of the files in them that
        // have not been listed in this search yet.
        let mut wanted: HashMap<&Path, usize> = HashMap::new();
        for (folder, run) in &runs {
            *wanted.entry(folder).or_default() += run.len();
        }
        let to_list: Vec<&Path> = wanted
            .into_iter()
            .filter(|(folder, count)| *count >= LIST_AT && !self.listed.contains_key(*folder))
            .map(|(folder, _)| folder)
            .collect();
        for (folder, listing) in on_threads(to_list, |folder| list_stamps(&root.join(folder))) {
            self.listed.insert(folder.to_path_buf(), listing);
        }
        // Each file from its folder's listing; `None` for those that are
        // not in one, which are asked about alone.
        let mut stamps: Vec<Option<Option<Stamp>>> = vec![None; unsure.len()];
        for (folder, run) in runs {
            let Some(Some(listing)) = self.listed.get(folder) else {
                continue;
            };
            for index in run {
                let name = files[start + unsure[index]].file_name().unwrap_or_default();
                stamps[index] = listing.get(name).map(Some);
            }
        }
        let lone: Vec<usize> = (0..unsure.len()).filter(|at| stamps[*at].is_none()).collect();
        let asked = on_threads(lone, |at| {
            let metadata = fs::metadata(root.join(&files[start + unsure[at]])).ok();
            metadata.filter(Metadata::is_file).map(|metadata| Stamp::of(&metadata))
        });
        for (at, stamp) in asked {
            stamps[at] = Some(stamp);
        }
        stamps.into_iter().map(Option::flatten).collect()
    }
}

/// The stamps of a folder's regular files, in the order of their names.
/// One buffer holds the names, so that listing a folder makes two
/// allocations rather than one a file.
#[derive(Default)]
struct Listing {
    names: Vec<u8>,
    files: Vec<(u32, u32, Stamp)>,
}

impl Listing {
    fn add(&mut self, name: &[u8], stamp: Stamp) {
        let start = self.names.len() as u32;
        self.names.extend_from_slice(name);
        self.files.push((start, self.names.len() as u32, stamp));
    }

    fn sort(&mut self) {
        let names = &self.names;
        self.files.sort_unstable_by(|a, b| names[a.0 as usize..a.1 as usize].cmp(&names[b.0 as usize..b.1 as usize]));
    }

    fn get(&self, name: &std::ffi::OsStr) -> Option<Stamp> {
        use std::os::unix::ffi::OsStrExt;
        let name = name.as_bytes();
        let at = self
            .files
            .binary_search_by(|file| self.names[file.0 as usize..file.1 as usize].cmp(name))
            .ok()?;
        Some(self.files[at].2)
    }
}

/// Does `work` for each of `items`, on a few threads if there are enough
/// items to be worth it. Pairs each item with its result, in no order.
fn on_threads<T: Clone + Send + Sync, R: Send>(items: Vec<T>, work: impl Fn(T) -> R + Sync) -> Vec<(T, R)> {
    if items.len() < 2 * STAMP_THREADS {
        return items.into_iter().map(|item| (item.clone(), work(item))).collect();
    }
    let work = &work;
    std::thread::scope(|scope| {
        let workers: Vec<_> = items
            .chunks(items.len().div_ceil(STAMP_THREADS))
            .map(|share| scope.spawn(move || share.iter().map(|item| (item.clone(), work(item.clone()))).collect::<Vec<_>>()))
            .collect();
        workers.into_iter().flat_map(|worker| worker.join().unwrap_or_default()).collect()
    })
}

/// The stamps of the regular files in `folder`, by name, from one call to
/// the system for many files at a time. `None` if the folder cannot be
/// listed that way. Links are left out: they are asked about one by one,
/// so that it is the file they lead to that is stamped.
#[cfg(target_os = "macos")]
fn list_stamps(folder: &Path) -> Option<Listing> {
    use std::cell::RefCell;
    use std::os::fd::AsRawFd;

    thread_local! {
        /// Where the kernel writes its answer: one per thread, as clearing
        /// a new one for every folder costs more than the asking.
        static ANSWER: RefCell<Vec<u8>> = RefCell::new(vec![0; 32 * 1024]);
    }

    /// `VREG` of `sys/vnode.h`: a regular file.
    const REGULAR_FILE: u32 = 1;
    /// Of `sys/attr.h`; not in the `libc` crate.
    const ATTR_CMN_ERROR: u32 = 0x2000_0000;

    fn at<T: Copy>(bytes: &[u8], offset: usize) -> Option<T> {
        let field = bytes.get(offset..offset + size_of::<T>())?;
        // The kernel packs fields four bytes apart, whatever their own
        // alignment, so they are read unaligned.
        Some(unsafe { field.as_ptr().cast::<T>().read_unaligned() })
    }

    /// One entry of the answer: its name and stamp, if it is a regular
    /// file whose attributes all came back.
    fn entry(bytes: &[u8]) -> Option<(&[u8], Stamp)> {
        let returned: libc::attribute_set_t = at(bytes, 4)?;
        let mut offset = 4 + size_of::<libc::attribute_set_t>();
        // The fields come in the order of their bits, but an error, when
        // asked for, comes first.
        if returned.commonattr & ATTR_CMN_ERROR != 0 {
            let error: u32 = at(bytes, offset)?;
            if error != 0 {
                return None;
            }
            offset += 4;
        }
        let wanted = libc::ATTR_CMN_NAME | libc::ATTR_CMN_OBJTYPE | libc::ATTR_CMN_MODTIME | libc::ATTR_CMN_CHGTIME | libc::ATTR_CMN_FILEID;
        if returned.commonattr & wanted != wanted || returned.fileattr & libc::ATTR_FILE_DATALENGTH == 0 {
            return None;
        }
        let name: libc::attrreference_t = at(bytes, offset)?;
        let name_start = usize::try_from(offset as i64 + i64::from(name.attr_dataoffset)).ok()?;
        // The length counts the closing NUL.
        let name = bytes.get(name_start..name_start + (name.attr_length as usize).checked_sub(1)?)?;
        offset += size_of::<libc::attrreference_t>();
        let kind: u32 = at(bytes, offset)?;
        if kind != REGULAR_FILE {
            return None;
        }
        offset += 4;
        let modified: libc::timespec = at(bytes, offset)?;
        offset += size_of::<libc::timespec>();
        let changed: libc::timespec = at(bytes, offset)?;
        offset += size_of::<libc::timespec>();
        let inode: u64 = at(bytes, offset)?;
        offset += 8;
        let len: libc::off_t = at(bytes, offset)?;
        let stamp = Stamp {
            len: u64::try_from(len).ok()?,
            modified: (modified.tv_sec, modified.tv_nsec),
            changed: (changed.tv_sec, changed.tv_nsec),
            inode,
        };
        Some((name, stamp))
    }

    let directory = File::open(folder).ok()?;
    let mut asked = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: libc::ATTR_CMN_RETURNED_ATTRS
            | ATTR_CMN_ERROR
            | libc::ATTR_CMN_NAME
            | libc::ATTR_CMN_OBJTYPE
            | libc::ATTR_CMN_MODTIME
            | libc::ATTR_CMN_CHGTIME
            | libc::ATTR_CMN_FILEID,
        volattr: 0,
        dirattr: 0,
        fileattr: libc::ATTR_FILE_DATALENGTH,
        forkattr: 0,
    };
    ANSWER.with_borrow_mut(|answer| {
        let mut listing = Listing::default();
        loop {
            // SAFETY: the request and the buffer are alive for the call,
            // and the buffer's length is what the kernel is told it may fill.
            let count = unsafe {
                libc::getattrlistbulk(
                    directory.as_raw_fd(),
                    (&raw mut asked).cast(),
                    answer.as_mut_ptr().cast(),
                    answer.len(),
                    0,
                )
            };
            if count < 0 {
                return None;
            }
            if count == 0 {
                listing.sort();
                return Some(listing);
            }
            let mut offset = 0;
            for _ in 0..count {
                let length: u32 = at(answer, offset)?;
                let bytes = answer.get(offset..offset + length as usize)?;
                if let Some((name, stamp)) = entry(bytes) {
                    listing.add(name, stamp);
                }
                offset += length as usize;
            }
        }
    })
}

/// Elsewhere each file is asked about on its own.
#[cfg(not(target_os = "macos"))]
fn list_stamps(_folder: &Path) -> Option<Listing> {
    None
}

/// The one background thread that fills the shared cache, and the folder
/// it is to fill next.
struct Warmer {
    job: Mutex<Option<(PathBuf, Arc<Vec<PathBuf>>)>>,
    wake: Condvar,
    /// Goes up with every new job, so that the one under way stops.
    jobs: AtomicU64,
}

/// Fills the shared cache with the text of `files`, under `root`, on a
/// thread of background priority, starting a moment from now. A newer call
/// takes the place of this one. Files already kept are not read again, so
/// calling this whenever the folder is listed costs little.
pub fn warm(root: PathBuf, files: Arc<Vec<PathBuf>>) {
    static WARMER: LazyLock<&'static Warmer> = LazyLock::new(|| {
        let warmer: &'static Warmer = Box::leak(Box::new(Warmer {
            job: Mutex::new(None),
            wake: Condvar::new(),
            jobs: AtomicU64::new(0),
        }));
        std::thread::Builder::new()
            .name("search-warmer".into())
            .spawn(move || warmer.run())
            .ok();
        warmer
    });
    let warmer = *WARMER;
    let mut job = warmer.job.lock().unwrap_or_else(PoisonError::into_inner);
    // Counted under the lock, so that the thread, which takes a job and
    // its number under the same lock, never runs a job under an old number.
    warmer.jobs.fetch_add(1, Ordering::SeqCst);
    *job = Some((root, files));
    drop(job);
    warmer.wake.notify_one();
}

impl Warmer {
    fn run(&self) {
        #[cfg(target_os = "macos")]
        // SAFETY: changes only the calling thread's own priority. Background
        // priority also slows its reading of the disk to give way to others.
        unsafe {
            libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_BACKGROUND, 0);
        }
        loop {
            let (root, files, this_job) = {
                let mut job = self.job.lock().unwrap_or_else(PoisonError::into_inner);
                loop {
                    if let Some((root, files)) = job.take() {
                        break (root, files, self.jobs.load(Ordering::SeqCst));
                    }
                    job = self.wake.wait(job).unwrap_or_else(PoisonError::into_inner);
                }
            };
            std::thread::sleep(WARM_DELAY);
            shared().fill(&root, &files, || self.jobs.load(Ordering::SeqCst) != this_job);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::testing::TempProject;

    /// The stamp a file has on disk now, asked for on its own.
    fn stamp_of(path: &Path) -> Stamp {
        Stamp::of(&fs::metadata(path).unwrap())
    }

    #[test]
    fn a_folder_listed_at_once_gives_the_stamps_each_file_has() {
        let folder = TempProject::new(&[("a.rs", "fn a() {}\n"), ("b.txt", "bee"), ("sub/c.rs", "c"), ("empty", "")]);
        std::os::unix::fs::symlink(folder.path("a.rs"), folder.path("link.rs")).unwrap();
        let listed = list_stamps(&folder.root);
        // Not every system can list a folder's stamps at once.
        assert_eq!(listed.is_some(), cfg!(target_os = "macos"));
        let Some(listed) = listed else {
            return;
        };
        let names: Vec<_> = listed.files.iter().map(|file| String::from_utf8_lossy(&listed.names[file.0 as usize..file.1 as usize]).into_owned()).collect();
        // Folders and links are left out.
        assert_eq!(names, ["a.rs", "b.txt", "empty"]);
        for name in names {
            assert_eq!(listed.get(std::ffi::OsStr::new(&name)), Some(stamp_of(&folder.path(&name))), "{name}");
        }
        assert_eq!(listed.get(std::ffi::OsStr::new("sub")), None);
    }

    #[test]
    fn a_text_is_kept_until_its_file_changes() {
        let folder = TempProject::new(&[("a.rs", "one"), ("b.rs", "two")]);
        let files = vec![PathBuf::from("a.rs"), PathBuf::from("b.rs")];
        let cache = TextCache::new(DEFAULT_CAP_BYTES, Duration::ZERO);
        let texts = |cache: &TextCache| -> Vec<Option<String>> {
            let mut reader = cache.reader(&folder.root, &files);
            (0..files.len()).map(|at| reader.text(at).map(|text| text.to_string())).collect()
        };
        assert_eq!(texts(&cache), [Some("one".into()), Some("two".into())]);
        assert_eq!(cache.held().files, 2);

        // The same text comes from memory: the very same allocation.
        let first = cache.reader(&folder.root, &files).text(0).unwrap();
        let again = cache.reader(&folder.root, &files).text(0).unwrap();
        assert!(Arc::ptr_eq(&first, &again));

        // Changed on disk to the same length, and changed back in time:
        // the change time still gives it away.
        let modified = fs::metadata(folder.path("a.rs")).unwrap().modified().unwrap();
        folder.write("a.rs", "eno");
        File::options().write(true).open(folder.path("a.rs")).unwrap().set_modified(modified).unwrap();
        assert_eq!(texts(&cache)[0].as_deref(), Some("eno"));
    }

    #[test]
    fn a_file_written_a_moment_ago_is_read_but_not_kept() {
        let folder = TempProject::new(&[("a.rs", "fresh")]);
        let files = vec![PathBuf::from("a.rs")];
        let cache = TextCache::new(DEFAULT_CAP_BYTES, SETTLE);
        assert_eq!(cache.reader(&folder.root, &files).text(0).as_deref().map(String::as_str), Some("fresh"));
        assert_eq!(cache.held(), Held::default());
    }

    #[test]
    fn no_more_than_the_cap_is_kept() {
        let names: Vec<String> = (0..40).map(|file| format!("file_{file:02}.txt")).collect();
        let contents: Vec<(&str, &str)> = names.iter().map(|name| (name.as_str(), "a hundred bytes or so of text ................................................................. ")).collect();
        let folder = TempProject::new(&contents);
        let files: Vec<PathBuf> = names.iter().map(PathBuf::from).collect();
        let cap = 2_000;
        let cache = TextCache::new(cap, Duration::ZERO);
        let mut reader = cache.reader(&folder.root, &files);
        // Every file is still read, kept or not.
        assert!((0..files.len()).all(|at| reader.text(at).is_some()));
        drop(reader);
        let held = cache.held();
        assert!(held.bytes <= cap, "{held:?}");
        assert!(held.files > 0 && held.files < files.len(), "{held:?}");

        // Filling stops when it is full, and keeps no more than the cap.
        let cache = TextCache::new(cap, Duration::ZERO);
        cache.fill(&folder.root, &files, || false);
        assert_eq!(cache.held(), held);
    }

    #[test]
    fn forgetting_lets_go_of_files_and_of_folders() {
        let folder = TempProject::new(&[("a.rs", "a"), ("src/b.rs", "b"), ("src/deep/c.rs", "c"), ("srcs.rs", "d")]);
        let files: Vec<PathBuf> = ["a.rs", "src/b.rs", "src/deep/c.rs", "srcs.rs"].iter().map(PathBuf::from).collect();
        let cache = TextCache::new(DEFAULT_CAP_BYTES, Duration::ZERO);
        cache.fill(&folder.root, &files, || false);
        assert_eq!(cache.held().files, 4);
        cache.forget(&[folder.path("a.rs")]);
        assert_eq!(cache.held().files, 3);
        // A folder takes what is inside it, and nothing that only starts
        // with its name.
        cache.forget(&[folder.path("src")]);
        assert_eq!(cache.held().files, 1);
        // The folder itself takes everything, as when a watcher lost track.
        cache.forget(std::slice::from_ref(&folder.root));
        assert_eq!(cache.held(), Held::default());
    }

    #[test]
    fn under_a_watcher_kept_text_is_used_without_asking_the_disk() {
        let folder = TempProject::new(&[("a.rs", "one")]);
        let files = vec![PathBuf::from("a.rs")];
        let cache = TextCache::new(DEFAULT_CAP_BYTES, Duration::ZERO);
        let text = |cache: &TextCache| cache.reader(&folder.root, &files).text(0).map(|text| text.to_string());
        assert_eq!(text(&cache).as_deref(), Some("one"));

        // Kept before the watcher started: checked once more all the same.
        cache.set_watched(&folder.root, true);
        folder.write("a.rs", "two");
        assert_eq!(text(&cache).as_deref(), Some("two"));
        // From now on the watcher is trusted, so a change it has not told
        // of yet is not seen...
        folder.write("a.rs", "three");
        assert_eq!(text(&cache).as_deref(), Some("two"));
        // ...until it does.
        cache.forget(&[folder.path("a.rs")]);
        assert_eq!(text(&cache).as_deref(), Some("three"));

        // Without a watcher every file is checked again.
        cache.set_watched(&folder.root, false);
        folder.write("a.rs", "four!");
        assert_eq!(text(&cache).as_deref(), Some("four!"));
    }
}
