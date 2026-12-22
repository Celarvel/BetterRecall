// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Atomic file replacement that retries while another program holds the target, and the lock for files two processes change.

use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION, ERROR_UNABLE_TO_MOVE_REPLACEMENT,
    ERROR_UNABLE_TO_MOVE_REPLACEMENT_2, ERROR_UNABLE_TO_REMOVE_REPLACED,
};
use windows::Win32::Storage::FileSystem::{REPLACEFILE_IGNORE_MERGE_ERRORS, ReplaceFileW};
use windows::core::PCWSTR;

pub const RETRIES: u64 = 8;
const RETRY_DELAY_MS: u64 = 25;
const LEFTOVER_AGE: Duration = Duration::from_secs(24 * 60 * 60);
const LOCK_TRIES: u32 = 80;

pub fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_with(path, &temp_path(path), bytes, true, RETRIES, |tmp, path| {
        if path.exists() { replace_file(tmp, path) } else { fs::rename(tmp, path) }
    })
}

pub fn write_unsynced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_with(path, &temp_path(path), bytes, false, RETRIES, |tmp, path| fs::rename(tmp, path))
}

pub fn write_with(
    path: &Path,
    tmp: &Path,
    bytes: &[u8],
    fsync: bool,
    retries: u64,
    publish: impl Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let res = retry(retries, is_blocked, || write_tmp(tmp, bytes, fsync))
        .and_then(|()| retry(retries, |e| is_blocked(e) || is_half_replaced(e), || publish(tmp, path)));
    if res.is_err() {
        let _ = fs::remove_file(tmp);
    }
    res
}

pub fn temp_path(path: &Path) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    with_suffix(path, &format!(".{}-{n}.tmp", std::process::id()))
}

pub fn sweep_temps(files: &[PathBuf]) -> usize {
    let dirs: BTreeSet<&Path> = files.iter().filter_map(|f| f.parent()).collect();
    let mut removed = 0;
    for dir in dirs {
        if !fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()) {
            continue;
        }
        for e in fs::read_dir(dir).into_iter().flatten().flatten() {
            let ours = temp_target(&e.path()).is_some_and(|t| files.contains(&t));
            let left_over = |m: fs::Metadata| {
                m.is_file() && m.modified().is_ok_and(|t| t.elapsed().is_ok_and(|age| age > LEFTOVER_AGE))
            };
            if ours && e.metadata().is_ok_and(left_over) && fs::remove_file(e.path()).is_ok() {
                removed += 1;
            }
        }
    }
    removed
}

pub fn temps_of(file: &Path) -> Vec<PathBuf> {
    let entries = file.parent().and_then(|dir| fs::read_dir(dir).ok());
    let paths = entries.into_iter().flatten().flatten().map(|e| e.path());
    paths.filter(|p| temp_target(p).is_some_and(|t| t == file)).collect()
}

fn temp_target(tmp: &Path) -> Option<PathBuf> {
    let name = tmp.file_name()?.to_str()?.strip_suffix(".tmp")?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let unique = name.rsplit_once('.').filter(|(_, id)| id.split_once('-').is_some_and(|(pid, n)| digits(pid) && digits(n)));
    Some(tmp.with_file_name(unique.map_or(name, |(file, _)| file)))
}

pub fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

pub fn lock(path: &Path) -> io::Result<File> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let lock = with_suffix(path, ".lock");
    let mut tries = 0;
    loop {
        match OpenOptions::new().write(true).create(true).truncate(false).share_mode(0).open(&lock) {
            Err(e) if tries < LOCK_TRIES && is_held(&e) => {
                tries += 1;
                thread::sleep(Duration::from_millis(RETRY_DELAY_MS));
            }
            res => return res,
        }
    }
}

fn write_tmp(tmp: &Path, bytes: &[u8], fsync: bool) -> io::Result<()> {
    let create = || OpenOptions::new().write(true).create_new(true).share_mode(0).open(tmp);
    let mut f = create().or_else(|e| match e.kind() {
        io::ErrorKind::AlreadyExists => fs::remove_file(tmp).and_then(|()| create()),
        _ => Err(e),
    })?;
    f.write_all(bytes)?;
    if fsync { f.sync_all() } else { Ok(()) }
}

fn is_held(e: &io::Error) -> bool {
    [ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION].iter().any(|c| e.raw_os_error() == Some(c.0 as i32))
}

fn is_blocked(e: &io::Error) -> bool {
    is_held(e) || e.raw_os_error() == Some(ERROR_ACCESS_DENIED.0 as i32)
}

fn is_half_replaced(e: &io::Error) -> bool {
    [ERROR_UNABLE_TO_REMOVE_REPLACED, ERROR_UNABLE_TO_MOVE_REPLACEMENT, ERROR_UNABLE_TO_MOVE_REPLACEMENT_2]
        .iter()
        .any(|c| e.raw_os_error() == Some(c.0 as i32))
}

fn retry(retries: u64, again: impl Fn(&io::Error) -> bool, step: impl Fn() -> io::Result<()>) -> io::Result<()> {
    let mut attempt = 0;
    loop {
        match step() {
            Err(e) if attempt < retries && again(&e) => {
                attempt += 1;
                thread::sleep(Duration::from_millis(RETRY_DELAY_MS * attempt));
            }
            res => return res,
        }
    }
}

pub fn replace_file(source: &Path, target: &Path) -> io::Result<()> {
    let src_w: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let dst_w: Vec<u16> = target.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: src_w and dst_w are NUL-terminated UTF-16 paths valid for the duration of ReplaceFileW.
    unsafe {
        ReplaceFileW(
            PCWSTR(dst_w.as_ptr()),
            PCWSTR(src_w.as_ptr()),
            PCWSTR::null(),
            REPLACEFILE_IGNORE_MERGE_ERRORS,
            None,
            None,
        )
    }
    .map_err(win32_to_io)
}

pub fn win32_to_io(e: windows::core::Error) -> io::Error {
    let raw = e.code().0 as u32;
    if (raw & 0xFFFF_0000) == 0x8007_0000 {
        io::Error::from_raw_os_error((raw & 0xFFFF) as i32)
    } else {
        io::Error::other(e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_write_leaves_no_temp_file_f13() {
        let _why = br_testwhy::why!("F13: most write-then-rename copies left their temp file behind when the rename failed; write_with removes it");
        let dir = std::env::temp_dir().join(format!("br-atomic-{}", std::process::id()));
        let blocked = dir.join("target.json");
        fs::create_dir_all(blocked.join("x")).unwrap();
        assert!(write_unsynced(&blocked, b"{}").is_err());
        assert!(write(&blocked, b"{}").is_err());
        assert_eq!(1, fs::read_dir(&dir).unwrap().count());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_a_held_file_is_retried_dedup080_f4() {
        let _why = br_testwhy::why!("dedup080 F4: lock() and the writers waited up to two seconds on errors that waiting cannot fix; only a held file is retried, and key writers not at all");
        let dir = std::env::temp_dir().join(format!("br-atomic-retry-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("list.json.lock")).unwrap();
        let calls = std::cell::Cell::new(0);
        let count = |retries, code: i32| {
            calls.set(0);
            let _ = retry(retries, is_blocked, || {
                calls.set(calls.get() + 1);
                Err(io::Error::from_raw_os_error(code))
            });
            calls.get()
        };
        assert_eq!([3, 3, 3], [5, 32, 33].map(|c| count(2, c)));
        assert_eq!([1, 1, 1], [2, 112, 183].map(|c| count(2, c)));
        assert_eq!(1, count(0, 32));
        let started = std::time::Instant::now();
        assert!(lock(&dir.join("list.json")).is_err());
        assert!(started.elapsed() < Duration::from_secs(1));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_replace_that_stopped_halfway_is_tried_again_s22() {
        let _why = br_testwhy::why!("s22: ReplaceFileW fails with 1175, 1176 or 1177 when another write of the same file is under way, and after 1176 and 1177 the old file can be gone; the publish step tries again instead of deleting the only copy");
        let dir = std::env::temp_dir().join(format!("br-atomic-half-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("a.json");
        for (code, calls) in [(1175, 2), (1176, 2), (1177, 2), (2, 1)] {
            let tries = std::cell::Cell::new(0);
            let res = write_with(&path, &temp_path(&path), b"new", false, 2, |tmp, path| {
                tries.set(tries.get() + 1);
                let _ = fs::remove_file(path);
                if tries.get() == 1 { Err(io::Error::from_raw_os_error(code)) } else { fs::rename(tmp, path) }
            });
            assert_eq!(calls, tries.get(), "error {code}");
            assert_eq!(calls == 2, res.is_ok() && fs::read(&path).unwrap() == b"new", "error {code}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sweep_removes_only_old_temps_of_known_files_dedup080_f2() {
        let _why = br_testwhy::why!("dedup080 F2: temp files with unique names piled up after crashes; the sweep at agent start removes day-old ones of known files and nothing else; s22 D1: also the fixed temp name of 0.7");
        let dir = std::env::temp_dir().join(format!("br-atomic-sweep-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let known = [dir.join("a.json")];
        let old = std::time::SystemTime::now() - LEFTOVER_AGE * 2;
        let make = |name: &str, aged: bool| {
            let f = File::create(dir.join(name)).unwrap();
            if aged {
                f.set_modified(old).unwrap();
            }
        };
        let kept = ["a.json", "b.json.12-0.tmp", "a.json.12.tmp", "a.json.x-0.tmp", "a.json.12-.tmp", "b.json.tmp"];
        let swept = ["a.json.12-0.tmp", "a.json.tmp"];
        for name in kept.iter().chain(&swept) {
            make(name, true);
        }
        make("a.json.12-1.tmp", false);
        fs::create_dir(dir.join("a.json.12-2.tmp")).unwrap();
        assert_eq!(2, sweep_temps(&known));
        assert!(swept.iter().all(|n| !dir.join(n).exists()));
        assert!(kept.iter().chain(&["a.json.12-1.tmp", "a.json.12-2.tmp"]).all(|n| dir.join(n).exists()));
        make("a.json.tmp", false);
        assert_eq!(0, sweep_temps(&known), "a temp file of a running save stays");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_leftover_temp_file_does_not_block_the_next_write_f13() {
        let _why = br_testwhy::why!("F13: key and secret files keep one fixed temp name; a leftover from a crash is replaced, not an error");
        let dir = std::env::temp_dir().join(format!("br-atomic-left-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (path, tmp) = (dir.join("a.bin"), dir.join("a.bin.tmp"));
        fs::write(&tmp, b"old key").unwrap();
        write_with(&path, &tmp, b"new", true, 0, |tmp, path| fs::rename(tmp, path)).unwrap();
        assert_eq!(b"new", fs::read(&path).unwrap().as_slice());
        assert!(!tmp.exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
