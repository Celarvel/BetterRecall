// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Localhost API bearer token: shown once, only its SHA-256 kept (DPAPI-protected file), plus live server state.

use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use sha2::{Digest, Sha256};
use zeroize::{Zeroize, Zeroizing};

use crate::dpapi_file::DpapiFile;
use crate::log::Log;
use crate::settings_guard::{ct_eq, hex_lower};
use crate::win32;

pub struct LocalApiShared {
    file: Option<DpapiFile>,
    hash: Mutex<Option<Option<[u8; 32]>>>,
    generation: AtomicU64,
    port: AtomicU32,
}

impl LocalApiShared {
    const MAGIC: [u8; 4] = *b"BRT1";
    pub const TOKEN_PREFIX: &'static str = "brla_";

    pub fn new(home: Option<&Path>) -> Self {
        Self {
            file: home.map(|h| DpapiFile {
                path: h.join("keys").join("localapi-token.bin"),
                magic: Self::MAGIC,
                description: "BetterRecall localhost API token",
                label: "local api token",
            }),
            hash: Mutex::new(None),
            generation: AtomicU64::new(0),
            port: AtomicU32::new(0),
        }
    }

    fn load(&self) -> Option<[u8; 32]> {
        self.file.as_ref()?.read()?.as_slice().try_into().ok()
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
        ct_eq(&Self::hash_token(presented), &want)
    }

    pub fn regenerate(&self) -> Result<String, String> {
        let Some(file) = self.file.as_ref() else {
            return Err("No data folder.".to_string());
        };
        let mut raw = [0u8; 32];
        win32::fill_random(&mut raw);
        let token = format!("{}{}", Self::TOKEN_PREFIX, *Zeroizing::new(hex_lower(&raw)));
        raw.zeroize();
        let hash = Self::hash_token(&token);
        // PRIVACY: only the token's SHA-256 is stored, DPAPI-protected for this user; the token itself is returned once.
        file.set(Zeroizing::new(hash.to_vec()))?;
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
