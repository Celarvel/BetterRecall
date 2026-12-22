// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Tracks in-flight `.partial` export files and undeleted replay files in `<home>\exports.pending`
//! so a killed agent's leftovers are swept at the next start.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use br_contracts::{DataPaths, full_path};

use crate::log::Log;
use crate::win32;

const SUFFIX: &str = ".partial";
static GATE: Mutex<Sweeps> = Mutex::new(Sweeps { sweeps: 0, started: Vec::new() });

struct Sweeps {
    sweeps: usize,
    started: Vec<String>,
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
        let full_str = full.to_string_lossy().into_owned();
        let mut g = GATE.lock().expect("export journal gate");
        if g.sweeps > 0 {
            g.started.push(full_str.clone());
        }
        let mut list = read_entries(home);
        if !list.iter().any(|p| p.eq_ignore_ascii_case(&full_str)) {
            list.push(full_str);
        }
        if let Err(e) = write_entries(home, &list) {
            Log::warn_err("export journal", &e.to_string());
        }
    }

    pub fn remove(home: Option<&Path>, partial: &Path) {
        let Some(home) = home else {
            return;
        };
        let full = full_path(partial).unwrap_or_else(|_| partial.to_path_buf());
        if full.exists() || folder_missing(&full) {
            return;
        }
        let full_str = full.to_string_lossy().into_owned();
        let _guard = GATE.lock().expect("export journal gate");
        let mut list = read_entries(home);
        let before = list.len();
        list.retain(|p| !p.eq_ignore_ascii_case(&full_str));
        if list.len() != before
            && let Err(e) = write_entries(home, &list)
        {
            Log::warn_err("export journal", &e.to_string());
        }
    }

    pub fn forget(home: Option<&Path>, partial: &Path) {
        let Some(home) = home else {
            return;
        };
        let full = full_path(partial).unwrap_or_else(|_| partial.to_path_buf());
        let full_str = full.to_string_lossy().into_owned();
        let _guard = GATE.lock().expect("export journal gate");
        let mut list = read_entries(home);
        let before = list.len();
        list.retain(|p| !p.eq_ignore_ascii_case(&full_str));
        if list.len() != before
            && let Err(e) = write_entries(home, &list)
        {
            Log::warn_err("export journal", &e.to_string());
        }
    }

    pub fn sweep(home: &Path) -> usize {
        Self::begin_sweep(home).map_or(0, |list| Self::finish_sweep(home, list))
    }

    // LOCK: a network folder that is gone can take 20 s to answer, so the start does not wait for it, and GATE is free while a path is asked for.
    pub fn sweep_in_background(home: &Path) {
        let Some(list) = Self::begin_sweep(home) else {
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

    fn begin_sweep(home: &Path) -> Option<Vec<String>> {
        let mut g = GATE.lock().expect("export journal gate");
        let list = read_entries(home);
        if list.is_empty() {
            return None;
        }
        g.sweeps += 1;
        Some(list)
    }

    fn finish_sweep(home: &Path, list: Vec<String>) -> usize {
        let mut n = 0usize;
        let mut done = Vec::new();
        for p in list {
            let path = PathBuf::from(&p);
            if !Self::deletable(home, &path) {
                done.push(p);
                continue;
            }
            if !path.exists() {
                if !folder_missing(&path) {
                    done.push(p);
                }
                continue;
            }
            // PRIVACY: an export that started meanwhile may write to the same name; its file is not a leftover.
            let g = GATE.lock().expect("export journal gate");
            if g.started.iter().any(|s| s.eq_ignore_ascii_case(&p)) {
                continue;
            }
            match fs::remove_file(&path) {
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
            let same = |s: &String| s.eq_ignore_ascii_case(p);
            g.started.iter().any(same) || !done.iter().any(same)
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

fn read_entries(home: &Path) -> Vec<String> {
    let f = ExportJournal::path_for(home);
    let Ok(content) = fs::read_to_string(&f) else {
        return Vec::new();
    };
    content
        .lines()
        .map(|l| l.trim_end_matches('\r'))
        .filter(|l| !l.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn write_entries(home: &Path, list: &[String]) -> std::io::Result<()> {
    let f = ExportJournal::path_for(home);
    if list.is_empty() {
        if f.exists() {
            fs::remove_file(&f)?;
        }
        return Ok(());
    }
    fs::create_dir_all(home)?;
    let mut tmp_os = f.as_os_str().to_os_string();
    tmp_os.push(".tmp");
    let tmp = PathBuf::from(tmp_os);
    let mut text = String::new();
    for line in list {
        text.push_str(line);
        text.push_str("\r\n");
    }
    fs::write(&tmp, text.as_bytes())?;
    win32::move_replace(&tmp, &f)?;
    Ok(())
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
        let list = ExportJournal::begin_sweep(&home).unwrap();
        ExportJournal::add(Some(&home), &again);
        assert_eq!(1, ExportJournal::finish_sweep(&home, list));
        assert!(!old.exists() && again.exists());
        assert_eq!(vec![full_path(&again).unwrap().to_string_lossy().into_owned()], read_entries(&home));
        assert_eq!(1, ExportJournal::sweep(&home), "the next start takes it if it was not finished");
        assert!(read_entries(&home).is_empty());
        fs::remove_dir_all(&home).unwrap();
    }
}
