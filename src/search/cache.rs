//! The text of the open folder's files, kept in memory once read, so that
//! searching the folder again scans memory instead of opening every file.
//!
//! Opening a file is what a search of a large folder spends its time on:
//! about 20 µs a file on macOS, where matching its text takes well under
//! one, and more threads do not make the opening faster. Searches fill the
//! cache as they read, and so does a thread of low priority after a
//! folder is listed (`warm`). Since the opening costs about the same
//! whatever a file's size, per byte kept the small files save the most:
//! the thread reads the smallest first, and when there is not room for
//! all, a file is kept at the cost of larger ones only (see `class_of`).
//!
//! A kept text is used only while its file is as it was when it was read:
//! its size, both of its times and its inode must be what the disk says
//! now. The disk is asked a folder at a time, with one `getattrlistbulk`
//! call for all of a folder's files, which costs about a third of a `stat`
//! a file and spreads over a few threads, since no file is opened. While a
//! watcher keeps the cache current (`set_watched`), even that is skipped.
//!
//! What is kept is laid out to cost little more than the text itself. The
//! paths are not copied: a folder's files are known by their place in the
//! list the project already holds, and a file's slot in that order holds
//! only its stamp and where its text is. The texts are not kept one to an
//! allocation either, but many to a piece, and a piece goes once none of
//! its files is kept any more. With 100,000 small files that is about 50
//! bytes a file besides the text, where a map from paths took over 200.

use std::collections::HashMap;
use std::fs::{self, File, Metadata};
use std::io::Read;
use std::ops::{Deref, Range};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::MAX_SEARCHED_BYTES;
use crate::project::compare_paths;

/// How much text is kept at most. A folder of 100,000 source files holds
/// about 17 MB of it, which is all kept. Past the cap the smallest files
/// are kept and the rest read from disk each time. Measured on cargo's
/// sources (62,206 files, 1.5 GB), a rare word searched again with the
/// stamps checked: 1.12 s with nothing kept, 655 ms at 32 MB, 555 ms at 64,
/// 500 ms at 96, 445 ms at 128, 355 ms at 256, which cost 87, 122, 157 and
/// 300 MB as the system counts it from 64 MB up. What is not kept is the
/// large files, whose reading costs more than their opening. At 64 MB the
/// whole editor with such a folder open stays under the 183 MB Zed takes
/// with a folder of small files; doubling the cap saves 100 ms and costs
/// 70 MB more each time.
pub const DEFAULT_CAP_BYTES: usize = 64 * 1024 * 1024;
/// What keeping a file costs besides its text: its slot.
const SLOT_COST: usize = size_of::<Slot>();
/// A file written more recently than this is not kept. Some file systems
/// keep times to the second, so a file written twice within one second,
/// at the same size, would look unchanged to a stamp taken between the two
/// writes. Git guards against the same with its "racily clean" entries.
pub(crate) const SETTLE: Duration = Duration::from_secs(2);
/// The files whose stamps are asked for at once start at this many, and
/// each batch is this many times the one before, up to the last size: a
/// search that stops early asks for few, and a long one asks for many at
/// once, which spreads well over the threads. A batch holds about 70 bytes
/// a file while it is checked. With 100,000 files, batches of at most
/// 16,384 took 43 ms (40-47), and a last one taking all the rest 53 ms
/// (42-59) while holding five times as much.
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
/// ...and rests this long after every few files it reads, whose texts are
/// kept together in one piece. It runs at utility priority, where the
/// system lets a rest of 1 ms last about 7. Measured while it read 100,000
/// small files (`measure_what_filling_costs_the_foreground`), five rounds:
/// a search of another 5,000 files from disk took 60.6 ms with nothing
/// filling and 60.0 ms at this pace, 62.4 ms resting every 128 files, 65.3
/// every 256 and 78.2 with no rest. How late a 1 ms timer fired did not
/// change at any pace, and going to a file took 0.42 ms against 0.37,
/// as it did at the background priority used before. Keeping all of it
/// takes 26 s at this pace, where at background priority it took 157 s:
/// there the system lets a rest of 1 ms last about 48.
///
/// This pace is also the cheapest of those tried in what the system
/// charges for energy, though the dearest in processor time, since it
/// keeps the thread on the slow cores at their lowest speed. The same
/// 100,000 files read by a program of its own at utility priority, three
/// rounds (2026-12-06): resting every 32 files 7.1-9.3 J and 3.2-4.3
/// processor seconds; every 128, 11.0 J and 3.3; every 512, 12.4-13.1 J
/// and 2.9-3.1; not at all, 10.0-10.7 J and 1.6, which is also what a
/// search that reads them from disk costs. So resting less would save
/// processor seconds and spend more of the battery.
const WARM_PAUSE: Duration = Duration::from_millis(1);
const WARM_STRIDE: usize = 32;
/// The texts a search reads are kept together once they come to this much,
/// and at the end of each batch. A piece stays as long as any of its files
/// is kept, so a larger one could hold on to more text that is no longer
/// used.
const PIECE_BYTES: usize = 256 * 1024;
/// The text of a folder that has not been searched or opened for this long
/// is let go when another one is opened.
const FOLDER_KEPT_FOR: Duration = Duration::from_secs(10 * 60);

/// What identifies one state of a file: if any of it differs, the file may
/// have been written. The change time cannot be set by programs, so a file
/// whose modification time was put back is still seen to have changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Stamp {
    len: u64,
    /// Both times in nanoseconds since 1970, which is all of each in half
    /// the room of seconds and nanoseconds apart.
    modified: i64,
    changed: i64,
    inode: u64,
}

impl Stamp {
    /// `None` for a time too far from now to count in nanoseconds, before
    /// 1678 or after 2262: such a file is read every time.
    fn new(len: u64, modified: (i64, i64), changed: (i64, i64), inode: u64) -> Option<Self> {
        let nanos = |(seconds, nanos): (i64, i64)| seconds.checked_mul(1_000_000_000)?.checked_add(nanos);
        Some(Self {
            len,
            modified: nanos(modified)?,
            changed: nanos(changed)?,
            inode,
        })
    }

    fn of(metadata: &Metadata) -> Option<Self> {
        Self::new(
            metadata.len(),
            (metadata.mtime(), metadata.mtime_nsec()),
            (metadata.ctime(), metadata.ctime_nsec()),
            metadata.ino(),
        )
    }

    /// Whether the file was last touched long enough ago that a stamp of
    /// it tells one content from another.
    fn settled(&self, settle: Duration) -> bool {
        if settle.is_zero() {
            return true;
        }
        let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
            return false;
        };
        let newest = self.modified.max(self.changed);
        now.as_nanos() as i128 - i128::from(newest) >= settle.as_nanos() as i128
    }
}

/// What is kept of one file of a folder's list, at the file's place in it.
#[derive(Clone, Copy)]
struct Slot {
    stamp: Stamp,
    /// The piece the text is in, or what stands in for one: `NOTHING`,
    /// `SIZED`, `NOT_SEARCHED` or `EMPTY`.
    piece: u32,
    /// Where in the piece the text is.
    start: u32,
    /// The length of the text; for a file only `SIZED`, its size as the
    /// filling last found it.
    len: u32,
    /// The round of watching in which the file was last read or found
    /// unchanged; 0 if none was under way.
    round: u32,
}

/// Nothing is kept of the file.
const NOTHING: u32 = u32::MAX;
/// The file is kept as one that is not searched: too large, binary or not
/// UTF-8.
const NOT_SEARCHED: u32 = u32::MAX - 1;
/// The file is empty, which takes no piece.
const EMPTY: u32 = u32::MAX - 2;
/// The text is in the piece being made, whose place is not known yet.
const NEW_PIECE: u32 = u32::MAX - 3;
/// Nothing is kept of the file, but its size is known: the filling found
/// it, or the file was let go of to make room. A folder larger than the cap
/// is listed again after every change to it, and without its sizes each
/// filling would ask for those of every file it did not keep, 23,000 of
/// them taking 140-160 ms on cargo's sources, only to find that none fits.
/// What a size is used for is only the order files are read in, so one the
/// file no longer has costs nothing worse than a file kept late.
const SIZED: u32 = u32::MAX - 4;

const NO_SLOT: Slot = Slot {
    stamp: Stamp {
        len: 0,
        modified: 0,
        changed: 0,
        inode: 0,
    },
    piece: NOTHING,
    start: 0,
    len: 0,
    round: 0,
};

impl Slot {
    fn is_kept(&self) -> bool {
        self.piece != NOTHING && self.piece != SIZED
    }

    /// The slot of a file of which nothing is kept but its size.
    fn sized(len: u32) -> Self {
        Self { piece: SIZED, len, ..NO_SLOT }
    }
}

/// The texts of several files, one after another in one allocation.
struct Piece {
    text: Arc<str>,
    /// How many kept files have their text in it.
    files: u32,
    /// The class of the size of each of them: see `class_of`.
    class: u8,
    /// The first and last place in the list of the files in it, which
    /// bound where to look for them when the piece is let go of whole.
    first: u32,
    last: u32,
}

/// Files are kept by the size of their text, in classes each twice the
/// size of the one before: under 256 bytes, under 512, and so on. Opening
/// a file costs about the same whatever its size, so per byte kept a small
/// file saves more than a large one: when there is not room for all, a
/// file is kept at the cost of files of a larger class, and never of its
/// own class or a smaller one. A class, rather than the size itself, so
/// that the texts of a class can be kept and let go of together, many to
/// a piece.
const CLASSES: usize = 16;

fn class_of(len: usize) -> usize {
    ((usize::BITS - (len >> 8).leading_zeros()) as usize).min(CLASSES - 1)
}

/// The text of a file as a search gets it: a part of a piece that is kept,
/// or the whole of a file just read.
#[derive(Clone)]
pub(crate) struct Text {
    piece: Arc<str>,
    start: u32,
    end: u32,
}

impl Text {
    fn empty() -> Self {
        static EMPTY_TEXT: LazyLock<Arc<str>> = LazyLock::new(|| Arc::from(""));
        Self {
            piece: EMPTY_TEXT.clone(),
            start: 0,
            end: 0,
        }
    }
}

impl From<String> for Text {
    fn from(text: String) -> Self {
        // No text longer than `MAX_SEARCHED_BYTES` is searched.
        let end = text.len() as u32;
        Self {
            piece: Arc::from(text),
            start: 0,
            end,
        }
    }
}

impl Deref for Text {
    type Target = str;

    fn deref(&self) -> &str {
        &self.piece[self.start as usize..self.end as usize]
    }
}

/// What is kept of one open folder: a slot for each file of a list of its
/// files, which is the very list the project holds, not a copy.
struct Folder {
    files: Arc<Vec<PathBuf>>,
    /// Whether `files` is in the order the listing gives and written as it
    /// writes paths, so that a file is found in it by halving. It always is
    /// in the editor. Found out only when it is needed: going through
    /// 100,000 paths takes a few milliseconds, which a search need not wait
    /// for.
    sorted: Option<bool>,
    /// One for each of `files`, or none while nothing is kept.
    slots: Vec<Slot>,
    pieces: Vec<Option<Piece>>,
    /// Places in `pieces` that are free.
    free_pieces: Vec<u32>,
    /// How many slots hold something.
    kept: usize,
    /// What the kept slots and their pieces cost.
    bytes: usize,
    /// What the pieces of each class and their files' slots cost: the
    /// part of `bytes` that room can be made from.
    class_bytes: [usize; CLASSES],
    used: Instant,
}

impl Folder {
    fn new(files: Arc<Vec<PathBuf>>) -> Self {
        Self {
            sorted: None,
            files,
            slots: Vec::new(),
            pieces: Vec::new(),
            free_pieces: Vec::new(),
            kept: 0,
            bytes: 0,
            class_bytes: [0; CLASSES],
            used: Instant::now(),
        }
    }

    fn sorted(&mut self) -> bool {
        *self.sorted.get_or_insert_with(|| is_sorted(&self.files))
    }

    /// Lets go of what `slot` holds; the slot itself is left as it is.
    fn let_go(&mut self, slot: Slot) {
        if !slot.is_kept() {
            return;
        }
        self.kept -= 1;
        self.bytes -= SLOT_COST;
        if let Some(place) = self.pieces.get_mut(slot.piece as usize)
            && let Some(piece) = place
        {
            piece.files -= 1;
            self.class_bytes[piece.class as usize] -= SLOT_COST;
            if piece.files == 0 {
                self.bytes -= piece.text.len();
                self.class_bytes[piece.class as usize] -= piece.text.len();
                *place = None;
                self.free_pieces.push(slot.piece);
            }
        }
    }

    /// Lets go of what is kept of the file at `index` of the list.
    fn remove(&mut self, index: usize) {
        if let Some(slot) = self.slots.get_mut(index).map(|slot| std::mem::replace(slot, NO_SLOT)) {
            self.let_go(slot);
        }
    }

    /// Makes `files` the list the slots are for, carrying over what is kept
    /// of the files on both lists, and their sizes, and letting go of the
    /// rest.
    fn adopt(&mut self, files: &Arc<Vec<PathBuf>>) {
        if Arc::ptr_eq(&self.files, files) {
            return;
        }
        let was_sorted = !self.slots.is_empty() && self.sorted();
        let old_files = std::mem::replace(&mut self.files, files.clone());
        let old_slots = std::mem::take(&mut self.slots);
        self.sorted = None;
        if old_slots.is_empty() {
            return;
        }
        let mut slots = vec![NO_SLOT; files.len()];
        let kept = old_slots.into_iter().enumerate().filter(|(_, slot)| slot.piece != NOTHING);
        if was_sorted && self.sorted() {
            // Both lists in the same order: one pass over each.
            let mut at = 0;
            for (old, slot) in kept {
                let path = &old_files[old];
                while at < files.len() && compare_paths(&files[at], path).is_lt() {
                    at += 1;
                }
                if at < files.len() && compare_paths(&files[at], path).is_eq() {
                    slots[at] = slot;
                    at += 1;
                } else {
                    self.let_go(slot);
                }
            }
        } else {
            let places: HashMap<&Path, usize> = files.iter().enumerate().map(|(at, path)| (path.as_path(), at)).collect();
            for (old, slot) in kept {
                match places.get(old_files[old].as_path()) {
                    Some(&at) if slots[at].piece == NOTHING => slots[at] = slot,
                    _ => self.let_go(slot),
                }
            }
        }
        self.slots = slots;
        // The files of each piece are at other places now.
        for piece in self.pieces.iter_mut().flatten() {
            (piece.first, piece.last) = (u32::MAX, 0);
        }
        for (at, slot) in self.slots.iter().enumerate() {
            if let Some(Some(piece)) = self.pieces.get_mut(slot.piece as usize) {
                piece.first = piece.first.min(at as u32);
                piece.last = piece.last.max(at as u32);
            }
        }
    }

    /// Makes room for `need` bytes more, within `budget`, by letting go of
    /// the files of classes larger than `class`, those of the largest
    /// first. Says whether there is room now. If letting go of all of them
    /// would not make enough, none is let go of.
    fn make_room(&mut self, class: usize, need: usize, budget: usize) -> bool {
        if self.bytes + need <= budget {
            return true;
        }
        let larger: usize = self.class_bytes[class + 1..].iter().sum();
        if self.bytes - larger + need > budget {
            return false;
        }
        let mut larger: Vec<(u8, u32)> = self
            .pieces
            .iter()
            .enumerate()
            .filter_map(|(at, piece)| piece.as_ref().filter(|piece| piece.class as usize > class).map(|piece| (piece.class, at as u32)))
            .collect();
        larger.sort_unstable_by(|a, b| b.cmp(a));
        for (_, at) in larger {
            if self.bytes + need <= budget {
                break;
            }
            let Some(piece) = self.pieces[at as usize].take() else {
                continue;
            };
            let cost = piece.text.len() + piece.files as usize * SLOT_COST;
            self.bytes -= cost;
            self.class_bytes[piece.class as usize] -= cost;
            self.kept -= piece.files as usize;
            let mut left = piece.files;
            for slot in &mut self.slots[piece.first as usize..=piece.last as usize] {
                if slot.piece == at {
                    *slot = Slot::sized(slot.len);
                    left -= 1;
                    if left == 0 {
                        break;
                    }
                }
            }
            self.free_pieces.push(at);
        }
        true
    }

    /// Keeps the texts of `run`, files of the class `class` whose slots
    /// say they are in a new piece, in one piece, and empties `run`.
    fn add_piece(&mut self, class: usize, run: &mut Vec<(usize, Text)>) {
        let at = self.free_pieces.pop().unwrap_or_else(|| {
            self.pieces.push(None);
            self.pieces.len() as u32 - 1
        });
        let text = match run.as_slice() {
            // A file read alone is in an allocation of its own already,
            // which is used as it is rather than copied.
            [(_, text)] if text.start == 0 && text.end as usize == text.piece.len() => text.piece.clone(),
            _ => {
                let mut joined = String::with_capacity(run.iter().map(|(_, text)| text.len()).sum());
                for (index, text) in run.iter() {
                    self.slots[*index].start = joined.len() as u32;
                    joined.push_str(text);
                }
                Arc::from(joined)
            }
        };
        let (mut first, mut last) = (u32::MAX, 0);
        let files = run.len() as u32;
        for (index, _) in run.drain(..) {
            self.slots[index].piece = at;
            first = first.min(index as u32);
            last = last.max(index as u32);
        }
        self.pieces[at as usize] = Some(Piece {
            text,
            files,
            class: class as u8,
            first,
            last,
        });
    }

    /// Lets go of what is kept of `path`, relative to the folder, and of
    /// everything under it if it is a folder.
    fn forget(&mut self, path: &Path, with_inside: bool) {
        // A size known is let go of too: the file may have another now.
        if self.slots.is_empty() {
            return;
        }
        let files = self.files.clone();
        let sorted = self.sorted();
        let exact = if sorted {
            files.binary_search_by(|file| compare_paths(file, path)).ok()
        } else {
            files.iter().position(|file| file == path)
        };
        match exact {
            // A file written in place: nothing under it can be listed.
            Some(at) if !with_inside => self.remove(at),
            // A folder, or a file not on the list: whatever is under it
            // goes. So does what is under a listed file, as when the list
            // is behind the disk and has both a file and the folder made
            // in its place. In a sorted list that is all in one run, which
            // starts where the path itself would be; a change of many new
            // files would otherwise look through the whole list for each.
            _ if sorted && is_plain(path) => {
                let first = files.partition_point(|file| compare_paths(file, path).is_lt());
                for (at, file) in files.iter().enumerate().skip(first) {
                    if !file.starts_with(path) {
                        break;
                    }
                    self.remove(at);
                }
            }
            _ => {
                for (at, file) in files.iter().enumerate() {
                    if self.slots[at].piece != NOTHING && file.starts_with(path) {
                        self.remove(at);
                    }
                }
            }
        }
    }

    /// What a search can take from `slot`.
    fn ready(&self, slot: &Slot) -> Ready {
        match slot.piece {
            NOTHING | SIZED => Ready::Read,
            NOT_SEARCHED => Ready::Skip,
            EMPTY => Ready::Text(Text::empty()),
            piece => match self.pieces.get(piece as usize) {
                Some(Some(piece)) => Ready::Text(Text {
                    piece: piece.text.clone(),
                    start: slot.start,
                    end: slot.start + slot.len,
                }),
                _ => Ready::Read,
            },
        }
    }
}

/// Whether `files` are in the order the listing gives, each once, and
/// written as it writes them. Then the files under a folder come one after
/// another, right after where the folder itself would be.
fn is_sorted(files: &[PathBuf]) -> bool {
    files.windows(2).all(|pair| compare_paths(&pair[0], &pair[1]).is_lt()) && files.iter().all(|file| is_plain(file))
}

/// Whether `path` is written the one way a listing writes a path: relative,
/// its names apart by single slashes and none of them `.` or `..`. Then a
/// path is under a folder exactly when it starts with the folder's name and
/// a slash.
fn is_plain(path: &Path) -> bool {
    let bytes = path.as_os_str().as_encoded_bytes();
    bytes.is_empty() || bytes.split(|byte| *byte == b'/').all(|name| !name.is_empty() && name != b"." && name != b"..")
}

/// A file read from disk, waiting to be kept with others in one piece.
struct Pending {
    index: usize,
    stamp: Stamp,
    /// `None` if the file is not searched.
    text: Option<Text>,
    round: u32,
    /// How many times files had been forgotten before it was read.
    forgotten: u64,
}

impl Pending {
    fn len(&self) -> usize {
        self.text.as_ref().map_or(0, |text| text.len())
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

    /// What is kept of `root`, for the list `files`.
    fn folder(&mut self, root: &Path, files: &Arc<Vec<PathBuf>>) -> &mut Folder {
        let folder = self.folders.entry(root.to_path_buf()).or_insert_with(|| Folder::new(files.clone()));
        folder.adopt(files);
        folder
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
    watched: Mutex<HashMap<PathBuf, u32>>,
    rounds: AtomicU32,
    /// How many searches are reading files; the background thread waits
    /// for them rather than read the same files at the same time.
    searching: AtomicUsize,
    /// How many files the filling has asked the sizes of.
    #[cfg(test)]
    sizes_asked: AtomicUsize,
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
            rounds: AtomicU32::new(0),
            searching: AtomicUsize::new(0),
            #[cfg(test)]
            sizes_asked: AtomicUsize::new(0),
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
            files: state.folders.values().map(|folder| folder.kept).sum(),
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
            for path in paths {
                if let Ok(relative) = path.strip_prefix(root) {
                    folder.forget(relative, with_inside);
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
        // Rounds are counted in 32 bits, to keep each file's slot small.
        // Should they ever run out, which takes billions of watchers
        // started, no folder counts as watched any more, and every text is
        // checked against the disk.
        let round = self.rounds.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |round| round.checked_add(1));
        match round {
            Ok(previous) if watched => rounds.insert(root.to_path_buf(), previous + 1),
            _ => rounds.remove(root),
        };
    }

    /// Whether a watcher keeps what is kept of `root` current.
    #[cfg(test)]
    pub fn is_watched(&self, root: &Path) -> bool {
        self.round(root) != 0
    }

    /// The round of watching under way for `root`, or 0 if it is not watched.
    fn round(&self, root: &Path) -> u32 {
        self.watched.lock().unwrap_or_else(PoisonError::into_inner).get(root).copied().unwrap_or(0)
    }

    /// Reads the files of one search, in their order. See `Reader`.
    pub(crate) fn reader<'a>(&'a self, root: &'a Path, files: &'a Arc<Vec<PathBuf>>) -> Reader<'a> {
        self.searching.fetch_add(1, Ordering::SeqCst);
        self.state().folder(root, files);
        Reader {
            cache: self,
            root,
            files,
            batch: 0..0,
            batch_size: FIRST_BATCH,
            ready: Vec::new(),
            pending: Vec::new(),
            pending_bytes: 0,
        }
    }

    /// Keeps the files of `pending`, read from `files` under `root`, a
    /// piece for each class of size: each unless files were forgotten
    /// since it was read, or there is no room for it even at the cost of
    /// larger files, in which case what was kept of it before goes too.
    /// The smallest are kept first. Says whether there was room for all.
    fn keep(&self, root: &Path, files: &Arc<Vec<PathBuf>>, pending: &mut Vec<Pending>) -> bool {
        if pending.is_empty() {
            return true;
        }
        let mut state = self.state();
        let forgotten = self.forgotten.load(Ordering::SeqCst);
        let others = state.folders.iter().filter(|(other, _)| *other != root).map(|(_, folder)| folder.bytes).sum::<usize>();
        let Some(folder) = state.folders.get_mut(root).filter(|folder| Arc::ptr_eq(&folder.files, files)) else {
            // The folder was let go of, or its list replaced, since: the
            // places read are not those of the list now.
            pending.clear();
            return true;
        };
        if folder.slots.is_empty() {
            folder.slots = vec![NO_SLOT; files.len()];
        }
        let budget = self.cap.saturating_sub(others);
        pending.retain(|file| file.forgotten == forgotten);
        // What was kept of them before is older than what was just read.
        for file in pending.iter() {
            folder.remove(file.index);
        }
        // Per byte the smallest save the most, so when there is not room
        // for all, they are the ones kept; and once one does not fit, no
        // larger one does.
        pending.sort_by_key(Pending::len);
        let mut fits = true;
        let mut run: Vec<(usize, Text)> = Vec::new();
        let mut run_class = 0;
        for file in pending.drain(..) {
            if folder.slots[file.index].is_kept() {
                // Read twice for this piece: once is enough.
                continue;
            }
            let len = file.len();
            let class = class_of(len);
            // What does not fit is still known by its size, for the next
            // filling to read in its place.
            if !fits || !folder.make_room(class, SLOT_COST + len, budget) {
                fits = false;
                folder.slots[file.index] = Slot::sized(len as u32);
                continue;
            }
            let piece = match file.text {
                None => NOT_SEARCHED,
                Some(read) if read.is_empty() => EMPTY,
                Some(read) => {
                    if class != run_class && !run.is_empty() {
                        folder.add_piece(run_class, &mut run);
                    }
                    run_class = class;
                    run.push((file.index, read));
                    folder.class_bytes[class] += SLOT_COST + len;
                    NEW_PIECE
                }
            };
            folder.slots[file.index] = Slot {
                stamp: file.stamp,
                piece,
                start: 0,
                len: len as u32,
                round: file.round,
            };
            folder.kept += 1;
            folder.bytes += SLOT_COST + len;
        }
        if !run.is_empty() {
            folder.add_piece(run_class, &mut run);
        }
        fits
    }

    /// Reads into the cache the files of `files`, under `root`, that it
    /// does not hold yet, smallest first, until `stop` says to or there is
    /// no more room. Gives way to searches, and rests now and then: this is
    /// the work done in the background after a folder is listed.
    pub(crate) fn fill(&self, root: &Path, files: &Arc<Vec<PathBuf>>, stop: impl Fn() -> bool) {
        self.fill_at(root, files, Pace::BACKGROUND, stop);
    }

    /// `fill`, at `pace`.
    pub(crate) fn fill_at(&self, root: &Path, files: &Arc<Vec<PathBuf>>, pace: Pace, stop: impl Fn() -> bool) {
        let (missing, mut order) = {
            // Another folder's text goes once it has not been used for a
            // while, to make room for this one's.
            let mut state = self.state();
            state
                .folders
                .retain(|folder_root, folder| folder_root == root || folder.used.elapsed() < FOLDER_KEPT_FOR);
            let folder = state.folder(root, files);
            folder.used = Instant::now();
            // The files whose sizes are known already, as keys in the
            // order `smallest_first` gives, and the rest.
            let mut missing: Vec<u32> = Vec::new();
            let mut sized: Vec<u64> = Vec::new();
            for at in 0..files.len() {
                match folder.slots.get(at) {
                    Some(slot) if slot.is_kept() => {}
                    Some(Slot { piece: SIZED, len, .. }) => sized.push(u64::from(*len) << 32 | at as u64),
                    _ => missing.push(at as u32),
                }
            }
            (missing, sized)
        };
        #[cfg(test)]
        self.sizes_asked.fetch_add(missing.len(), Ordering::SeqCst);
        let Some(listed) = smallest_first(root, files, missing, &stop) else {
            return;
        };
        {
            let mut state = self.state();
            if let Some(folder) = state.folders.get_mut(root).filter(|folder| Arc::ptr_eq(&folder.files, files)) {
                if folder.slots.is_empty() {
                    folder.slots = vec![NO_SLOT; files.len()];
                }
                for key in &listed {
                    let slot = &mut folder.slots[*key as u32 as usize];
                    if slot.piece == NOTHING {
                        *slot = Slot::sized((key >> 32) as u32);
                    }
                }
            }
        }
        order.extend(listed);
        order.sort_unstable();
        let order: Vec<u32> = order.into_iter().map(|key| key as u32).collect();
        let mut pending = Vec::with_capacity(pace.stride);
        for stride in order.chunks(pace.stride.max(1)) {
            while self.searching.load(Ordering::SeqCst) > 0 {
                if stop() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            if stop() {
                return;
            }
            let missing: Vec<usize> = {
                let state = self.state();
                let Some(folder) = state.folders.get(root).filter(|folder| Arc::ptr_eq(&folder.files, files)) else {
                    // A search came with another list of the folder; the
                    // next listing brings the next filling.
                    return;
                };
                let stride = stride.iter().map(|at| *at as usize);
                stride.filter(|at| folder.slots.get(*at).is_none_or(|slot| !slot.is_kept())).collect()
            };
            for index in missing {
                let forgotten = self.forgotten.load(Ordering::SeqCst);
                let round = self.round(root);
                let Some((Some(stamp), text)) = read_file(&root.join(&files[index])) else {
                    continue;
                };
                if stamp.settled(self.settle) {
                    pending.push(Pending {
                        index,
                        stamp,
                        text: text.map(Text::from),
                        round,
                        forgotten,
                    });
                }
            }
            // The files come smallest first, so once one finds no room, no
            // later one would.
            if !self.keep(root, files, &mut pending) {
                return;
            }
            if !pace.pause.is_zero() {
                std::thread::sleep(pace.pause);
            }
        }
    }
}

/// How fast `fill` reads: it rests for `pause` after every `stride` files,
/// whose texts are kept together.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Pace {
    pub stride: usize,
    pub pause: Duration,
}

impl Pace {
    /// The pace of the background thread.
    pub const BACKGROUND: Self = Self {
        stride: WARM_STRIDE,
        pause: WARM_PAUSE,
    };
}

/// `missing`, places in `files` under `root`, in the order they are best
/// kept in: smallest first, since opening a file costs about the same
/// whatever its size, so that per byte kept the small ones save the most.
/// A file too large to be searched is kept with no text, which costs only
/// its slot, so it comes first too, and a file not there comes last. The
/// sizes are asked for a folder at a time, as stamps are. Each comes as one
/// number, the size above the place, which sorts as the pair. `None` if
/// `stop` says to stop meanwhile.
fn smallest_first(root: &Path, files: &[PathBuf], missing: Vec<u32>, stop: &impl Fn() -> bool) -> Option<Vec<u64>> {
    let folder_of = |index: u32| files[index as usize].parent().unwrap_or(Path::new(""));
    // The size and the place of each, in one number that sorts as the pair.
    let mut sized: Vec<u64> = Vec::with_capacity(missing.len());
    let mut at = 0;
    while at < missing.len() {
        if stop() {
            return None;
        }
        // A run of files of one folder, which in a sorted list is all of
        // the folder's files.
        let folder = folder_of(missing[at]);
        let end = missing[at..].iter().position(|index| folder_of(*index) != folder).map_or(missing.len(), |run| at + run);
        let listing = if end - at >= LIST_AT { list_stamps(&root.join(folder)) } else { None };
        for &index in &missing[at..end] {
            let path = &files[index as usize];
            let listed = listing.as_ref().and_then(|listing| listing.get(path.file_name().unwrap_or_default()));
            let len = match listed.map(|stamp| stamp.len).or_else(|| fs::metadata(root.join(path)).ok().map(|metadata| metadata.len())) {
                Some(len) if len > MAX_SEARCHED_BYTES => 0,
                Some(len) => len,
                None => u64::from(u32::MAX),
            };
            sized.push(len << 32 | u64::from(index));
        }
        at = end;
    }
    sized.sort_unstable();
    Some(sized)
}

/// Reads a file's stamp and, unless it is too large, binary or not UTF-8,
/// its text. `None` if it cannot be opened or read; no stamp if its times
/// cannot be told apart in nanoseconds.
fn read_file(path: &Path) -> Option<(Option<Stamp>, Option<String>)> {
    let mut file = File::open(path).ok()?;
    // The stamp comes from the open file, before reading: a write during
    // the read leaves a later stamp on disk, so the text is read again.
    let metadata = file.metadata().ok()?;
    let stamp = Stamp::of(&metadata);
    if metadata.len() > MAX_SEARCHED_BYTES {
        return Some((stamp, None));
    }
    let bytes = read_whole(&mut file, metadata.len() as usize).ok()?;
    if bytes.len() as u64 > MAX_SEARCHED_BYTES || bytes.contains(&0) {
        return Some((stamp, None));
    }
    Some((stamp, String::from_utf8(bytes).ok()))
}

/// Reads all of `file`, which was `len` bytes long a moment ago, with one
/// call to the system where `read_to_end` makes four: it asks for the size
/// and the position again, and reads once more to find the end. Here there
/// is room for one byte more than the size, and a file gives a read all it
/// has, so a read that brings exactly the size has reached the end. Any
/// other count, and the rest is read the usual way. Reading 100,000 small
/// files in a program of its own, three rounds: 1.60-1.71 s that way and
/// 1.49-1.57 s this way. In geckon the first search of such a folder went
/// from 1.91 s to 1.86 s; what reading them in the background costs did
/// not change by an amount that could be measured.
fn read_whole(file: &mut impl Read, len: usize) -> std::io::Result<Vec<u8>> {
    let mut bytes = vec![0; len + 1];
    let read = loop {
        match file.read(&mut bytes) {
            Ok(read) => break read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    };
    bytes.truncate(read);
    if read != len {
        file.read_to_end(&mut bytes)?;
    }
    Ok(bytes)
}

/// What a search can take from the cache for one file.
enum Ready {
    /// The kept text, still what is on disk.
    Text(Text),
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
    files: &'a Arc<Vec<PathBuf>>,
    batch: Range<usize>,
    batch_size: usize,
    ready: Vec<Ready>,
    /// Files read in this batch, to be kept together.
    pending: Vec<Pending>,
    pending_bytes: usize,
}

impl Drop for Reader<'_> {
    fn drop(&mut self) {
        self.keep_pending();
        self.cache.searching.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Reader<'_> {
    /// The text of `files[index]`, or `None` if it is not searched (too
    /// large, binary, not UTF-8 or not there).
    pub fn text(&mut self, index: usize) -> Option<Text> {
        if !self.batch.contains(&index) {
            self.check(index);
        }
        match std::mem::replace(&mut self.ready[index - self.batch.start], Ready::Read) {
            Ready::Text(text) => Some(text),
            Ready::Skip => None,
            Ready::Read => self.read(index),
        }
    }

    /// Reads `files[index]` from disk, to be kept with the others read in
    /// this batch.
    fn read(&mut self, index: usize) -> Option<Text> {
        let cache = self.cache;
        let forgotten = cache.forgotten.load(Ordering::SeqCst);
        let round = cache.round(self.root);
        match read_file(&self.root.join(&self.files[index])) {
            Some((Some(stamp), text)) if stamp.settled(cache.settle) => {
                let text = text.map(Text::from);
                self.pending_bytes += text.as_ref().map_or(0, |text| text.len());
                self.pending.push(Pending {
                    index,
                    stamp,
                    text: text.clone(),
                    round,
                    forgotten,
                });
                if self.pending_bytes >= PIECE_BYTES {
                    self.keep_pending();
                }
                text
            }
            read => {
                // Gone, unreadable or written a moment ago: whatever was
                // kept of it is of no use.
                let mut state = cache.state();
                if let Some(folder) = state.folders.get_mut(self.root).filter(|folder| Arc::ptr_eq(&folder.files, self.files)) {
                    folder.remove(index);
                }
                read.and_then(|(_, text)| text).map(Text::from)
            }
        }
    }

    fn keep_pending(&mut self) {
        self.cache.keep(self.root, self.files, &mut self.pending);
        self.pending_bytes = 0;
    }

    /// Finds out which of the next batch of files, from `start`, are kept
    /// and unchanged.
    fn check(&mut self, start: usize) {
        self.keep_pending();
        let end = start.saturating_add(self.batch_size).min(self.files.len());
        self.batch_size = match self.batch_size {
            LAST_BATCH.. => LAST_BATCH,
            size => size * BATCH_GROWTH,
        };
        self.batch = start..end;
        let round = self.cache.round(self.root);
        // The kept files whose stamps are to be asked for, by their place
        // in the batch, with the stamp each was kept with.
        let mut unsure: Vec<(usize, Stamp)> = Vec::new();
        self.ready.clear();
        {
            let mut state = self.cache.state();
            match state.folders.get_mut(self.root).filter(|folder| Arc::ptr_eq(&folder.files, self.files)) {
                Some(folder) => {
                    folder.used = Instant::now();
                    for at in start..end {
                        let Some(slot) = folder.slots.get(at) else {
                            self.ready.push(Ready::Read);
                            continue;
                        };
                        // What a watcher has vouched for needs no stamp;
                        // the rest does.
                        if slot.is_kept() && (round == 0 || slot.round != round) {
                            unsure.push((at - start, slot.stamp));
                        }
                        self.ready.push(folder.ready(slot));
                    }
                }
                None => self.ready.resize_with(end - start, || Ready::Read),
            }
        }
        let unchanged = self.unchanged(&unsure);
        for ((at, _), _) in unsure.iter().zip(&unchanged).filter(|(_, same)| !**same) {
            self.ready[*at] = Ready::Read;
        }
        if round != 0 && unchanged.contains(&true) {
            // Found unchanged while watched: from now on the watcher
            // answers for them.
            let mut state = self.cache.state();
            if let Some(folder) = state.folders.get_mut(self.root).filter(|folder| Arc::ptr_eq(&folder.files, self.files)) {
                for ((at, stamp), _) in unsure.iter().zip(&unchanged).filter(|(_, same)| **same) {
                    if let Some(slot) = folder.slots.get_mut(start + at).filter(|slot| slot.is_kept() && slot.stamp == *stamp) {
                        slot.round = round;
                    }
                }
            }
        }
    }

    /// Whether each of the batch's kept files, at its place in the batch
    /// in `unsure`, has on disk now the stamp it was kept with.
    ///
    /// A thread that lists a folder compares its files there and then and
    /// lets the listing go, so that a search holds no more than one listing
    /// a thread at a time. Keeping every listing until the search ended,
    /// and a stamp for each file, took 9 MB more with 100,000 files.
    fn unchanged(&self, unsure: &[(usize, Stamp)]) -> Vec<bool> {
        let (start, files, root) = (self.batch.start, self.files.as_slice(), self.root);
        let folder_of = |at: usize| files[start + at].parent().unwrap_or(Path::new(""));
        // The list is sorted, so a folder's files mostly come one after
        // another: they are taken a run at a time, which saves looking the
        // folder up for each file.
        let mut runs: Vec<(&Path, Range<usize>)> = Vec::new();
        for (index, (at, _)) in unsure.iter().enumerate() {
            let folder = folder_of(*at);
            match runs.last_mut() {
                Some((last, run)) if *last == folder => run.end = index + 1,
                _ => runs.push((folder, index..index + 1)),
            }
        }
        // The folders to list: those with enough of the files in them.
        let mut folders: HashMap<&Path, Vec<Range<usize>>> = HashMap::new();
        for (folder, run) in runs {
            folders.entry(folder).or_default().push(run);
        }
        let to_list: Vec<Vec<Range<usize>>> = folders
            .into_values()
            .filter(|runs| runs.iter().map(Range::len).sum::<usize>() >= LIST_AT)
            .collect();
        // Each file from its folder's listing; `None` for those that are
        // not in one, which are asked about alone.
        let mut answers: Vec<Option<bool>> = vec![None; unsure.len()];
        let listed = on_threads((0..to_list.len()).collect(), |folder| {
            let runs = &to_list[folder];
            let listing = list_stamps(&root.join(folder_of(unsure[runs[0].start].0)))?;
            let compared = runs.iter().flat_map(Range::clone).filter_map(|index| {
                let (at, kept) = unsure[index];
                let now = listing.get(files[start + at].file_name().unwrap_or_default())?;
                Some((index, now == kept))
            });
            Some(compared.collect::<Vec<_>>())
        });
        for (index, same) in listed.into_iter().filter_map(|(_, compared)| compared).flatten() {
            answers[index] = Some(same);
        }
        let lone: Vec<usize> = (0..unsure.len()).filter(|index| answers[*index].is_none()).collect();
        let asked = on_threads(lone, |index| {
            let (at, kept) = unsure[index];
            let metadata = fs::metadata(root.join(&files[start + at])).ok();
            metadata.filter(Metadata::is_file).and_then(|metadata| Stamp::of(&metadata)) == Some(kept)
        });
        for (index, same) in asked {
            answers[index] = Some(same);
        }
        answers.into_iter().map(|answer| answer == Some(true)).collect()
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
        let stamp = Stamp::new(
            u64::try_from(len).ok()?,
            (modified.tv_sec, modified.tv_nsec),
            (changed.tv_sec, changed.tv_nsec),
            inode,
        )?;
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
/// thread of low priority, starting a moment from now. A newer call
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
        // SAFETY: changes only the calling thread's own priority. Utility
        // rather than background priority: see `WARM_PAUSE`.
        unsafe {
            libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0);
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
        Stamp::of(&fs::metadata(path).unwrap()).unwrap()
    }

    fn list(paths: &[&str]) -> Arc<Vec<PathBuf>> {
        Arc::new(paths.iter().map(PathBuf::from).collect())
    }

    /// The text of each of `files` as a search gets it.
    fn texts(cache: &TextCache, root: &Path, files: &Arc<Vec<PathBuf>>) -> Vec<Option<String>> {
        let mut reader = cache.reader(root, files);
        (0..files.len()).map(|at| reader.text(at).map(|text| text.to_string())).collect()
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
    fn a_stamp_tells_apart_every_nanosecond_and_gives_up_past_what_it_can_count() {
        let stamp = |seconds: i64, nanos: i64| Stamp::new(1, (seconds, nanos), (seconds, nanos), 1);
        assert_ne!(stamp(1_700_000_000, 1), stamp(1_700_000_000, 2));
        assert_ne!(stamp(1_700_000_000, 999_999_999), stamp(1_700_000_001, 0));
        assert_ne!(stamp(-1, 0), stamp(0, 0));
        // Too far from now for nanoseconds to count: no stamp, so that the
        // file is read every time rather than taken for another.
        assert_eq!(stamp(i64::MAX / 1_000, 0), None);
        assert_eq!(stamp(i64::MIN / 1_000, 0), None);
    }

    /// Gives its text at most `at_once` bytes a call, and counts the calls.
    struct Slowly<'a> {
        left: &'a [u8],
        at_once: usize,
        calls: usize,
    }

    impl Read for Slowly<'_> {
        fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
            self.calls += 1;
            let count = self.left.len().min(into.len()).min(self.at_once);
            into[..count].copy_from_slice(&self.left[..count]);
            self.left = &self.left[count..];
            Ok(count)
        }
    }

    #[test]
    fn a_file_is_read_whole_in_one_call_when_it_is_the_size_it_was() {
        let read = |text: &str, len: usize, at_once: usize| {
            let mut file = Slowly { left: text.as_bytes(), at_once, calls: 0 };
            let bytes = read_whole(&mut file, len).unwrap();
            (String::from_utf8(bytes).unwrap(), file.calls)
        };
        assert_eq!(read("hello", 5, usize::MAX), ("hello".into(), 1));
        assert_eq!(read("", 0, usize::MAX), (String::new(), 1));
        // Shorter than it was, longer than it was, and handed over in
        // pieces: all of it comes all the same.
        assert_eq!(read("hel", 5, usize::MAX).0, "hel");
        assert_eq!(read("hello, world", 5, usize::MAX).0, "hello, world");
        assert_eq!(read("hello, world", 5, 2).0, "hello, world");
        assert_eq!(read("hello", 5, 2).0, "hello");
        assert_eq!(read("hello", 0, 2).0, "hello");
    }

    #[test]
    fn a_text_is_kept_until_its_file_changes() {
        let folder = TempProject::new(&[("a.rs", "one"), ("b.rs", "two")]);
        let files = list(&["a.rs", "b.rs"]);
        let cache = TextCache::new(DEFAULT_CAP_BYTES, Duration::ZERO);
        assert_eq!(texts(&cache, &folder.root, &files), [Some("one".into()), Some("two".into())]);
        assert_eq!(cache.held().files, 2);

        // The same text comes from memory: the very same allocation.
        let first = cache.reader(&folder.root, &files).text(0).unwrap();
        let again = cache.reader(&folder.root, &files).text(0).unwrap();
        assert_eq!(first.as_ptr(), again.as_ptr());

        // Changed on disk to the same length, and changed back in time:
        // the change time still gives it away.
        let modified = fs::metadata(folder.path("a.rs")).unwrap().modified().unwrap();
        folder.write("a.rs", "eno");
        File::options().write(true).open(folder.path("a.rs")).unwrap().set_modified(modified).unwrap();
        assert_eq!(texts(&cache, &folder.root, &files)[0].as_deref(), Some("eno"));
    }

    #[test]
    fn a_file_written_a_moment_ago_is_read_but_not_kept() {
        let folder = TempProject::new(&[("a.rs", "fresh")]);
        let files = list(&["a.rs"]);
        let cache = TextCache::new(DEFAULT_CAP_BYTES, SETTLE);
        assert_eq!(cache.reader(&folder.root, &files).text(0).as_deref(), Some("fresh"));
        assert_eq!(cache.held(), Held::default());
    }

    #[test]
    fn empty_and_unsearched_files_are_kept_as_such() {
        let folder = TempProject::new(&[("empty.rs", ""), ("text.rs", "text")]);
        fs::write(folder.path("binary"), b"a\0b").unwrap();
        let files = list(&["binary", "empty.rs", "text.rs"]);
        let cache = TextCache::new(DEFAULT_CAP_BYTES, Duration::ZERO);
        let expected = [None, Some(String::new()), Some("text".into())];
        assert_eq!(texts(&cache, &folder.root, &files), expected);
        assert_eq!(cache.held().files, 3);
        // Only the text takes room besides the slots.
        assert_eq!(cache.held().bytes, 3 * SLOT_COST + 4);
        assert_eq!(texts(&cache, &folder.root, &files), expected);
    }

    #[test]
    fn no_more_than_the_cap_is_kept() {
        let names: Vec<String> = (0..40).map(|file| format!("file_{file:02}.txt")).collect();
        let contents: Vec<(&str, &str)> = names.iter().map(|name| (name.as_str(), "a hundred bytes or so of text ................................................................. ")).collect();
        let folder = TempProject::new(&contents);
        let files: Arc<Vec<PathBuf>> = Arc::new(names.iter().map(PathBuf::from).collect());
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

    /// A folder of files of many sizes, of which the files `small_*` take
    /// a few kilobytes in all and the files `large_*` tens of kilobytes
    /// each; and their list, the large ones first.
    fn folder_of_sizes() -> (TempProject, Arc<Vec<PathBuf>>) {
        let mut contents: Vec<(String, String)> = Vec::new();
        for file in 0..6 {
            contents.push((format!("large_{file}.txt"), format!("{file}").repeat(20_000 + file * 1_000)));
        }
        for file in 0..30 {
            contents.push((format!("small_{file:02}.txt"), format!("small file {file}\n").repeat(1 + file % 7)));
        }
        let borrowed: Vec<(&str, &str)> = contents.iter().map(|(name, text)| (name.as_str(), text.as_str())).collect();
        let folder = TempProject::new(&borrowed);
        let files = Arc::new(contents.into_iter().map(|(name, _)| PathBuf::from(name)).collect());
        (folder, files)
    }

    /// The names of the files kept of `files`.
    fn kept(cache: &TextCache, root: &Path, files: &Arc<Vec<PathBuf>>) -> Vec<String> {
        let state = cache.state();
        let slots = &state.folders[root].slots;
        files.iter().zip(slots).filter(|(_, slot)| slot.is_kept()).map(|(file, _)| file.display().to_string()).collect()
    }

    fn small_ones(files: &[PathBuf]) -> Vec<String> {
        files.iter().map(|file| file.display().to_string()).filter(|name| name.starts_with("small")).collect()
    }

    #[test]
    fn when_not_all_fit_the_smallest_files_are_kept() {
        let (folder, files) = folder_of_sizes();
        // Room for the small files and one large one.
        let cap = 30 * (SLOT_COST + 120) + 27_000;
        let cache = TextCache::new(cap, Duration::ZERO);
        cache.fill(&folder.root, &files, || false);
        let kept = kept(&cache, &folder.root, &files);
        assert_eq!(kept[0], "large_0.txt", "{kept:?}");
        assert_eq!(kept[1..], small_ones(&files));
        assert!(cache.held().bytes <= cap);
    }

    #[test]
    fn a_large_file_read_by_a_search_does_not_push_out_small_ones() {
        let (folder, files) = folder_of_sizes();
        let cap = 30 * (SLOT_COST + 120) + 10_000;
        let cache = TextCache::new(cap, Duration::ZERO);
        cache.fill(&folder.root, &files, || false);
        assert_eq!(kept(&cache, &folder.root, &files), small_ones(&files));
        // Every file is read, and the large ones are not kept.
        assert_eq!(texts(&cache, &folder.root, &files), texts(&TextCache::new(0, Duration::ZERO), &folder.root, &files));
        assert_eq!(kept(&cache, &folder.root, &files), small_ones(&files));
    }

    #[test]
    fn small_files_take_the_place_of_larger_ones() {
        let (folder, files) = folder_of_sizes();
        // Room for two large files, but not for the small ones besides.
        let cap = 42_000;
        let cache = TextCache::new(cap, Duration::ZERO);
        let truth = texts(&TextCache::new(0, Duration::ZERO), &folder.root, &files);
        // A search reads the large files first, and keeps what fits in its
        // order: two of the large ones, then no room.
        let mut reader = cache.reader(&folder.root, &files);
        for at in 0..6 {
            reader.text(at);
            reader.keep_pending();
        }
        drop(reader);
        assert_eq!(kept(&cache, &folder.root, &files), ["large_0.txt", "large_1.txt"]);
        // The small ones then take the place of a large one, whether read
        // by the background or by a search.
        cache.fill(&folder.root, &files, || false);
        let mut expected = vec!["large_0.txt".to_string()];
        expected.extend(small_ones(&files));
        assert_eq!(kept(&cache, &folder.root, &files), expected);
        assert_eq!(texts(&cache, &folder.root, &files), truth);
        assert!(cache.held().bytes <= cap);

        let cache = TextCache::new(cap, Duration::ZERO);
        let mut reader = cache.reader(&folder.root, &files);
        for at in 0..6 {
            reader.text(at);
            reader.keep_pending();
        }
        drop(reader);
        assert_eq!(texts(&cache, &folder.root, &files), truth);
        assert_eq!(kept(&cache, &folder.root, &files), expected);
        // What is kept is still right once all of it is let go of.
        cache.forget(std::slice::from_ref(&folder.root));
        assert_eq!(cache.held(), Held::default());
        assert_eq!(texts(&cache, &folder.root, &files), truth);
    }

    #[test]
    fn a_full_cache_does_not_ask_again_for_the_sizes_of_files_it_could_not_keep() {
        let (folder, files) = folder_of_sizes();
        let cap = 30 * (SLOT_COST + 120) + 10_000;
        let cache = TextCache::new(cap, Duration::ZERO);
        cache.fill(&folder.root, &files, || false);
        assert_eq!(cache.sizes_asked.swap(0, Ordering::SeqCst), files.len());
        assert_eq!(kept(&cache, &folder.root, &files), small_ones(&files));

        // The folder is listed again with a file more: only its size is
        // asked for, and being small it is kept.
        folder.write("small_new.txt", "new");
        let mut more = files.to_vec();
        more.push(PathBuf::from("small_new.txt"));
        let more = Arc::new(more);
        cache.fill(&folder.root, &more, || false);
        assert_eq!(cache.sizes_asked.swap(0, Ordering::SeqCst), 1);
        let mut expected = small_ones(&files);
        expected.push("small_new.txt".into());
        assert_eq!(kept(&cache, &folder.root, &more), expected);

        // A file let go of is asked about again, the others are not; and
        // a search still reads every file as it is.
        cache.forget(&[folder.path("large_0.txt")]);
        cache.fill(&folder.root, &more, || false);
        assert_eq!(cache.sizes_asked.swap(0, Ordering::SeqCst), 1);
        assert_eq!(texts(&cache, &folder.root, &more), texts(&TextCache::new(0, Duration::ZERO), &folder.root, &more));

        // Room made by letting go of small files is taken by the smallest
        // of the rest, whose sizes are known.
        let cap = 30 * (SLOT_COST + 120) + 27_000;
        let cache = TextCache::new(cap, Duration::ZERO);
        cache.fill(&folder.root, &files, || false);
        cache.sizes_asked.store(0, Ordering::SeqCst);
        cache.forget(&small_ones(&files).iter().map(|name| folder.path(name)).collect::<Vec<_>>());
        cache.fill(&folder.root, &files, || false);
        assert_eq!(cache.sizes_asked.load(Ordering::SeqCst), 30);
        let kept = kept(&cache, &folder.root, &files);
        assert_eq!(kept[0], "large_0.txt", "{kept:?}");
        assert_eq!(kept[1..], small_ones(&files));
    }

    #[test]
    fn forgetting_lets_go_of_files_and_of_folders() {
        let folder = TempProject::new(&[("a.rs", "a"), ("src/b.rs", "b"), ("src/deep/c.rs", "c"), ("srcs.rs", "d")]);
        let files = list(&["a.rs", "src/b.rs", "src/deep/c.rs", "srcs.rs"]);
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
    fn forgetting_a_folder_in_a_sorted_list_lets_go_of_just_what_is_under_it() {
        let names = [
            "a", "a.rs", "a-b/c.rs", "a/b.rs", "a/b/c.rs", "a/b/c/d.rs", "a/bc.rs", "a/b.d/e.rs", "a/c.rs", "ab/c.rs", "b.rs",
        ];
        let contents: Vec<(&str, &str)> = names.iter().map(|name| (*name, "x")).collect();
        let folder = TempProject::new(&contents.iter().filter(|(name, _)| *name != "a").copied().collect::<Vec<_>>());
        let files = Arc::new(crate::project::walk(&folder.root));
        assert!(is_sorted(&files));
        let candidates = ["", "a", "a/b", "a/b/c", "a/b.d", "a-b", "ab", "b.rs", "a/b/c/d.rs", "z", "a/z", "a/b/"];
        for path in candidates {
            let cache = TextCache::new(DEFAULT_CAP_BYTES, Duration::ZERO);
            cache.fill(&folder.root, &files, || false);
            cache.forget(&[folder.root.join(path)]);
            let state = cache.state();
            let kept: Vec<&Path> = files.iter().zip(&state.folders[&folder.root].slots).filter(|(_, slot)| slot.is_kept()).map(|(file, _)| file.as_path()).collect();
            let expected: Vec<&Path> = files.iter().filter(|file| !file.starts_with(path)).map(PathBuf::as_path).collect();
            assert_eq!(kept, expected, "forgetting {path:?}");
        }
    }

    #[test]
    fn forgetting_a_listed_file_lets_go_of_what_is_under_its_name_too() {
        // The list is behind the disk: it has the file, and what is in the
        // folder made in its place since.
        let folder = TempProject::new(&[("a/b.rs", "old"), ("c.rs", "c")]);
        let files = list(&["a", "a/b.rs", "c.rs"]);
        let cache = TextCache::new(DEFAULT_CAP_BYTES, Duration::ZERO);
        cache.set_watched(&folder.root, true);
        assert_eq!(texts(&cache, &folder.root, &files)[1], Some("old".into()));
        cache.forget(&[folder.path("a")]);
        folder.write("a/b.rs", "new");
        assert_eq!(texts(&cache, &folder.root, &files)[1], Some("new".into()));
        // Written in place, a file has nothing under it to let go of.
        cache.forget_written(&[folder.path("a")]);
        assert_eq!(cache.held().files, 2);
    }

    #[test]
    fn what_is_kept_follows_the_folder_to_its_next_list() {
        let folder = TempProject::new(&[("a.rs", "a"), ("b/c.rs", "c"), ("d.rs", "d")]);
        let first = list(&["a.rs", "b/c.rs", "d.rs"]);
        let cache = TextCache::new(DEFAULT_CAP_BYTES, Duration::ZERO);
        cache.fill(&folder.root, &first, || false);
        let kept = cache.reader(&folder.root, &first).text(2).unwrap();

        // A file made, and one removed: what is kept of the others is
        // still used, from the new list's places.
        folder.write("b/a.rs", "new");
        fs::remove_file(folder.path("a.rs")).unwrap();
        let second = list(&["b/a.rs", "b/c.rs", "d.rs"]);
        assert_eq!(cache.held().files, 3);
        assert_eq!(texts(&cache, &folder.root, &second), [Some("new".into()), Some("c".into()), Some("d".into())]);
        assert_eq!(cache.reader(&folder.root, &second).text(2).unwrap().as_ptr(), kept.as_ptr());
        assert_eq!(cache.held().files, 3);

        // Forgetting goes by the list now in use, as does a list that is
        // not in the listing's order.
        cache.forget(&[folder.path("b")]);
        assert_eq!(cache.held().files, 1);
        let unordered = list(&["d.rs", "b/c.rs", "b/a.rs"]);
        assert_eq!(texts(&cache, &folder.root, &unordered), [Some("d".into()), Some("c".into()), Some("new".into())]);
        assert_eq!(cache.reader(&folder.root, &unordered).text(0).unwrap().as_ptr(), kept.as_ptr());
        cache.forget(&[folder.path("b/c.rs")]);
        assert_eq!(cache.held().files, 2);
        folder.write("d.rs", "changed");
        assert_eq!(texts(&cache, &folder.root, &second), [Some("new".into()), Some("c".into()), Some("changed".into())]);
    }

    #[test]
    fn a_piece_goes_once_none_of_its_files_is_kept() {
        let names: Vec<String> = (0..10).map(|file| format!("file_{file}.rs")).collect();
        let contents: Vec<(&str, &str)> = names.iter().map(|name| (name.as_str(), "ten bytes.")).collect();
        let folder = TempProject::new(&contents);
        let files: Arc<Vec<PathBuf>> = Arc::new(names.iter().map(PathBuf::from).collect());
        let cache = TextCache::new(DEFAULT_CAP_BYTES, Duration::ZERO);
        cache.fill(&folder.root, &files, || false);
        assert_eq!(cache.held().bytes, 10 * (SLOT_COST + 10));
        // The piece stays while one of its files is kept, and is counted
        // whole.
        cache.forget(&names[..9].iter().map(|name| folder.path(name)).collect::<Vec<_>>());
        assert_eq!(cache.held().bytes, SLOT_COST + 100);
        cache.forget(&[folder.path(&names[9])]);
        assert_eq!(cache.held(), Held::default());
        // Read again, all into one piece.
        assert_eq!(texts(&cache, &folder.root, &files)[3].as_deref(), Some("ten bytes."));
        assert_eq!(cache.held().bytes, 10 * (SLOT_COST + 10));
    }

    #[test]
    fn under_a_watcher_kept_text_is_used_without_asking_the_disk() {
        let folder = TempProject::new(&[("a.rs", "one")]);
        let files = list(&["a.rs"]);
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

    #[test]
    fn when_rounds_of_watching_run_out_every_text_is_checked() {
        let folder = TempProject::new(&[("a.rs", "one")]);
        let files = list(&["a.rs"]);
        let cache = TextCache::new(DEFAULT_CAP_BYTES, Duration::ZERO);
        cache.rounds.store(u32::MAX - 1, Ordering::SeqCst);
        cache.set_watched(&folder.root, true);
        assert!(cache.is_watched(&folder.root));
        cache.set_watched(&folder.root, true);
        assert!(!cache.is_watched(&folder.root));
        assert_eq!(texts(&cache, &folder.root, &files)[0].as_deref(), Some("one"));
        folder.write("a.rs", "two");
        assert_eq!(texts(&cache, &folder.root, &files)[0].as_deref(), Some("two"));
    }
}
