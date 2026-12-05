//! Changes made to the open folder's files by something else: git, a build,
//! another editor, the assistant's commands.
//!
//! The folder is watched (see `crate::watcher`), and each batch of changes
//! the system tells of is followed here: open tabs whose file changed are
//! read again unless they have unsaved changes, the list of files takes in
//! what was made, removed or renamed without the folder being listed again,
//! and git is asked what it says of the files once per batch, not once per
//! file. Then `ProjectEvent::ChangedOnDisk` tells everyone else which files
//! changed.
//!
//! Where no watcher runs, the workspace looks at the disk every little while
//! instead, as it did before there was one.

use std::ops::Range;

use futures::StreamExt;

use super::*;
use crate::watcher::{Batch, Change, Now, Watcher};

/// Past this many changes in one batch, listing the whole folder again is
/// cheaper than following each change: a checkout of another branch, say.
const MAX_FOLLOWED_CHANGES: usize = 1000;

/// Which files changed on disk, for whatever keeps something of their
/// contents: a cache of their text, for one.
#[derive(Debug, Default, PartialEq)]
pub struct DiskChanges {
    /// The files, and folders, under the open folder that were written,
    /// made, removed or renamed, as absolute paths; what `.gitignore`
    /// excludes is not among them. A folder stands for everything in it.
    pub paths: Vec<PathBuf>,
    /// The system lost track: anything may have changed, and whatever is
    /// kept of any file is to be forgotten.
    pub everything: bool,
}

/// The folders whose files are being listed off the main thread, each
/// with the number of its latest listing. Only the latest answer for a
/// folder is taken, and only if nothing changed in the folder since that
/// listing began: a listing that read the disk before a change the
/// watcher has told of since would put back what the change took away.
#[derive(Default)]
pub(super) struct Listings {
    next: u64,
    pending: HashMap<PathBuf, u64>,
}

/// The watcher of the open folder, and the work that follows what it tells.
pub(super) struct Watching {
    /// The folder watched, as the search's cache of text knows it.
    root: PathBuf,
    /// Absent until the watcher has started, off the main thread.
    watcher: Option<Watcher>,
    _receiving: Task<()>,
    /// Git being asked what it says of the files, and whether it is to be
    /// asked again when it has answered: something changed meanwhile.
    asking_git: Option<Task<()>>,
    ask_git_again: bool,
    /// A commit or a checkout may have moved what the tabs are compared with.
    heads_moved: bool,
    /// The folder is to be listed again once the listing under way is
    /// done: it may have missed what changed meanwhile.
    relist: bool,
    _relisting: gpui::Subscription,
}

impl Drop for Watching {
    fn drop(&mut self) {
        // Nobody tells the cache of changes any more: its texts of the
        // folder are checked against the disk again before they are used.
        if self.watcher.is_some() {
            crate::search::text_cache().set_watched(&self.root, false);
        }
    }
}

/// Lets tests have a watcher: elsewhere in them the folder is left alone,
/// so that nothing outside a test's control can change what it sees.
#[cfg(test)]
pub struct WatchInTests;

#[cfg(test)]
impl gpui::Global for WatchInTests {}

#[cfg(test)]
fn watching_wanted(cx: &App) -> bool {
    cx.has_global::<WatchInTests>()
}

/// `GECKON_NO_WATCHER` turns the watcher off, leaving the window to look
/// at the disk every two seconds as it did before.
#[cfg(not(test))]
fn watching_wanted(_: &App) -> bool {
    std::env::var_os("GECKON_NO_WATCHER").is_none()
}

impl Project {
    /// Whether the system tells of changes to the open folder's files, so
    /// that nobody needs to look for them. False until the watcher has
    /// started, and for good if it could not.
    pub fn is_watched(&self) -> bool {
        self.watching.as_ref().is_some_and(|watching| watching.watcher.is_some())
    }

    /// Has the watcher hand over what the system has told it so far.
    #[cfg(test)]
    pub fn flush_watcher(&self) {
        if let Some(watcher) = self.watching.as_ref().and_then(|watching| watching.watcher.as_ref()) {
            watcher.flush();
        }
    }

    /// Starts watching the open folder, in place of any folder watched before.
    pub(super) fn watch(&mut self, cx: &mut Context<Self>) {
        // The new watcher tells of every change from this moment, though
        // it starts a little later: whatever is listed from now on, and
        // whatever the watcher before had not told of yet, misses nothing.
        let since = crate::watcher::current_event();
        self.watching = None;
        // The numbers go on rising: a listing begun before is never taken
        // for one begun after.
        self.listings.pending.clear();
        let Some(root) = self.root.clone().filter(|_| watching_wanted(cx)) else {
            return;
        };
        let (sender, mut batches) = futures::channel::mpsc::unbounded();
        let watched = root.clone();
        let started = cx.background_spawn(async move {
            Watcher::start_since(&watched.clone(), Some(since), move |batch: Batch| {
                // The search's cache of text lets go of what changed here,
                // on the watcher's thread, so that a search started a
                // moment later never gets the old text, however busy the
                // main thread is.
                forget_kept_text(crate::search::text_cache(), &watched, &batch);
                sender.unbounded_send(batch).ok();
            })
        });
        let receiving = cx.spawn(async move |this, cx| {
            let Ok(watcher) = started.await else {
                // Without a watcher the window keeps looking, as before.
                return;
            };
            let kept = this.update(cx, |this, _| {
                if let Some(watching) = &mut this.watching {
                    watching.watcher = Some(watcher);
                    // From now on every change is told, so what the cache
                    // keeps of the folder can be used without asking the
                    // disk, once each text has been checked one more time.
                    crate::search::text_cache().set_watched(&watching.root, true);
                }
            });
            if kept.is_err() {
                return;
            }
            while let Some(mut batch) = batches.next().await {
                // Whatever else has come meanwhile is followed in the same go.
                while let Ok(more) = batches.try_recv() {
                    batch.merge(more);
                }
                if this.update(cx, |this, cx| this.outside_changes(batch, cx)).is_err() {
                    break;
                }
            }
        });
        // A listing that ends lets the one that waited for it begin.
        let relisting = cx.observe_self(|this, cx| {
            if this.indexing.is_none() && this.watching.as_mut().is_some_and(|watching| std::mem::take(&mut watching.relist)) {
                this.reindex(cx);
            }
        });
        self.watching = Some(Watching {
            root: self.root.clone().unwrap_or_default(),
            watcher: None,
            _receiving: receiving,
            asking_git: None,
            ask_git_again: false,
            heads_moved: false,
            relist: false,
            _relisting: relisting,
        });
    }

    /// Follows one batch of changes the watcher told of.
    ///
    /// The search's cache of text has already been told, on the watcher's
    /// thread; see `forget_kept_text`.
    fn outside_changes(&mut self, batch: Batch, cx: &mut Context<Self>) {
        crate::frame_log::count("on.outside-changes");
        let Some(root) = self.root.clone() else {
            return;
        };
        if batch.restart {
            // A folder the system was told to leave out is no longer
            // ignored: a new watcher is told of everything listed now.
            self.watch(cx);
        }
        if batch.rescan {
            self.read_tabs_again(cx);
            self.relist(cx);
            self.ask_git(true, cx);
            cx.emit(ProjectEvent::FilesChanged);
            cx.emit(ProjectEvent::ChangedOnDisk(Arc::new(DiskChanges { paths: Vec::new(), everything: true })));
            self.changed(cx);
            return;
        }
        let mut paths: Vec<PathBuf> = batch.changes.iter().map(|change| root.join(&change.path)).collect();
        let mut changed = false;
        if !paths.is_empty() {
            let touched: HashSet<&Path> = paths.iter().map(PathBuf::as_path).collect();
            for editor in self.tabs.clone() {
                let under = editor.read(cx).buffer().path().is_some_and(|path| path.ancestors().any(|path| touched.contains(path)));
                if under {
                    changed |= self.read_again(&editor, cx);
                }
            }
        }

        let relist = batch.rules || batch.linked || batch.changes.len() > MAX_FOLLOWED_CHANGES || self.indexing.is_some();
        let listed = if relist {
            // The rules of what is listed changed, there is too much to
            // follow, or a listing is under way that may miss some of it:
            // the folder is listed again, git asked with it.
            self.relist(cx);
            true
        } else {
            // A folder being listed in which something changed since is
            // listed again: the listing under way may have read it before.
            let mut to_list: Vec<PathBuf> = self
                .listings
                .pending
                .keys()
                .filter(|folder| batch.changes.iter().any(|change| change.path.starts_with(folder) || folder.starts_with(&change.path)))
                .cloned()
                .collect();
            let mut followed = follow(&mut self.files, &batch.changes);
            let by_another_name = gone_by_another_name(&self.files, &root, &batch.changes);
            if !by_another_name.is_empty() {
                Arc::make_mut(&mut self.files).retain(|file| !by_another_name.contains(file));
                followed.removed.extend(by_another_name);
            }
            paths.extend(followed.removed.iter().map(|file| root.join(file)));
            let listed = followed.added || !followed.removed.is_empty() || !followed.to_list.is_empty();
            for folder in followed.to_list {
                if !to_list.contains(&folder) {
                    to_list.push(folder);
                }
            }
            self.list_folders(to_list, cx);
            listed
        };
        if listed || batch.tree {
            changed = true;
            cx.emit(ProjectEvent::FilesChanged);
        }
        if batch.git || (!relist && !batch.changes.is_empty()) {
            self.ask_git(batch.git, cx);
        }
        if !paths.is_empty() {
            cx.emit(ProjectEvent::ChangedOnDisk(Arc::new(DiskChanges { paths, everything: false })));
        }
        if changed {
            self.changed(cx);
        }
    }

    /// Lists the folder again, or if a listing is under way, once more
    /// when it is done. So a long burst of changes keeps at most one
    /// listing going, and one waiting.
    fn relist(&mut self, cx: &mut Context<Self>) {
        // The whole listing takes in whatever the folders being listed hold.
        self.listings.pending.clear();
        match &mut self.watching {
            Some(watching) if self.indexing.is_some() => watching.relist = true,
            _ => self.reindex(cx),
        }
    }

    /// Reads the files of open tabs again that something else wrote to,
    /// unless they have unsaved changes.
    pub fn read_tabs_again(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        for editor in self.tabs.clone() {
            changed |= self.read_again(&editor, cx);
        }
        if changed {
            self.changed(cx);
        }
    }

    /// Reads a tab's file again if something else wrote to it and the tab
    /// has no unsaved changes, which are never overwritten by what is on
    /// disk. Says whether the tab took anything in.
    pub(super) fn read_again(&self, editor: &Entity<Editor>, cx: &mut Context<Self>) -> bool {
        let buffer = editor.read(cx).buffer();
        let Some(path) = buffer.path().map(Path::to_path_buf) else {
            return false;
        };
        if buffer.is_dirty() {
            return false;
        }
        let seen = crate::buffer::OnDisk::of(&path);
        let Ok(on_disk) = std::fs::read_to_string(&path) else {
            // What cannot be read is not asked about again until it
            // changes once more.
            if buffer.changed_on_disk() {
                editor.update(cx, |editor, _| editor.seen_on_disk(seen));
                return true;
            }
            return false;
        };
        if on_disk != buffer.text() {
            if let Ok(fresh) = Buffer::open(&path) {
                editor.update(cx, |editor, cx| editor.reload(fresh, cx));
                return true;
            }
        } else if buffer.changed_on_disk() {
            // Written to, and to the same effect: nothing to read again
            // the next time someone looks.
            editor.update(cx, |editor, _| editor.seen_on_disk(seen));
            return true;
        }
        false
    }

    /// Lists the files of folders that were made or moved in, off the main
    /// thread, and puts them in the list.
    fn list_folders(&mut self, folders: Vec<PathBuf>, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone().filter(|_| !folders.is_empty()) else {
            return;
        };
        let folders: Vec<(PathBuf, u64)> = folders
            .into_iter()
            .map(|folder| {
                self.listings.next += 1;
                self.listings.pending.insert(folder.clone(), self.listings.next);
                (folder, self.listings.next)
            })
            .collect();
        let listing_root = root.clone();
        let listed = cx.background_spawn(async move {
            folders
                .into_iter()
                .map(|(folder, number)| {
                    // A folder that has become a file meanwhile lists as
                    // the file itself, by an empty name: it is told of
                    // apart, as a file.
                    let files: Vec<PathBuf> =
                        walk(&root.join(&folder)).into_iter().filter(|file| !file.as_os_str().is_empty()).map(|file| folder.join(file)).collect();
                    (folder, number, files)
                })
                .collect::<Vec<_>>()
        });
        cx.spawn(async move |this, cx| {
            let listed = listed.await;
            this.update(cx, |this, cx| {
                // Another folder may have been opened meanwhile.
                if this.root.as_ref() != Some(&listing_root) {
                    return;
                }
                let mut changed = false;
                for (folder, number, found) in listed {
                    if this.listings.pending.get(&folder) != Some(&number) {
                        continue;
                    }
                    this.listings.pending.remove(&folder);
                    let files = Arc::make_mut(&mut this.files);
                    let at = under(files, &folder);
                    if files[at.clone()] != found[..] {
                        files.splice(at, found);
                        changed = true;
                    }
                }
                if changed {
                    this.changed(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Asks git what it says of the files, unless it is being asked
    /// already, in which case it is asked once more when it has answered.
    /// So a burst of changes costs a few runs of git, not one a file.
    fn ask_git(&mut self, heads_moved: bool, cx: &mut Context<Self>) {
        let (Some(root), Some(watching)) = (self.root.clone(), self.watching.as_mut()) else {
            return;
        };
        watching.heads_moved |= heads_moved;
        if watching.asking_git.is_some() {
            watching.ask_git_again = true;
            return;
        }
        watching.asking_git = Some(cx.spawn(async move |this, cx| {
            loop {
                let root = root.clone();
                let said = cx.background_spawn(async move { git::snapshot(&root) }).await;
                let again = this.update(cx, |this, cx| {
                    this.take_git(said, cx);
                    let Some(watching) = this.watching.as_mut() else {
                        return false;
                    };
                    if std::mem::take(&mut watching.heads_moved) {
                        for editor in this.tabs.clone() {
                            this.load_git_base(&editor, cx);
                        }
                    }
                    let Some(watching) = this.watching.as_mut() else {
                        return false;
                    };
                    if std::mem::take(&mut watching.ask_git_again) {
                        return true;
                    }
                    watching.asking_git = None;
                    false
                });
                if !again.unwrap_or(false) {
                    break;
                }
            }
        }));
    }

    /// Takes in what git says of the files, if it is news.
    fn take_git(&mut self, git: git::Snapshot, cx: &mut Context<Self>) {
        if self.git == git {
            return;
        }
        self.changed_folders = git.files.keys().flat_map(|path| path.ancestors().skip(1)).map(Path::to_path_buf).collect();
        self.git = git;
        for editor in self.tabs.clone() {
            self.mark_conflicts(&editor, cx);
        }
        self.changed(cx);
    }
}

/// The entries of the sorted list `files` that are inside `folder`. Paths
/// sort part by part, so these follow one another, right after the folder.
fn under(files: &[PathBuf], folder: &Path) -> Range<usize> {
    let start = files.partition_point(|file| file.as_path() <= folder);
    start..start + files[start..].partition_point(|file| file.starts_with(folder))
}

/// What following a batch did to the list of files.
#[derive(Debug, Default, PartialEq)]
struct Followed {
    /// The files taken off it.
    removed: Vec<PathBuf>,
    /// Whether files were put on it.
    added: bool,
    /// The folders whose files are to be listed: new ones, and ones moved
    /// in, whose files the system does not tell of one by one.
    to_list: Vec<PathBuf>,
}

/// Brings the sorted list of files in line with what changed. The list is
/// copied only if it changes and someone else holds it.
fn follow(files: &mut Arc<Vec<PathBuf>>, changes: &[Change]) -> Followed {
    let mut followed = Followed::default();
    // Folders before what is in them, so that what is made inside a new
    // one is listed with it rather than one by one.
    let mut changes: Vec<&Change> = changes.iter().collect();
    changes.sort_by(|a, b| a.path.cmp(&b.path));
    for change in changes {
        let path = change.path.as_path();
        if followed.to_list.iter().any(|folder| path.starts_with(folder)) {
            continue;
        }
        let listed = files.binary_search_by(|file| file.as_path().cmp(path));
        let inside = under(files, path);
        // A file that was a folder, or the other way round, takes the
        // place of what was there.
        if change.now != Now::Folder && !inside.is_empty() {
            followed.removed.extend(Arc::make_mut(files).drain(inside.clone()));
        }
        match (change.now, listed) {
            (Now::File, Err(at)) => {
                Arc::make_mut(files).insert(at, path.to_path_buf());
                followed.added = true;
            }
            (Now::Folder | Now::Gone, Ok(at)) => followed.removed.push(Arc::make_mut(files).remove(at)),
            _ => {}
        }
        if change.now == Now::Folder && (change.moved || inside.is_empty()) {
            followed.to_list.push(path.to_path_buf());
        }
    }
    followed
}

/// The listed files that were removed through another spelling of their
/// name: on most Macs "README.md" goes when "readme.md" is removed, and
/// the system tells of the name it was removed by. Only capitals are
/// looked at, and each file is asked about before it is taken off.
fn gone_by_another_name(files: &[PathBuf], root: &Path, changes: &[Change]) -> Vec<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut gone = Vec::new();
    for change in changes.iter().filter(|change| change.now == Now::Gone) {
        let name = change.path.as_os_str().as_bytes();
        // Comparing the bytes alone, the length first, keeps a look
        // through a hundred thousand files to a fraction of a millisecond.
        let others = files.iter().filter(|file| {
            let file = file.as_os_str().as_bytes();
            file.len() == name.len() && file != name && file.eq_ignore_ascii_case(name)
        });
        for other in others {
            if std::fs::symlink_metadata(root.join(other)).is_err() && !gone.contains(other) {
                gone.push(other.clone());
            }
        }
    }
    gone
}

/// Lets the search's cache of text go of whatever `batch` says changed
/// under `root`; of all of the folder if the system lost track.
fn forget_kept_text(cache: &crate::search::TextCache, root: &Path, batch: &Batch) {
    if batch.restart {
        // The watcher no longer hears of every listed file: until a new
        // one runs, every kept text is checked against the disk.
        cache.set_watched(root, false);
    } else if batch.rules || batch.linked {
        // While a file was ignored the watcher did not tell of what was
        // written to it, and now it may be listed again; a file of more
        // than one name may have been told of by another of them.
        cache.check_again(root);
    }
    if batch.rescan {
        cache.forget(&[root.to_path_buf()]);
    } else if !batch.changes.is_empty() {
        // A file written in place cannot have had anything kept inside
        // it; anything else may have.
        let (written, moved): (Vec<&Change>, Vec<&Change>) = batch.changes.iter().partition(|change| change.now == Now::File && !change.moved);
        for (changes, inside) in [(written, false), (moved, true)] {
            let paths: Vec<PathBuf> = changes.iter().map(|change| root.join(&change.path)).collect();
            match (paths.is_empty(), inside) {
                (true, _) => {}
                (false, true) => cache.forget(&paths),
                (false, false) => cache.forget_written(&paths),
            }
        }
    }
}

#[cfg(test)]
mod stress;

#[cfg(test)]
mod tests {
    use super::*;

    fn list(paths: &[&str]) -> Arc<Vec<PathBuf>> {
        Arc::new(paths.iter().map(PathBuf::from).collect())
    }

    fn change(path: &str, now: Now, moved: bool) -> Change {
        Change { path: PathBuf::from(path), now, moved }
    }

    #[test]
    fn the_list_of_files_follows_what_was_made_and_removed() {
        let mut files = list(&["a.rs", "b/c.rs", "b/d/e.rs", "b.rs", "f/g.rs"]);
        let held = files.clone();
        let followed = follow(
            &mut files,
            &[
                change("b/c.rs", Now::Gone, true),
                change("b/new.rs", Now::File, true),
                // Only written to: nothing to do.
                change("a.rs", Now::File, false),
                change("f", Now::Gone, true),
            ],
        );
        assert_eq!(files, list(&["a.rs", "b/d/e.rs", "b/new.rs", "b.rs"]));
        assert_eq!(followed, Followed { removed: vec!["b/c.rs".into(), "f/g.rs".into()], added: true, to_list: vec![] });
        // Whoever held the list before still has it as it was.
        assert_eq!(held.len(), 5);

        // A new folder is listed as a whole, what is in it included.
        let followed = follow(&mut files, &[change("n/m.rs", Now::File, true), change("n", Now::Folder, true), change("b", Now::Folder, false)]);
        assert_eq!(followed.to_list, [PathBuf::from("n")]);
        assert!(!followed.added);
        // A file in place of a folder, and the other way round.
        let followed = follow(&mut files, &[change("b/d", Now::File, true), change("a.rs", Now::Folder, true)]);
        assert_eq!(files, list(&["b/d", "b/new.rs", "b.rs"]));
        assert_eq!(followed.removed, [PathBuf::from("a.rs"), PathBuf::from("b/d/e.rs")]);
        assert_eq!(followed.to_list, [PathBuf::from("a.rs")]);
    }

    #[test]
    fn what_is_inside_a_folder_is_found_in_the_sorted_list() {
        let mut files: Vec<PathBuf> = ["a", "a/b", "a/b/c", "a/b.rs", "a/bc", "a/b/d"].iter().map(PathBuf::from).collect();
        files.sort();
        assert_eq!(&files[under(&files, Path::new("a/b"))], [PathBuf::from("a/b/c"), PathBuf::from("a/b/d")]);
        assert!(under(&files, Path::new("z")).is_empty());
    }

    #[test]
    fn the_watcher_lets_the_search_cache_go_of_what_changed() {
        use crate::project::testing::TempProject;
        use crate::search::TextCache;
        use crate::search::cache::DEFAULT_CAP_BYTES;
        use std::time::{Duration, Instant};

        let folder = TempProject::new(&[("a.rs", "one"), ("sub/b.rs", "two")]);
        let files = Arc::new(vec![PathBuf::from("a.rs"), PathBuf::from("sub/b.rs")]);
        let cache = Arc::new(TextCache::new(DEFAULT_CAP_BYTES, Duration::ZERO));
        let watcher = Watcher::start_with(&folder.root, {
            let (cache, root) = (cache.clone(), folder.root.clone());
            move |batch: Batch| forget_kept_text(&cache, &root, &batch)
        })
        .unwrap();
        // The system may still tell of the files made just before the
        // watcher started, late on a slow machine; that has to be over
        // before anything is kept, or it would let go of the wrong file.
        for _ in 0..3 {
            watcher.flush();
            std::thread::sleep(Duration::from_millis(100));
        }
        cache.set_watched(&folder.root, true);
        cache.fill(&folder.root, &files, || false);
        assert_eq!(cache.held().files, 2);

        // Written by another program: the watcher's own thread lets go of
        // the file, and the next search reads what is on disk now. While
        // watched, what is kept is not checked against the disk, so only
        // the watcher telling the cache can bring the new text.
        folder.write("a.rs", "three");
        let start = Instant::now();
        while cache.reader(&folder.root, &files).text(0).as_deref() != Some("three") {
            watcher.flush();
            assert!(start.elapsed() < Duration::from_secs(5), "the cache was never told");
            std::thread::sleep(Duration::from_millis(1));
        }

        // When the system has lost track, the whole folder goes.
        cache.fill(&folder.root, &files, || false);
        forget_kept_text(&cache, &folder.root, &Batch { rescan: true, ..Batch::default() });
        assert_eq!(cache.held().files, 0);
    }

    #[gpui::test(iterations = 30)]
    fn a_folder_listed_while_its_files_change_is_listed_as_it_ends_up(cx: &mut gpui::TestAppContext) {
        use crate::project::testing::TempProject;
        let folder = TempProject::new(&[("a.rs", "")]);
        let project = cx.new(|_| Project::new());
        project.update(cx, |project, cx| project.set_root(&folder.root, cx).unwrap());
        cx.run_until_parked();
        let files = |cx: &mut gpui::TestAppContext| project.read_with(cx, |project, _| project.files.iter().map(|file| file.display().to_string()).collect::<Vec<_>>());
        assert_eq!(files(cx), ["a.rs"]);

        // A folder is moved in, and its files are listed off the main
        // thread. Meanwhile, at a moment of the executor's choosing, one
        // of them goes, another comes, and the watcher tells of both.
        folder.write("n/x.rs", "");
        folder.write("n/y.rs", "");
        project.update(cx, |project, cx| project.outside_changes(Batch { changes: vec![change("n", Now::Folder, true)], ..Batch::default() }, cx));
        let (root, changing) = (folder.root.clone(), project.downgrade());
        cx.spawn(|mut cx| async move {
            std::fs::remove_file(root.join("n/x.rs")).unwrap();
            std::fs::write(root.join("n/z.rs"), "").unwrap();
            let told = Batch { changes: vec![change("n/x.rs", Now::Gone, true), change("n/z.rs", Now::File, true)], ..Batch::default() };
            changing.update(&mut cx, |project, cx| project.outside_changes(told, cx)).unwrap();
        })
        .detach();
        cx.run_until_parked();
        assert_eq!(files(cx), ["a.rs", "n/y.rs", "n/z.rs"]);
    }

    #[gpui::test]
    fn a_file_removed_through_its_name_in_other_capitals_leaves_the_list(cx: &mut gpui::TestAppContext) {
        use crate::project::testing::TempProject;
        let folder = TempProject::new(&[("README.md", ""), ("sub/Main.rs", "")]);
        let project = cx.new(|_| Project::new());
        project.update(cx, |project, cx| project.set_root(&folder.root, cx).unwrap());
        cx.run_until_parked();
        // On a disk that tells capitals apart, there is nothing to remove.
        let Ok(()) = std::fs::remove_file(folder.path("readme.md")) else {
            return;
        };
        std::fs::remove_file(folder.path("sub/main.rs")).unwrap();
        let told = Batch { changes: vec![change("readme.md", Now::Gone, true), change("sub/main.rs", Now::Gone, true)], ..Batch::default() };
        project.update(cx, |project, cx| project.outside_changes(told, cx));
        cx.run_until_parked();
        assert!(project.read_with(cx, |project, _| project.files.is_empty()));
    }

    #[test]
    fn a_file_written_through_another_of_its_names_is_read_again() {
        use crate::project::testing::TempProject;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::{Duration, Instant};
        let folder = TempProject::new(&[("a.rs", "one")]);
        let cache = Arc::new(watched_cache(&folder));
        let marks = Arc::new(AtomicUsize::new(0));
        let watcher = Watcher::start_with(&folder.root, {
            let (cache, root, marks) = (cache.clone(), folder.root.clone(), marks.clone());
            move |batch: Batch| {
                forget_kept_text(&cache, &root, &batch);
                if batch.changes.iter().any(|change| change.path.to_string_lossy().starts_with("mark")) {
                    marks.fetch_add(1, Ordering::SeqCst);
                }
            }
        })
        .unwrap();
        let settle = |mark: usize| {
            folder.write(&format!("mark{mark}"), "");
            let start = Instant::now();
            while marks.load(Ordering::SeqCst) < mark {
                watcher.flush();
                assert!(start.elapsed() < Duration::from_secs(5), "the watcher never told of mark {mark}");
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        std::fs::hard_link(folder.path("a.rs"), folder.path("b.rs")).unwrap();
        settle(1);
        assert_eq!(text_of(&cache, &folder, "a.rs").as_deref(), Some("one"));
        assert_eq!(text_of(&cache, &folder, "b.rs").as_deref(), Some("one"));
        // Written through one name, the file is changed under both.
        std::fs::write(folder.path("b.rs"), "two").unwrap();
        settle(2);
        assert_eq!(text_of(&cache, &folder, "a.rs").as_deref(), Some("two"));
        std::fs::write(folder.path("a.rs"), "six").unwrap();
        settle(3);
        assert_eq!(text_of(&cache, &folder, "b.rs").as_deref(), Some("six"));
    }

    /// A cache that a watcher keeps current, as the window's is, and a
    /// way to read one file through it as a search would.
    fn watched_cache(folder: &crate::project::testing::TempProject) -> crate::search::TextCache {
        let cache = crate::search::TextCache::new(crate::search::cache::DEFAULT_CAP_BYTES, std::time::Duration::ZERO);
        cache.set_watched(&folder.root, true);
        cache
    }

    fn text_of(cache: &crate::search::TextCache, folder: &crate::project::testing::TempProject, path: &str) -> Option<String> {
        let files = Arc::new(vec![PathBuf::from(path)]);
        cache.reader(&folder.root, &files).text(0).map(|text| text.to_string())
    }

    #[test]
    fn a_file_written_while_it_was_ignored_is_read_again_when_the_rules_change() {
        use crate::project::testing::TempProject;
        let folder = TempProject::new(&[(".gitignore", ""), ("a.rs", "one")]);
        let cache = watched_cache(&folder);
        assert_eq!(text_of(&cache, &folder, "a.rs").as_deref(), Some("one"));
        // Ignored for a while, during which the watcher does not tell of
        // what is written to it; then listed again.
        folder.write(".gitignore", "a.rs\n");
        folder.write("a.rs", "two");
        folder.write(".gitignore", "");
        forget_kept_text(&cache, &folder.root, &Batch { rules: true, changes: vec![change(".gitignore", Now::File, false)], ..Batch::default() });
        assert_eq!(text_of(&cache, &folder, "a.rs").as_deref(), Some("two"));
        // Checked once, it is trusted again.
        assert!(cache.is_watched(&folder.root));
    }

    #[gpui::test]
    fn a_file_of_more_than_one_name_has_the_folder_listed_again(cx: &mut gpui::TestAppContext) {
        use crate::project::testing::TempProject;
        let folder = TempProject::new(&[("a.rs", "one"), ("sub/b.rs", "")]);
        let project = cx.new(|_| Project::new());
        project.update(cx, |project, cx| project.set_root(&folder.root, cx).unwrap());
        cx.run_until_parked();
        let cache = watched_cache(&folder);
        assert_eq!(text_of(&cache, &folder, "a.rs").as_deref(), Some("one"));
        // Removed and written by names the system did not tell of.
        std::fs::remove_file(folder.path("sub/b.rs")).unwrap();
        folder.write("a.rs", "two");
        let told = Batch { linked: true, changes: vec![change("c.rs", Now::File, false)], ..Batch::default() };
        forget_kept_text(&cache, &folder.root, &told);
        project.update(cx, |project, cx| project.outside_changes(told, cx));
        cx.run_until_parked();
        assert_eq!(project.read_with(cx, |project, _| project.files.clone()), Arc::new(vec![PathBuf::from("a.rs")]));
        assert_eq!(text_of(&cache, &folder, "a.rs").as_deref(), Some("two"));
    }

    #[gpui::test]
    fn a_listing_begun_before_a_new_watcher_is_not_taken_for_a_later_one(cx: &mut gpui::TestAppContext) {
        use crate::project::testing::TempProject;
        let folder = TempProject::new(&[("sub/a.rs", "")]);
        let project = cx.new(|_| Project::new());
        project.update(cx, |project, cx| project.set_root(&folder.root, cx).unwrap());
        cx.run_until_parked();
        project.update(cx, |project, cx| {
            project.list_folders(vec![PathBuf::from("sub")], cx);
            let first = project.listings.pending[Path::new("sub")];
            project.watch(cx);
            project.list_folders(vec![PathBuf::from("sub")], cx);
            assert!(project.listings.pending[Path::new("sub")] > first);
        });
    }

    #[test]
    fn a_watcher_that_no_longer_hears_of_everything_is_not_trusted() {
        use crate::project::testing::TempProject;
        let folder = TempProject::new(&[("target/a.rs", "one")]);
        let cache = watched_cache(&folder);
        assert_eq!(text_of(&cache, &folder, "target/a.rs").as_deref(), Some("one"));
        forget_kept_text(&cache, &folder.root, &Batch { rules: true, restart: true, ..Batch::default() });
        assert!(!cache.is_watched(&folder.root));
        folder.write("target/a.rs", "two");
        assert_eq!(text_of(&cache, &folder, "target/a.rs").as_deref(), Some("two"));
    }

    #[test]
    fn what_is_kept_inside_a_folder_goes_with_it_whatever_else_was_kept_by_its_name() {
        use crate::project::testing::TempProject;
        let folder = TempProject::new(&[("a", "a file")]);
        // Kept as a file before the folder was watched, and then made a
        // folder: what was kept of the file stays, out of date, as nobody
        // asks for it again.
        let cache = crate::search::TextCache::new(crate::search::cache::DEFAULT_CAP_BYTES, std::time::Duration::ZERO);
        assert_eq!(text_of(&cache, &folder, "a").as_deref(), Some("a file"));
        std::fs::remove_file(folder.path("a")).unwrap();
        folder.write("a/b.rs", "one");
        cache.set_watched(&folder.root, true);
        assert_eq!(text_of(&cache, &folder, "a/b.rs").as_deref(), Some("one"));
        // The folder is moved away and another moved in by the same name,
        // which the system tells as one change to the folder.
        std::fs::rename(folder.path("a"), folder.path("gone")).unwrap();
        folder.write("c/b.rs", "two");
        std::fs::rename(folder.path("c"), folder.path("a")).unwrap();
        forget_kept_text(&cache, &folder.root, &Batch { changes: vec![change("a", Now::Folder, true), change("c", Now::Gone, true)], ..Batch::default() });
        assert_eq!(text_of(&cache, &folder, "a/b.rs").as_deref(), Some("two"));
    }
}
