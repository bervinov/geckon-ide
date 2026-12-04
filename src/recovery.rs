//! Text that has not been saved, kept aside so that it outlives a crash, a
//! forced quit or a power cut.
//!
//! Each tab with unsaved changes has a record in a folder beside the
//! session: the file it belongs to, if it has one, and its text. A record is
//! written a moment after the text changes and removed once the text is
//! saved, or the tab is closed, which the user is asked about. So a record
//! that is found at startup was left by a run that did not end as it should
//! have, and its text is brought back.

use std::collections::HashMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

/// A text past this size is not kept aside: writing it out every time it
/// changes would be felt.
pub const MAX_KEPT_BYTES: usize = 32 * 1024 * 1024;

/// The unsaved text of a tab.
#[derive(Debug, PartialEq)]
pub struct Record {
    /// The file it is the text of; none for a tab that was never saved.
    pub path: Option<PathBuf>,
    pub text: String,
}

pub struct Recovery {
    folder: PathBuf,
    /// The record of each tab that has one, and the version of the text
    /// that is in it.
    kept: HashMap<u64, (PathBuf, u64)>,
}

/// Numbers the records of this run, whichever window writes them.
static COUNT: AtomicUsize = AtomicUsize::new(0);

/// Whether a geckon with this process number is running. Its records are
/// its own business; another process that has since been given the number
/// does not make a dead geckon's records live.
fn is_running(process: u32) -> bool {
    if process == std::process::id() {
        // A record with this run's own number, found before this run has
        // written any, is from an earlier process that had the number.
        return false;
    }
    let named = Command::new("ps").args(["-p", &process.to_string(), "-o", "comm="]).output();
    named.is_ok_and(|named| String::from_utf8_lossy(&named.stdout).to_lowercase().contains("geckon"))
}

impl Recovery {
    pub fn new(folder: PathBuf) -> Self {
        Self { folder, kept: HashMap::new() }
    }

    /// The records left by runs that are over, oldest first, each with the
    /// file it is in. Nothing is removed: that is for when the text is
    /// safe somewhere else.
    pub fn left_behind(&self) -> Vec<(PathBuf, Record)> {
        let Ok(entries) = fs::read_dir(&self.folder) else {
            return Vec::new();
        };
        let mut files: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).filter(|file| file.extension().is_some_and(|kind| kind == "json")).collect();
        files.retain(|file| !self.kept.values().any(|(kept, _)| kept == file));
        files.sort_by_key(|file| fs::metadata(file).and_then(|file| file.modified()).ok());
        let mut running = HashMap::new();
        let mut records = Vec::new();
        for file in files {
            let process = file.file_stem().and_then(|name| name.to_str()?.split('-').next()?.parse::<u32>().ok());
            if process.is_some_and(|process| *running.entry(process).or_insert_with(|| is_running(process))) {
                continue;
            }
            let Some(saved) = fs::read_to_string(&file).ok().and_then(|text| serde_json::from_str::<Value>(&text).ok()) else {
                continue;
            };
            if let Some(text) = saved["text"].as_str() {
                records.push((file, Record { path: saved["path"].as_str().map(PathBuf::from), text: text.to_string() }));
            }
        }
        records
    }

    /// Whether the record of a tab is of this `version` of its text.
    pub fn has(&self, tab: u64, version: u64) -> bool {
        self.kept.get(&tab).is_some_and(|(_, kept)| *kept == version)
    }

    /// Keeps the text of a tab aside, unless the record it has is of this
    /// `version` of the text already. `text` is asked for only when it is
    /// written. Says whether a record was written.
    ///
    /// The record is handed to the system, not forced onto the disk: it
    /// outlives the editor being killed, which is what it is for, and a
    /// power cut within a few seconds of the keystroke may still take it.
    pub fn keep(&mut self, tab: u64, version: u64, path: Option<&Path>, text: impl FnOnce() -> String) -> io::Result<bool> {
        if self.has(tab, version) {
            return Ok(false);
        }
        let text = text();
        if text.len() > MAX_KEPT_BYTES {
            self.forget(tab);
            return Ok(false);
        }
        let file = match self.kept.get(&tab) {
            Some((file, _)) => file.clone(),
            // A name nothing has: an earlier process may have had this
            // run's number, and its records are not to be written over.
            None => loop {
                let number = COUNT.fetch_add(1, Ordering::Relaxed) + 1;
                let file = self.folder.join(format!("{}-{number}.json", std::process::id()));
                if !file.exists() {
                    break file;
                }
            },
        };
        fs::create_dir_all(&self.folder)?;
        // Written beside and moved into place, so that a record is never
        // half of one.
        let beside = file.with_extension("part");
        let mut writing = fs::File::create(&beside)?;
        writing.write_all(json!({"path": path, "text": text}).to_string().as_bytes())?;
        drop(writing);
        fs::rename(&beside, &file)?;
        self.kept.insert(tab, (file, version));
        Ok(true)
    }

    /// Drops the record of a tab: its text is saved, or was given up.
    pub fn forget(&mut self, tab: u64) {
        if let Some((file, _)) = self.kept.remove(&tab) {
            fs::remove_file(file).ok();
        }
    }

    /// Drops the records of the tabs that `open` does not hold for.
    pub fn retain(&mut self, open: impl Fn(u64) -> bool) {
        let gone: Vec<u64> = self.kept.keys().copied().filter(|tab| !open(*tab)).collect();
        for tab in gone {
            self.forget(tab);
        }
    }

    /// Drops every record of this run: the user has said the unsaved text
    /// is not wanted.
    pub fn clear(&mut self) {
        self.retain(|_| false);
    }

    /// How many tabs have a record.
    #[cfg(test)]
    pub fn count(&self) -> usize {
        self.kept.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::testing::TempProject;

    /// The name of the variable that tells this test it is the process to
    /// be killed, and where that process is to keep its record.
    const DOOMED: &str = "GECKON_TEST_DOOMED_RECORDS";

    #[test]
    fn a_record_outlives_the_killing_of_the_process_that_wrote_it() {
        use std::io::{BufRead, BufReader};
        use std::process::Stdio;

        // Run again by the test below it: keep a text aside as a geckon
        // with unsaved changes does, say so, and wait to be killed.
        if let Some(folder) = std::env::var_os(DOOMED) {
            let mut recovery = Recovery::new(PathBuf::from(folder));
            recovery.keep(1, 1, Some(Path::new("/work/a.rs")), || "typed and never saved".to_string()).unwrap();
            println!("kept");
            loop {
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
        }

        let state = TempProject::new(&[]);
        let folder = state.path("unsaved");
        let mut doomed = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "recovery::tests::a_record_outlives_the_killing_of_the_process_that_wrote_it", "--nocapture"])
            .env(DOOMED, &folder)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let said = BufReader::new(doomed.stdout.take().unwrap()).lines().map_while(Result::ok).any(|line| line.trim() == "kept");
        assert!(said, "the other process never kept its record");

        // While that process lives its record is its own: the test binary
        // has geckon in its name, as the editor does.
        let later = Recovery::new(folder.clone());
        assert_eq!(later.left_behind(), []);
        // Killed outright, with no chance to do anything about it.
        doomed.kill().unwrap();
        doomed.wait().unwrap();
        let found: Vec<Record> = later.left_behind().into_iter().map(|(_, record)| record).collect();
        assert_eq!(found, [Record { path: Some(PathBuf::from("/work/a.rs")), text: "typed and never saved".to_string() }]);
    }

    #[test]
    fn unsaved_text_is_kept_aside_and_found_by_a_later_run() {
        let state = TempProject::new(&[]);
        let folder = state.path("unsaved");
        let mut recovery = Recovery::new(folder.clone());
        assert_eq!(recovery.left_behind(), []);

        // A record is written when the text is new to it, and only then.
        let a = Path::new("/work/a.rs");
        assert!(recovery.keep(1, 1, Some(a), || "one".to_string()).unwrap());
        assert!(!recovery.keep(1, 1, Some(a), || unreachable!()).unwrap());
        assert!(recovery.keep(1, 2, Some(a), || "one two".to_string()).unwrap());
        assert!(recovery.keep(2, 7, None, || "untitled, with \"quotes\"\nand a line".to_string()).unwrap());
        assert!(recovery.has(1, 2) && !recovery.has(1, 1) && !recovery.has(3, 1));
        assert_eq!(recovery.count(), 2);
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 2);
        // To the run that wrote them they are not something left behind.
        assert_eq!(recovery.left_behind(), []);

        // A later run finds them, with their text as it last was.
        let later = Recovery::new(folder.clone());
        let found: Vec<Record> = later.left_behind().into_iter().map(|(_, record)| record).collect();
        assert_eq!(found.len(), 2);
        assert!(found.contains(&Record { path: Some(a.to_path_buf()), text: "one two".to_string() }));
        assert!(found.contains(&Record { path: None, text: "untitled, with \"quotes\"\nand a line".to_string() }));

        // A text that is saved, or a tab that is closed, has none.
        recovery.forget(1);
        assert_eq!(later.left_behind().len(), 1);
        recovery.retain(|tab| tab != 2);
        assert_eq!(later.left_behind(), []);
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
        // A text too large to keep is let go of rather than half kept.
        recovery.keep(3, 1, None, || "small".to_string()).unwrap();
        assert!(!recovery.keep(3, 2, None, || "x".repeat(MAX_KEPT_BYTES + 1)).unwrap());
        assert_eq!(recovery.count(), 0);
        recovery.keep(4, 1, None, || "kept".to_string()).unwrap();
        recovery.clear();
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);

        // What is not a record is passed over. A record whose number now
        // belongs to some other program is one left behind all the same.
        let mut other = Command::new("sleep").arg("30").spawn().unwrap();
        fs::write(folder.join(format!("{}-1.json", other.id())), json!({"path": null, "text": "of a geckon that is gone"}).to_string()).unwrap();
        fs::write(folder.join("notes.txt"), "not a record").unwrap();
        fs::write(folder.join("1-9.json"), "not json").unwrap();
        assert_eq!(later.left_behind().len(), 1);
        other.kill().unwrap();
        other.wait().unwrap();
        assert_eq!(later.left_behind().len(), 1);
        // The records of a geckon that is still running are left to it.
        let stand_in = state.path("geckon-stand-in");
        fs::copy("/bin/sleep", &stand_in).unwrap();
        let mut running = Command::new(&stand_in).arg("30").spawn().unwrap();
        fs::write(folder.join(format!("{}-1.json", running.id())), json!({"path": null, "text": "of another window"}).to_string()).unwrap();
        assert!(is_running(running.id()));
        assert_eq!(later.left_behind().len(), 1);
        running.kill().unwrap();
        running.wait().unwrap();
        assert_eq!(later.left_behind().len(), 2);
        assert!(!is_running(std::process::id()));
    }
}
