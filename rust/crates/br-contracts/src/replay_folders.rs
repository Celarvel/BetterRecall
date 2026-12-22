// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Folders outside the data folder that ever held saved replays, so Delete everything finds clips after the folder setting changed.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use crate::DataPaths;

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
    let file = DataPaths::replay_folders_file(home);
    let tmp = file.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_string_pretty(&list).map_err(io::Error::other)?)?;
    fs::rename(&tmp, &file).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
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
        let _ = fs::remove_dir(&linked);
        let _ = fs::remove_dir_all(&base);
    }
}
