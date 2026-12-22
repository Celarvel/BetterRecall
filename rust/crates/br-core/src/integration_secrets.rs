// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! DPAPI-protected named secrets for integrations (webhook secrets, Home Assistant token); rules refer to them by name only.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use zeroize::Zeroize;

use crate::log::Log;
use crate::win32;

pub struct IntegrationSecrets {
    dir: PathBuf,
    gate: Mutex<()>,
}

impl IntegrationSecrets {
    pub const MAX_LENGTH: usize = 4096;
    pub const MAX_NAME: usize = 32;
    pub const HOME_ASSISTANT: &'static str = "home_assistant";
    const MAGIC: [u8; 4] = *b"BRI1";
    const PREFIX: &'static str = "integration-";

    pub fn new(home: &Path) -> Self {
        Self {
            dir: home.join("keys"),
            gate: Mutex::new(()),
        }
    }

    pub fn valid_name(name: &str) -> bool {
        (1..=Self::MAX_NAME).contains(&name.len())
            && name
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_' || c == b'-')
    }

    pub fn valid_value(value: &str) -> bool {
        (1..=Self::MAX_LENGTH).contains(&value.len())
            && value.trim().len() == value.len()
            && value.chars().all(|c| c > ' ' && (c as u32) < 127)
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dir.join(format!("{}{name}.bin", Self::PREFIX))
    }

    pub fn changed_at(&self, name: &str) -> Option<SystemTime> {
        if !Self::valid_name(name) {
            return None;
        }
        fs::metadata(self.file(name)).and_then(|m| m.modified()).ok()
    }

    pub fn names(&self) -> Vec<String> {
        let _g = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        let mut out: Vec<String> = fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let n = e.file_name().to_string_lossy().into_owned();
                let name = n.strip_prefix(Self::PREFIX)?.strip_suffix(".bin")?.to_string();
                Self::valid_name(&name).then_some(name)
            })
            .collect();
        out.sort();
        out
    }

    pub fn set(&self, name: &str, value: &str) -> Result<(), String> {
        if !Self::valid_name(name) {
            return Err("Invalid secret name.".to_string());
        }
        if !Self::valid_value(value) {
            return Err("Invalid secret.".to_string());
        }
        // PRIVACY: bind the secret to its name and zeroize the plaintext buffer right after DPAPI protection.
        let mut plain = format!("{name}\n{value}").into_bytes();
        let res = win32::dpapi_protect(&plain, "BetterRecall integration secret");
        plain.zeroize();
        let blob = res.map_err(|code| format!("DPAPI protect failed ({code})."))?;
        let mut bytes = Vec::with_capacity(4 + blob.len());
        bytes.extend_from_slice(&Self::MAGIC);
        bytes.extend_from_slice(&blob);
        let _g = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        let file = self.file(name);
        let tmp = PathBuf::from(format!("{}.tmp", file.display()));
        fs::write(&tmp, &bytes).map_err(|e| e.to_string())?;
        win32::move_replace(&tmp, &file).map_err(|e| e.to_string())?;
        Log::info("integration secret stored");
        Ok(())
    }

    pub fn clear(&self, name: &str) -> io::Result<()> {
        if !Self::valid_name(name) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "name"));
        }
        let _g = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        let file = self.file(name);
        if !file.exists() {
            return Ok(());
        }
        // PRIVACY: overwrite the stored secret with random bytes and sync before unlinking it.
        let len = fs::metadata(&file).map(|m| m.len() as usize).unwrap_or(16);
        let mut noise = vec![0u8; len.max(16)];
        win32::fill_random(&mut noise);
        if let Ok(mut f) = OpenOptions::new().write(true).open(&file) {
            let _ = f.write_all(&noise);
            let _ = f.sync_all();
        }
        match fs::remove_file(&file) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => {
                Log::info("integration secret removed");
                Ok(())
            }
        }
    }

    pub fn read(&self, name: &str) -> Option<String> {
        if !Self::valid_name(name) {
            return None;
        }
        let bytes = {
            let _g = self.gate.lock().unwrap_or_else(|e| e.into_inner());
            fs::read(self.file(name)).ok()?
        };
        if bytes.len() < 5 || bytes[..4] != Self::MAGIC {
            Log::warn("integration secret file damaged");
            return None;
        }
        let mut plain = win32::dpapi_unprotect(&bytes[4..]).ok()?;
        let out = std::str::from_utf8(&plain)
            .ok()
            .and_then(|t| t.split_once('\n'))
            .filter(|(bound, _)| *bound == name)
            .map(|(_, v)| v.to_string());
        // PRIVACY: zeroize decrypted secret bytes before returning.
        plain.zeroize();
        out
    }
}
