// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Rolling daily log file naming and pruning shared by the core and worker logs.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, FixedOffset};

/// True when `path` is a file over the limit: `len >= max_bytes` when `inclusive`, else `len > max_bytes`.
pub fn is_over_limit(path: &Path, max_bytes: u64, inclusive: bool) -> bool {
    fs::metadata(path)
        .map(|m| m.is_file() && if inclusive { m.len() >= max_bytes } else { m.len() > max_bytes })
        .unwrap_or(false)
}

/// First of `<prefix>-<day>.log`, `<prefix>-<day>-<HHMMSS>.log`, `<prefix>-<day>-<HHMMSS>-<n>.log`
/// that `over` does not report as full.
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

/// Keeps the `keep` newest `<prefix>-*.log` files in `dir` (case-insensitive) and deletes the rest.
/// Order: the `current` file first, then newest modification time, then name, descending.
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

/// 0.4.4: logs are kept for 3 days.
pub const MAX_AGE: Duration = Duration::from_secs(3 * 24 * 60 * 60);
/// 0.4.4: all logs together stay under 50 MiB.
pub const MAX_TOTAL_BYTES: u64 = 50 * 1024 * 1024;

/// 0.4.4: prunes every `*.log` in `dir` (agent, worker, setup, ...): files last written more than
/// `max_age` before `now` go, then the oldest until the rest fit in `max_total` bytes. `current`
/// (the file the caller writes) is never removed. Returns the number of files removed.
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
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            let is_current = current_name.as_deref() == Some(name.as_str());
            Some((e.path(), modified, meta.len(), is_current))
        })
        .collect();
    // Current first, then newest first.
    files.sort_by(|a, b| b.3.cmp(&a.3).then_with(|| b.1.cmp(&a.1)));
    let cutoff = now.checked_sub(max_age).unwrap_or(SystemTime::UNIX_EPOCH);
    let mut total = 0u64;
    let mut removed = 0usize;
    // Once a file does not fit, every older one goes too (the newest logs are kept whole).
    let mut full = false;
    for (path, modified, len, is_current) in files {
        let too_old = modified < cutoff;
        if !is_current && total.saturating_add(len) > max_total {
            full = true;
        }
        if !is_current && (too_old || full) {
            if fs::remove_file(&path).is_ok() {
                removed += 1;
                continue;
            }
        }
        total = total.saturating_add(len);
    }
    removed
}
