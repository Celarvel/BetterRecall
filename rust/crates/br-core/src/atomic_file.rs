// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Atomic file replacement that retries while another program holds the target.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use crate::win32;

const RETRIES: u64 = 8;
const RETRY_DELAY_MS: u64 = 25;

pub fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut tmp_os = path.as_os_str().to_os_string();
    tmp_os.push(".tmp");
    let tmp = PathBuf::from(tmp_os);
    let res = retry(|| write_tmp(&tmp, bytes)).and_then(|()| {
        retry(|| {
            if path.exists() {
                win32::replace_file(&tmp, path)
            } else {
                win32::move_replace(&tmp, path)
            }
        })
    });
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}

fn write_tmp(tmp: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .share_mode(0)
        .open(tmp)?;
    f.write_all(bytes)?;
    f.sync_all()
}

fn retry(mut step: impl FnMut() -> io::Result<()>) -> io::Result<()> {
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
