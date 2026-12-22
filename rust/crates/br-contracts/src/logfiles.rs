// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Rolling daily log file naming and pruning shared by the core and worker logs.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, FixedOffset};

pub fn is_over_limit(path: &Path, max_bytes: u64, inclusive: bool) -> bool {
    fs::metadata(path)
        .map(|m| m.is_file() && if inclusive { m.len() >= max_bytes } else { m.len() > max_bytes })
        .unwrap_or(false)
}

pub fn pick_log_path(
    dir: &Path,
    prefix: &str,
    day: &str,
    now: DateTime<FixedOffset>,
    over: impl Fn(&Path) -> bool,
) -> PathBuf {
    let base = dir.join(format!("{prefix}-{day}.log"));
    if !over(&base) {
        return base;
    }
    let stamp = now.format("%H%M%S");
    let candidate = dir.join(format!("{prefix}-{day}-{stamp}.log"));
    if !over(&candidate) {
        return candidate;
    }
    for i in 1usize.. {
        let next = dir.join(format!("{prefix}-{day}-{stamp}-{i}.log"));
        if !over(&next) {
            return next;
        }
    }
    unreachable!()
}

pub fn prune_logs(dir: &Path, prefix: &str, current: Option<&Path>, keep: usize) {
    let current_name = current
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned());
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let prefix_dash = format!("{}-", prefix.to_ascii_lowercase());
    struct LogEntry {
        path: PathBuf,
        name: String,
        is_current: bool,
        modified: SystemTime,
    }
    let mut files: Vec<LogEntry> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let lower = name.to_ascii_lowercase();
            if !lower.starts_with(&prefix_dash) || !lower.ends_with(".log") {
                return None;
            }
            let meta = e.metadata().ok()?;
            if !meta.is_file() {
                return None;
            }
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            let is_current = current_name
                .as_deref()
                .is_some_and(|c| name.eq_ignore_ascii_case(c));
            Some(LogEntry {
                path: e.path(),
                name,
                is_current,
                modified,
            })
        })
        .collect();
    files.sort_by(|a, b| {
        b.is_current
            .cmp(&a.is_current)
            .then_with(|| b.modified.cmp(&a.modified))
            .then_with(|| b.name.cmp(&a.name))
    });
    for f in files.into_iter().skip(keep) {
        let _ = fs::remove_file(f.path);
    }
}

pub const MAX_AGE: Duration = Duration::from_secs(3 * 24 * 60 * 60);
pub const MAX_TOTAL_BYTES: u64 = 50 * 1024 * 1024;
const INTEGRITY_LOG_MAX_BYTES: u64 = 2 * 1024 * 1024;

// PRIVACY: privacy.log and integrity.log are the trail of lowered protection and failed checks; the clean-up never deletes them. Only integrity.log can grow on its own, so it is moved to integrity.1.log at 2 MB.
fn is_kept_log(path: &Path, name: &str, len: u64) -> bool {
    if name == "integrity.log" && len > INTEGRITY_LOG_MAX_BYTES {
        let _ = fs::rename(path, path.with_file_name("integrity.1.log"));
    }
    matches!(name, "privacy.log" | "integrity.log" | "integrity.1.log")
}

pub fn prune_log_dir(
    dir: &Path,
    current: Option<&Path>,
    now: SystemTime,
    max_age: Duration,
    max_total: u64,
) -> usize {
    let current_name = current
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().to_ascii_lowercase());
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut files: Vec<(PathBuf, SystemTime, u64, bool)> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_ascii_lowercase();
            if !name.ends_with(".log") {
                return None;
            }
            let meta = e.metadata().ok()?;
            if !meta.is_file() {
                return None;
            }
            if is_kept_log(&e.path(), &name, meta.len()) {
                return None;
            }
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            let is_current = current_name.as_deref() == Some(name.as_str());
            Some((e.path(), modified, meta.len(), is_current))
        })
        .collect();
    files.sort_by(|a, b| b.3.cmp(&a.3).then_with(|| b.1.cmp(&a.1)));
    let cutoff = now.checked_sub(max_age).unwrap_or(SystemTime::UNIX_EPOCH);
    let mut total = 0u64;
    let mut removed = 0usize;
    let mut full = false;
    for (path, modified, len, is_current) in files {
        let too_old = modified < cutoff;
        if !is_current && total.saturating_add(len) > max_total {
            full = true;
        }
        if !is_current && (too_old || full) && fs::remove_file(&path).is_ok() {
            removed += 1;
            continue;
        }
        total = total.saturating_add(len);
    }
    removed
}
