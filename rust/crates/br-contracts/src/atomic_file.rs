// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Atomic file replacement that retries while another program holds the target, and the lock for files two processes change.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use windows::Win32::Storage::FileSystem::{REPLACEFILE_IGNORE_MERGE_ERRORS, ReplaceFileW};
use windows::core::PCWSTR;

const RETRIES: u64 = 8;
const RETRY_DELAY_MS: u64 = 25;
const LOCK_TRIES: u32 = 80;

pub fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_with(path, &temp_path(path), bytes, true, |tmp, path| {
        if path.exists() { replace_file(tmp, path) } else { fs::rename(tmp, path) }
    })
}

pub fn write_unsynced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_with(path, &temp_path(path), bytes, false, |tmp, path| fs::rename(tmp, path))
}

pub fn write_with(
    path: &Path,
    tmp: &Path,
    bytes: &[u8],
    fsync: bool,
    publish: impl Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let res = retry(|| write_tmp(tmp, bytes, fsync)).and_then(|()| retry(|| publish(tmp, path)));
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
            Err(_) if tries < LOCK_TRIES => {
                tries += 1;
                thread::sleep(Duration::from_millis(RETRY_DELAY_MS));
            }
            res => return res,
        }
    }
}

fn write_tmp(tmp: &Path, bytes: &[u8], fsync: bool) -> io::Result<()> {
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .open(tmp)
        .inspect_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                let _ = fs::remove_file(tmp);
            }
        })?;
    f.write_all(bytes)?;
    if fsync { f.sync_all() } else { Ok(()) }
}

fn retry(step: impl Fn() -> io::Result<()>) -> io::Result<()> {
    let mut attempt = 0;
    loop {
        match step() {
            Err(e) if attempt < RETRIES && e.kind() != io::ErrorKind::StorageFull => {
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
    fn a_leftover_temp_file_does_not_block_the_next_write_f13() {
        let _why = br_testwhy::why!("F13: key and secret files keep one fixed temp name; a leftover from a crash is replaced, not an error");
        let dir = std::env::temp_dir().join(format!("br-atomic-left-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (path, tmp) = (dir.join("a.bin"), dir.join("a.bin.tmp"));
        fs::write(&tmp, b"old key").unwrap();
        write_with(&path, &tmp, b"new", true, |tmp, path| fs::rename(tmp, path)).unwrap();
        assert_eq!(b"new", fs::read(&path).unwrap().as_slice());
        assert!(!tmp.exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
