// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Keeps the compiled model copies on disk below a total size. Runs at agent start, before the
//! worker uses them; the least recently used copy goes first, one used in the last week stays.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::util::AgentLog;

const FULL_LIMIT: u64 = 3 << 30;
const LITE_LIMIT: u64 = 1 << 30;
const KEEP_USED: Duration = Duration::from_secs(7 * 24 * 3600);

pub fn limit(lite: bool, used: u64, free: Option<u64>) -> u64 {
    let base = if lite { LITE_LIMIT } else { FULL_LIMIT };
    free.map_or(base, |f| base.min(f.saturating_add(used) / 10))
}

pub fn trim(root: &Path, lite: bool) {
    let copies = copies(root);
    let used: u64 = copies.iter().map(|c| c.1).sum();
    let free = br_core::win32::free_disk_bytes(root).and_then(|b| u64::try_from(b).ok());
    trim_to(copies, used, limit(lite, used, free));
}

fn trim_to(mut copies: Vec<(PathBuf, u64, SystemTime)>, mut used: u64, max: u64) {
    if used <= max {
        return;
    }
    copies.retain(|c| c.2.elapsed().is_ok_and(|age| age > KEEP_USED));
    copies.sort_by_key(|c| c.2);
    let before = used;
    for (path, size, _) in copies {
        if used <= max {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            used = used.saturating_sub(size);
            let _ = std::fs::remove_file(path.with_extension("compiled"));
        }
    }
    if used == before {
        return;
    }
    AgentLog::info(&format!(
        "compiled copies: {} -> {} MB (limit {} MB)",
        before >> 20,
        used >> 20,
        max >> 20
    ));
}

fn copies(root: &Path) -> Vec<(PathBuf, u64, SystemTime)> {
    let mut out = Vec::new();
    let Ok(folders) = std::fs::read_dir(root) else {
        return out;
    };
    for folder in folders.flatten() {
        if !folder.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let Ok(files) = std::fs::read_dir(folder.path()) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
            let Ok(meta) = file.metadata() else {
                continue;
            };
            if ext == "tmp" {
                let _ = std::fs::remove_file(&path);
            } else if meta.is_file() && ext == "blob" {
                out.push((path, meta.len(), meta.modified().unwrap_or(SystemTime::UNIX_EPOCH)));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oldest_copies_go_first_and_a_recent_one_stays() {
        let _why = br_testwhy::why!("0.8.0 step A: compiled copies had no total limit; the least recently used go first and one used in the last week stays, else it is compiled again at every start");
        let root = std::env::var_os("BR_TEST_TMP").map_or_else(std::env::temp_dir, PathBuf::from).join(format!("br-copies-trim-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let dir = root.join("m-0123456789abcdef");
        std::fs::create_dir_all(&dir).unwrap();
        let day = Duration::from_secs(24 * 3600);
        for (name, days) in [("old", 40), ("older", 60), ("new", 1)] {
            let p = dir.join(name).with_extension("blob");
            std::fs::write(&p, [0u8; 100]).unwrap();
            std::fs::write(p.with_extension("compiled"), "1 ms").unwrap();
            let f = std::fs::File::options().write(true).open(&p).unwrap();
            f.set_modified(SystemTime::now() - day * days).unwrap();
        }
        std::fs::write(dir.join("x.77.tmp"), "half").unwrap();

        trim_to(copies(&root), 300, 200);
        let left = |n: &str| dir.join(n).exists();
        assert!(!left("older.blob") && !left("older.compiled"));
        assert!(left("old.blob") && left("new.blob") && !left("x.77.tmp"));

        trim_to(copies(&root), 200, 0);
        assert!(!left("old.blob") && left("new.blob"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_nearly_full_disk_lowers_the_limit() {
        let _why = br_testwhy::why!("0.8.0 step A: compiled copies may use at most a tenth of the free space");
        assert_eq!(FULL_LIMIT, limit(false, 0, None));
        assert_eq!(LITE_LIMIT, limit(true, 0, Some(1 << 40)));
        assert_eq!(1 << 30, limit(false, 0, Some(10 << 30)));
    }
}
