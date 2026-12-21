// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Localhost API bearer token: shown once, only its SHA-256 kept (DPAPI-protected file), plus live server state.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use sha2::{Digest, Sha256};
use zeroize::Zeroize;

use crate::log::Log;
use crate::win32;

pub struct LocalApiShared {
    file: Option<PathBuf>,
    hash: Mutex<Option<Option<[u8; 32]>>>,
    generation: AtomicU64,
    port: AtomicU32,
}

impl LocalApiShared {
    const MAGIC: [u8; 4] = *b"BRT1";
    pub const TOKEN_PREFIX: &'static str = "brla_";

    pub fn new(home: Option<&Path>) -> Self {
        Self {
            file: home.map(|h| h.join("keys").join("localapi-token.bin")),
            hash: Mutex::new(None),
            generation: AtomicU64::new(0),
            port: AtomicU32::new(0),
        }
    }

    fn load(&self) -> Option<[u8; 32]> {
        let file = self.file.as_ref()?;
        let bytes = fs::read(file).ok()?;
        if bytes.len() < 5 || bytes[..4] != Self::MAGIC {
            Log::warn("local api token file damaged");
            return None;
        }
        let plain = win32::dpapi_unprotect(&bytes[4..]).ok()?;
        <[u8; 32]>::try_from(plain.as_slice()).ok()
    }

    fn stored_hash(&self) -> Option<[u8; 32]> {
        let mut g = self.hash.lock().unwrap_or_else(|e| e.into_inner());
        if g.is_none() {
            *g = Some(self.load());
        }
        g.unwrap_or(None)
    }

    pub fn token_set(&self) -> bool {
        self.stored_hash().is_some()
    }

    pub fn hash_token(token: &str) -> [u8; 32] {
        Sha256::digest(token.as_bytes()).into()
    }

    pub fn verify(&self, presented: &str) -> bool {
        let Some(want) = self.stored_hash() else {
            return false;
        };
        if presented.is_empty() || presented.len() > 256 {
            return false;
        }
        let got = Self::hash_token(presented);
        let mut diff = 0u8;
        for (a, b) in got.iter().zip(want.iter()) {
            diff |= a ^ b;
        }
        diff == 0
    }

    pub fn regenerate(&self) -> Result<String, String> {
        let Some(file) = self.file.as_ref() else {
            return Err("No data folder.".to_string());
        };
        let mut raw = [0u8; 32];
        win32::fill_random(&mut raw);
        let mut token = String::with_capacity(Self::TOKEN_PREFIX.len() + 64);
        token.push_str(Self::TOKEN_PREFIX);
        for b in raw {
            token.push_str(&format!("{b:02x}"));
        }
        raw.zeroize();
        let hash = Self::hash_token(&token);
        // PRIVACY: only the token's SHA-256 is stored, DPAPI-protected for this user; the token itself is returned once.
        let blob = win32::dpapi_protect(&hash, "BetterRecall localhost API token")
            .map_err(|code| format!("DPAPI protect failed ({code})."))?;
        let mut bytes = Vec::with_capacity(4 + blob.len());
        bytes.extend_from_slice(&Self::MAGIC);
        bytes.extend_from_slice(&blob);
        if let Some(dir) = file.parent() {
            fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let tmp = PathBuf::from(format!("{}.tmp", file.display()));
        fs::write(&tmp, &bytes).map_err(|e| e.to_string())?;
        win32::move_replace(&tmp, file).map_err(|e| e.to_string())?;
        *self.hash.lock().unwrap_or_else(|e| e.into_inner()) = Some(Some(hash));
        self.generation.fetch_add(1, Ordering::AcqRel);
        Log::info("local api token regenerated");
        Ok(token)
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    pub fn set_listening(&self, port: u16) {
        self.port.store(u32::from(port), Ordering::Release);
    }

    pub fn listening_port(&self) -> u16 {
        self.port.load(Ordering::Acquire) as u16
    }
}
