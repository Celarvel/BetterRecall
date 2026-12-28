// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! What a Recall Gate rule hears about an update. The short changelog and the banner are the files installed with the
//! app; nothing is downloaded.

use std::path::PathBuf;

use br_contracts::models::LastUpdate;
use br_core::release_notes::{BANNER_FILE, CHANGELOG_URL, MAX_BANNER_BYTES, NOTES_FILE, read_notes, short_text};

use super::gate::engine::UpdateNews;
use super::gate::shots::ShotImage;

fn installed(file: &str) -> Option<PathBuf> {
    Some(std::env::current_exe().ok()?.parent()?.join(file))
}

pub fn banner() -> Option<ShotImage> {
    let path = installed(BANNER_FILE)?;
    if std::fs::metadata(&path).ok()?.len() > MAX_BANNER_BYTES {
        return None;
    }
    ShotImage::shipped_png(std::fs::read(path).ok()?)
}

pub fn of(r: &LastUpdate) -> UpdateNews {
    let text = r.successful.then(|| installed(NOTES_FILE).and_then(|p| read_notes(&p))).flatten();
    UpdateNews {
        ts: r.at.timestamp_millis(),
        successful: r.successful,
        version: r.version.clone(),
        running: r.running.clone(),
        recording: r.recording,
        reason: r.reason.clone().unwrap_or_default(),
        changelog: text.map(|t| short_text(&t)).unwrap_or_default(),
        changelog_url: if r.successful { format!("{CHANGELOG_URL}{}", r.version) } else { String::new() },
        banner: r.successful && banner().is_some(),
    }
}
