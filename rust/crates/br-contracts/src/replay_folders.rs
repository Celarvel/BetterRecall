// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Folders outside the data folder that ever held saved replays, so Delete everything finds clips after the folder setting changed.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use crate::{DataPaths, atomic_file};

static GATE: Mutex<()> = Mutex::new(());

pub fn known(home: &Path) -> Vec<String> {
    fs::read_to_string(DataPaths::replay_folders_file(home))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

pub fn remember(home: &Path, dir: &str) -> io::Result<()> {
    let dir = dir.trim();
    if dir.is_empty() || !Path::new(dir).is_absolute() {
        return Ok(());
    }
    let _turn = GATE.lock().unwrap_or_else(PoisonError::into_inner);
    let mut list = known(home);
    if list.iter().any(|d| same(d, dir)) {
        return Ok(());
    }
    list.push(dir.to_string());
    write(home, &list)
}

// PRIVACY: Once every clip is deleted, only the current folder, folders that have become a link (their clips are left alone) and folders that could not be looked into, such as on an unplugged drive, stay in the list.
pub fn forget_cleared(home: &Path, current: &str) -> io::Result<()> {
    let _turn = GATE.lock().unwrap_or_else(PoisonError::into_inner);
    let mut list = known(home);
    list.retain(|d| same(d, current.trim()) || is_link(Path::new(d)) || out_of_reach(Path::new(d)));
    if !list.is_empty() {
        return write(home, &list);
    }
    match fs::remove_file(DataPaths::replay_folders_file(home)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

// PRIVACY: true when the folder may exist on a drive that is not there now, so what it holds can't be called deleted.
pub fn out_of_reach(dir: &Path) -> bool {
    match fs::read_dir(dir) {
        Ok(_) => false,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            !dir.ancestors().last().is_some_and(Path::exists) || dir.ancestors().any(|a| is_link(a) && !a.exists())
        }
        Err(_) => true,
    }
}

pub fn unreached(home: &Path, current: &str) -> Vec<PathBuf> {
    known(home)
        .into_iter()
        .chain([current.trim().to_string()])
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .filter(|d| out_of_reach(d))
        .collect()
}

pub fn linked(home: &Path) -> Vec<PathBuf> {
    known(home).into_iter().map(PathBuf::from).filter(|d| d.is_absolute() && is_link(d)).collect()
}

fn is_link(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

fn write(home: &Path, list: &[String]) -> io::Result<()> {
    let file = DataPaths::replay_folders_file(home);
    atomic_file::write_unsynced(&file, &serde_json::to_vec_pretty(list).map_err(io::Error::other)?)
}

// PRIVACY: These files get deleted. Only plain files with a name BetterRecall gives its clips match, and a folder from the list that has become a link is left alone.
pub fn clips(home: &Path, current: &str) -> Vec<PathBuf> {
    let current = current.trim();
    let mut dirs: Vec<String> = Vec::new();
    if !current.is_empty() {
        dirs.push(current.to_string());
    }
    for d in known(home) {
        let plain_dir = Path::new(&d).is_absolute() && fs::symlink_metadata(&d).is_ok_and(|m| m.is_dir());
        if plain_dir && !dirs.iter().any(|x| same(x, &d)) {
            dirs.push(d);
        }
    }
    dirs.iter()
        .filter_map(|d| fs::read_dir(d).ok())
        .flat_map(|entries| entries.flatten())
        .filter(|e| {
            e.file_type().is_ok_and(|t| t.is_file())
                && DataPaths::is_replay_file_name(&e.file_name().to_string_lossy())
        })
        .map(|e| e.path())
        .collect()
}

fn same(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.replace('/', "\\").trim_end_matches('\\').to_lowercase();
    norm(a) == norm(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clips_in_an_earlier_folder_are_found_and_links_are_not_followed() {
        let _why = br_testwhy::why!("R3 clips in a replay folder used before the setting changed were not found by Delete everything; used folders are remembered in the data folder");
        let base = std::env::var_os("BR_TEST_TMP")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(format!("br-replay-folders-{}", std::process::id()));
        let [home, old, new, linked, target] = ["home", "old", "new", "linked", "target"].map(|n| base.join(n));
        let text = |p: &Path| p.to_string_lossy().to_string();
        for d in [&home, &old, &new, &target] {
            fs::create_dir_all(d).unwrap();
        }
        let clip = "20261212T101112345Z.mp4";
        for d in [&old, &new, &target] {
            fs::write(d.join(clip), b"clip").unwrap();
        }
        fs::write(old.join("holiday.mp4"), b"mine").unwrap();
        fs::create_dir_all(old.join("20261212T101112346Z.mp4")).unwrap();
        for d in [&old, &old, &linked] {
            remember(&home, &d.to_string_lossy()).unwrap();
        }
        remember(&home, "").unwrap();
        remember(&home, "relative").unwrap();
        assert_eq!(2, known(&home).len());
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .args([&linked, &target])
            .output()
            .unwrap();
        assert!(made.status.success());

        let found = clips(&home, &new.to_string_lossy());
        assert_eq!(vec![new.join(clip), old.join(clip)], found);
        forget_cleared(&home, &text(&new)).unwrap();
        assert_eq!(vec![text(&linked)], known(&home), "I rest: its clips are still there, so the folder is not forgotten");
        let _ = fs::remove_dir(&linked);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn cleared_folders_leave_the_list_and_unreachable_ones_stay() {
        let _why = br_testwhy::why!("R3 the list of used replay folders kept old paths after Delete everything; only the current folder and folders out of reach stay");
        let base = std::env::var_os("BR_TEST_TMP")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(format!("br-replay-forget-{}", std::process::id()));
        let [home, old, new, gone] = ["home", "old", "new", "gone"].map(|n| base.join(n));
        for d in [&home, &old, &new] {
            fs::create_dir_all(d).unwrap();
        }
        let text = |p: &Path| p.to_string_lossy().to_string();
        let away = r"\\?\Volume{00000000-0000-0000-0000-000000000000}\clips".to_string();
        for d in [text(&old), text(&new), text(&gone), away.clone()] {
            remember(&home, &d).unwrap();
        }
        forget_cleared(&home, &text(&new)).unwrap();
        assert_eq!(vec![text(&new), away], known(&home));

        fs::remove_file(DataPaths::replay_folders_file(&home)).unwrap();
        remember(&home, &text(&old)).unwrap();
        forget_cleared(&home, "").unwrap();
        assert!(!DataPaths::replay_folders_file(&home).exists());
        forget_cleared(&home, "").unwrap();
        let _ = fs::remove_dir_all(&base);
    }
}
