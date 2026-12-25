// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Tracks in-flight `.partial` export files and undeleted replay files in `<home>\exports.pending`
//! so a killed agent's leftovers are swept at the next start.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};

use br_contracts::{DataPaths, full_path};

use crate::log::Log;
use crate::win32;

const SUFFIX: &str = ".partial";
const VOLUME_MARK: char = '>';
static GATE: Mutex<Sweeps> = Mutex::new(Sweeps { sweeps: 0, started: Vec::new(), deleting: Vec::new() });
static DELETED: Condvar = Condvar::new();

struct Sweeps {
    sweeps: usize,
    started: Vec<String>,
    deleting: Vec<String>,
}

impl Sweeps {
    fn is_deleting(&self, path: &str) -> bool {
        self.deleting.iter().any(|d| d.eq_ignore_ascii_case(path))
    }
}

pub struct ExportJournal;

impl ExportJournal {
    pub fn path_for(home: &Path) -> PathBuf {
        home.join("exports.pending")
    }

    fn deletable(home: &Path, path: &Path) -> bool {
        let s = path.to_string_lossy();
        if s.len() >= SUFFIX.len()
            && s.as_bytes()[s.len() - SUFFIX.len()..].eq_ignore_ascii_case(SUFFIX.as_bytes())
        {
            return true;
        }
        let replays_dir = full_path(&DataPaths::replays_dir(home))
            .unwrap_or_else(|_| DataPaths::replays_dir(home));
        if path
            .file_name()
            .is_some_and(|n| DataPaths::is_replay_file_name(&n.to_string_lossy()))
        {
            return true;
        }
        let Some(parent) = path.parent() else {
            return false;
        };
        parent
            .to_string_lossy()
            .eq_ignore_ascii_case(&replays_dir.to_string_lossy())
    }

    pub fn add(home: Option<&Path>, partial: &Path) {
        let Some(home) = home else {
            return;
        };
        let full = full_path(partial).unwrap_or_else(|_| partial.to_path_buf());
        if !Self::deletable(home, &full) {
            return;
        }
        let entry = Entry::of(&full);
        // LOCK: only an export to the very file that is being deleted waits, so its new file is not the one that goes.
        let mut g = DELETED
            .wait_while(GATE.lock().expect("export journal gate"), |g| g.is_deleting(&entry.path))
            .expect("export journal gate");
        if g.sweeps > 0 {
            g.started.push(entry.path.clone());
        }
        let mut list = read_entries(home);
        if !list.iter().any(|e| e.same(&entry)) {
            list.push(entry);
        }
        if let Err(e) = write_entries(home, &list) {
            Log::warn_err("export journal", &e.to_string());
        }
    }

    pub fn remove(home: Option<&Path>, partial: &Path) {
        let full = full_path(partial).unwrap_or_else(|_| partial.to_path_buf());
        if full.exists() || folder_missing(&full) {
            return;
        }
        Self::forget(home, partial);
    }

    pub fn forget(home: Option<&Path>, partial: &Path) {
        let Some(home) = home else {
            return;
        };
        let entry = Entry::of(&full_path(partial).unwrap_or_else(|_| partial.to_path_buf()));
        let _guard = GATE.lock().expect("export journal gate");
        let mut list = read_entries(home);
        let before = list.len();
        list.retain(|e| !e.same(&entry));
        if list.len() != before
            && let Err(e) = write_entries(home, &list)
        {
            Log::warn_err("export journal", &e.to_string());
        }
    }

    pub fn sweep(home: &Path) -> usize {
        Self::begin_sweep(home, |_| true).map_or(0, |list| Self::finish_sweep(home, list))
    }

    pub fn sweep_in(home: &Path, folder: &Path, ending: &str) -> usize {
        Self::begin_sweep(home, |p| p.parent() == Some(folder) && p.to_string_lossy().ends_with(ending)).map_or(0, |list| Self::finish_sweep(home, list))
    }

    pub fn sweep_in_background(home: &Path) {
        Self::sweep_later(home, |_| true);
    }

    pub fn sweep_ending_in_background(home: &Path, ending: &str) {
        Self::sweep_later(home, |p| p.to_string_lossy().ends_with(ending));
    }

    // LOCK: a network folder that is gone can take 20 s to answer, so the caller does not wait for it, and GATE is free while a path is asked for or deleted.
    fn sweep_later(home: &Path, wanted: impl Fn(&Path) -> bool) {
        let Some(list) = Self::begin_sweep(home, wanted) else {
            return;
        };
        let owned = home.to_path_buf();
        if let Err(e) = std::thread::Builder::new()
            .name("BetterRecall.ExportSweep".to_string())
            .spawn(move || Self::finish_sweep(&owned, list))
        {
            GATE.lock().expect("export journal gate").sweeps -= 1;
            Log::warn_err("export sweep not started", &e.to_string());
        }
    }

    fn begin_sweep(home: &Path, wanted: impl Fn(&Path) -> bool) -> Option<Vec<Entry>> {
        let mut g = GATE.lock().expect("export journal gate");
        let mut list = read_entries(home);
        list.retain(|e| wanted(Path::new(&e.path)));
        if list.is_empty() {
            return None;
        }
        g.sweeps += 1;
        Some(list)
    }

    fn finish_sweep(home: &Path, list: Vec<Entry>) -> usize {
        let mut n = 0usize;
        let mut done = Vec::new();
        for p in list {
            let path = PathBuf::from(&p.path);
            if !Self::deletable(home, &path) {
                done.push(p);
                continue;
            }
            // PRIVACY: another drive has this letter now; the unfinished file is still on the first one.
            if p.volume.is_some() && p.volume != win32::local_volume_serial(&path) {
                continue;
            }
            if !path.exists() {
                if !folder_missing(&path) {
                    done.push(p);
                }
                continue;
            }
            // PRIVACY: an export that started meanwhile may write to the same name; its file is not a leftover.
            {
                let mut g = GATE.lock().expect("export journal gate");
                if g.started.iter().any(|s| s.eq_ignore_ascii_case(&p.path)) || g.is_deleting(&p.path) {
                    continue;
                }
                g.deleting.push(p.path.clone());
            }
            let removed = fs::remove_file(&path);
            GATE.lock().expect("export journal gate").deleting.retain(|d| *d != p.path);
            DELETED.notify_all();
            match removed {
                Ok(()) => {
                    n += 1;
                    done.push(p);
                }
                Err(e) => Log::warn_err("export partial delete failed", &e.to_string()),
            }
        }
        let mut g = GATE.lock().expect("export journal gate");
        let mut left = read_entries(home);
        left.retain(|p| {
            g.started.iter().any(|s| s.eq_ignore_ascii_case(&p.path)) || !done.iter().any(|d| d.same(p))
        });
        if !done.is_empty()
            && let Err(e) = write_entries(home, &left)
        {
            Log::warn_err("export journal", &e.to_string());
        }
        g.sweeps -= 1;
        if g.sweeps == 0 {
            g.started.clear();
        }
        drop(g);
        if n > 0 {
            Log::info(&format!(
                "exports: {n} unfinished export or leftover replay file(s) deleted"
            ));
        }
        n
    }
}

// PRIVACY: the file may still be on a drive that is unplugged; it stays listed until its folder is seen again.
fn folder_missing(path: &Path) -> bool {
    path.parent().is_some_and(|p| !p.exists())
}

struct Entry {
    path: String,
    volume: Option<u32>,
}

impl Entry {
    fn of(path: &Path) -> Self {
        Self {
            path: path.to_string_lossy().into_owned(),
            volume: win32::local_volume_serial(path),
        }
    }

    fn same(&self, other: &Self) -> bool {
        self.path.eq_ignore_ascii_case(&other.path)
            && (self.volume == other.volume || self.volume.is_none() || other.volume.is_none())
    }
}

fn read_entries(home: &Path) -> Vec<Entry> {
    let f = ExportJournal::path_for(home);
    let Ok(content) = fs::read_to_string(&f) else {
        return Vec::new();
    };
    let mut list: Vec<Entry> = Vec::new();
    for line in content.lines().map(|l| l.trim_end_matches('\r')).filter(|l| !l.is_empty()) {
        if let Some(serial) = line.strip_prefix(VOLUME_MARK) {
            if let Some(e) = list.last_mut() {
                e.volume = u32::from_str_radix(serial, 16).ok();
            }
        } else {
            list.push(Entry { path: line.to_owned(), volume: None });
        }
    }
    list
}

fn write_entries(home: &Path, list: &[Entry]) -> std::io::Result<()> {
    let f = ExportJournal::path_for(home);
    if list.is_empty() {
        if f.exists() {
            fs::remove_file(&f)?;
        }
        return Ok(());
    }
    let mut text = String::new();
    for e in list {
        text.push_str(&e.path);
        text.push_str("\r\n");
        if let Some(v) = e.volume {
            text.push_str(&format!("{VOLUME_MARK}{v:08X}\r\n"));
        }
    }
    crate::atomic_file::write_unsynced(&f, text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sweep_leaves_exports_that_start_meanwhile() {
        let _why = br_testwhy::why!("r-s21c-071 N1: an unfinished export on a network folder that is off delayed every start by 20 s; the sweep runs beside the start now, so it must not delete the file of an export that began after it, nor hold the list");
        let home = PathBuf::from(std::env::var("BR_TEST_TMP").unwrap_or_else(|_| std::env::temp_dir().display().to_string()))
            .join(format!("sweep-{}", std::process::id()));
        fs::create_dir_all(&home).unwrap();
        let (old, again) = (home.join("old.partial"), home.join("again.partial"));
        for p in [&old, &again] {
            fs::write(p, "plain").unwrap();
            ExportJournal::add(Some(&home), p);
        }
        let list = ExportJournal::begin_sweep(&home, |_| true).unwrap();
        ExportJournal::add(Some(&home), &again);
        assert_eq!(1, ExportJournal::finish_sweep(&home, list));
        assert!(!old.exists() && again.exists());
        assert_eq!(
            vec![full_path(&again).unwrap().to_string_lossy().into_owned()],
            read_entries(&home).into_iter().map(|e| e.path).collect::<Vec<_>>()
        );
        assert_eq!(1, ExportJournal::sweep(&home), "the next start takes it if it was not finished");
        assert!(read_entries(&home).is_empty());
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn only_the_file_that_is_being_deleted_holds_its_own_export() {
        let _why = br_testwhy::why!("0.8.0 r6 2: the list was locked while a file was deleted, so with a network folder that stopped answering another export or backup waited for it; only an export to the same file waits now");
        let home = PathBuf::from(std::env::var("BR_TEST_TMP").unwrap_or_else(|_| std::env::temp_dir().display().to_string()))
            .join(format!("deleting-{}", std::process::id()));
        fs::create_dir_all(&home).unwrap();
        let (slow, other) = (home.join("slow.partial"), home.join("other.partial"));
        let name = full_path(&slow).unwrap().to_string_lossy().into_owned();
        GATE.lock().unwrap().deleting.push(name.clone());
        ExportJournal::add(Some(&home), &other);
        ExportJournal::forget(Some(&home), &other);
        let (h, s) = (home.clone(), slow.clone());
        let same = std::thread::spawn(move || ExportJournal::add(Some(&h), &s));
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!same.is_finished() && read_entries(&home).is_empty());
        GATE.lock().unwrap().deleting.retain(|d| *d != name);
        DELETED.notify_all();
        same.join().unwrap();
        assert_eq!(1, read_entries(&home).len());
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn another_drive_with_the_same_letter_does_not_clear_the_list() {
        let _why = br_testwhy::why!("N4: with another USB stick under the same drive letter the folder was there and the unfinished export was not, so it was taken from the list and stayed unencrypted on the first stick; the serial number of the volume is written down too");
        let home = PathBuf::from(std::env::var("BR_TEST_TMP").unwrap_or_else(|_| std::env::temp_dir().display().to_string()))
            .join(format!("volume-{}", std::process::id()));
        fs::create_dir_all(&home).unwrap();
        let partial = home.join("a.partial");
        let text = partial.to_string_lossy().into_owned();
        ExportJournal::add(Some(&home), &partial);
        let own = read_entries(&home).remove(0).volume.expect("the test folder is on a local drive");
        let volumes = |home: &Path| read_entries(home).into_iter().map(|e| e.volume).collect::<Vec<_>>();
        write_entries(&home, &[Entry { path: text.clone(), volume: Some(!own) }]).unwrap();

        assert_eq!(0, ExportJournal::sweep(&home));
        ExportJournal::remove(Some(&home), &partial);
        assert_eq!(vec![Some(!own)], volumes(&home), "the file on the other drive is not forgotten");

        fs::write(&partial, "plain").unwrap();
        assert_eq!(0, ExportJournal::sweep(&home));
        assert!(partial.exists(), "a file of the same name on this drive is not ours");
        ExportJournal::add(Some(&home), &partial);
        assert_eq!(1, ExportJournal::sweep(&home));
        assert_eq!(vec![Some(!own)], volumes(&home));

        fs::write(ExportJournal::path_for(&home), format!("{text}\r\n")).unwrap();
        assert_eq!(0, ExportJournal::sweep(&home));
        assert!(read_entries(&home).is_empty(), "a list of an older version still works");
        fs::remove_dir_all(&home).unwrap();
    }
}
