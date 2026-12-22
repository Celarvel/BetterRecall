// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! One secret in a file that only this Windows user can read: 4 magic bytes, then the DPAPI blob.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

use zeroize::Zeroizing;

use crate::log::Log;
use crate::{atomic_file, win32};

static GATE: Mutex<()> = Mutex::new(());

fn gate() -> MutexGuard<'static, ()> {
    GATE.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) struct DpapiFile {
    pub path: PathBuf,
    pub magic: [u8; 4],
    pub description: &'static str,
    pub label: &'static str,
}

impl DpapiFile {
    pub fn exists(&self) -> bool {
        let _g = gate();
        self.path.exists()
    }

    // PRIVACY: the plaintext buffer is zeroized right after DPAPI protection.
    pub fn set(&self, plain: Zeroizing<Vec<u8>>) -> Result<(), String> {
        let blob = win32::dpapi_protect(&plain, self.description)
            .map_err(|code| format!("DPAPI protect failed ({code})."))?;
        drop(plain);
        let bytes = [&self.magic[..], &blob].concat();
        let _g = gate();
        atomic_file::write_secret(&self.path, &bytes, true, win32::move_replace)
            .map_err(|e| e.to_string())
    }

    pub fn clear(&self) -> io::Result<bool> {
        let _g = gate();
        if !self.path.exists() {
            return Ok(false);
        }
        // PRIVACY: overwrite the stored secret with random bytes and sync before unlinking it.
        let len = fs::metadata(&self.path).map(|m| m.len() as usize).unwrap_or(16);
        let mut noise = vec![0u8; len.max(16)];
        win32::fill_random(&mut noise);
        if let Ok(mut f) = OpenOptions::new().write(true).open(&self.path) {
            let _ = f.write_all(&noise);
            let _ = f.sync_all();
        }
        match fs::remove_file(&self.path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                Log::warn_err(&format!("{} delete failed", self.label), &format!("{:?}", e.kind()));
                Err(e)
            }
            _ => Ok(true),
        }
    }

    pub fn read(&self) -> Option<Zeroizing<Vec<u8>>> {
        self.read_magic(&[self.magic]).map(|(_, plain)| plain)
    }

    pub fn read_magic(&self, known: &[[u8; 4]]) -> Option<([u8; 4], Zeroizing<Vec<u8>>)> {
        let bytes = {
            let _g = gate();
            fs::read(&self.path).ok()?
        };
        let Some((magic, blob)) = bytes
            .split_first_chunk::<4>()
            .filter(|(m, blob)| known.contains(m) && !blob.is_empty())
        else {
            Log::warn(&format!("{} file damaged", self.label));
            return None;
        };
        match win32::dpapi_unprotect(blob) {
            Ok(plain) => Some((*magic, Zeroizing::new(plain))),
            Err(_) => {
                Log::warn(&format!("{} file cannot be decrypted", self.label));
                None
            }
        }
    }
}
