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

    /// Starts watching the open folder, in place of any folder watched before.
    pub(super) fn watch(&mut self, cx: &mut Context<Self>) {
        self.watching = None;
        let Some(root) = self.root.clone().filter(|_| watching_wanted(cx)) else {
            return;
        };
        let (sender, mut batches) = futures::channel::mpsc::unbounded();
        let watched = root.clone();
        let started = cx.background_spawn(async move {
            Watcher::start_with(&watched.clone(), move |batch: Batch| {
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

        let relist = batch.rules || batch.changes.len() > MAX_FOLLOWED_CHANGES || self.indexing.is_some();
        let listed = if relist {
            // The rules of what is listed changed, there is too much to
            // follow, or a listing is under way that may miss some of it:
            // the folder is listed again, git asked with it.
            self.relist(cx);
            true
        } else {
            let followed = follow(&mut self.files, &batch.changes);
            paths.extend(followed.removed.iter().map(|file| root.join(file)));
            let listed = followed.added || !followed.removed.is_empty() || !followed.to_list.is_empty();
            self.list_folders(followed.to_list, cx);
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
        let listing_root = root.clone();
        let listed = cx.background_spawn(async move {
            folders
                .into_iter()
                .map(|folder| {
                    let files: Vec<PathBuf> = walk(&root.join(&folder)).into_iter().map(|file| folder.join(file)).collect();
                    (folder, files)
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
                let files = Arc::make_mut(&mut this.files);
                let mut changed = false;
                for (folder, found) in listed {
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

/// Lets the search's cache of text go of whatever `batch` says changed
/// under `root`; of all of the folder if the system lost track.
fn forget_kept_text(cache: &crate::search::TextCache, root: &Path, batch: &Batch) {
    if batch.rescan {
        cache.forget(&[root.to_path_buf()]);
    } else if !batch.changes.is_empty() {
        let paths: Vec<PathBuf> = batch.changes.iter().map(|change| root.join(&change.path)).collect();
        cache.forget(&paths);
    }
}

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
        let files = vec![PathBuf::from("a.rs"), PathBuf::from("sub/b.rs")];
        let cache = Arc::new(TextCache::new(DEFAULT_CAP_BYTES, Duration::ZERO));
        let watcher = Watcher::start_with(&folder.root, {
            let (cache, root) = (cache.clone(), folder.root.clone());
            move |batch: Batch| forget_kept_text(&cache, &root, &batch)
        })
        .unwrap();
        cache.set_watched(&folder.root, true);
        cache.fill(&folder.root, &files, || false);
        assert_eq!(cache.held().files, 2);

        // Written by another program: the watcher's own thread lets go of
        // the file, and the next search reads what is on disk now.
        folder.write("a.rs", "three");
        let start = Instant::now();
        while cache.held().files != 1 {
            watcher.flush();
            assert!(start.elapsed() < Duration::from_secs(5), "the cache was never told");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(cache.reader(&folder.root, &files).text(0).as_deref().map(String::as_str), Some("three"));

        // When the system has lost track, the whole folder goes.
        cache.fill(&folder.root, &files, || false);
        forget_kept_text(&cache, &folder.root, &Batch { rescan: true, ..Batch::default() });
        assert_eq!(cache.held().files, 0);
    }
}
