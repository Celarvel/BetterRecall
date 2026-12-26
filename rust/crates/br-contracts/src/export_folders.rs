// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Folders the user exported replay videos to, so the last page of Uninstall can name them. BetterRecall never deletes those files.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use crate::DataPaths;

static GATE: Mutex<()> = Mutex::new(());

pub fn known(home: &Path) -> Vec<String> {
    fs::read_to_string(DataPaths::export_folders_file(home))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

pub fn remember(home: &Path, dir: &Path) -> io::Result<()> {
    if !dir.is_absolute() {
        return Ok(());
    }
    let dir = dir.to_string_lossy().into_owned();
    let _turn = GATE.lock().unwrap_or_else(PoisonError::into_inner);
    let mut list = known(home);
    if list.iter().any(|d| d.eq_ignore_ascii_case(&dir)) {
        return Ok(());
    }
    list.push(dir);
    fs::write(
        DataPaths::export_folders_file(home),
        serde_json::to_vec_pretty(&list).map_err(io::Error::other)?,
    )
}

pub fn with_videos(home: &Path) -> Vec<PathBuf> {
    known(home).into_iter().map(PathBuf::from).filter(|d| has_video(d)).collect()
}

pub fn has_video(dir: &Path) -> bool {
    fs::read_dir(dir).is_ok_and(|entries| {
        entries
            .flatten()
            .any(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("mp4")))
    })
}
