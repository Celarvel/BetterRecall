// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! DPAPI-protected cloud API key store bound to provider and endpoint (`ApiKeyStore.cs`).

use std::io;
use std::path::Path;

use br_contracts::{AiDefaults, AiSettings, DataPaths};
use zeroize::Zeroizing;

use crate::dpapi_file::DpapiFile;
use crate::log::Log;

pub struct ApiKeyStore {
    file: DpapiFile,
}

impl ApiKeyStore {
    pub const MAX_LENGTH: usize = 4096;
    const MAGIC: [u8; 4] = *b"BRA2";
    const LEGACY_MAGIC: [u8; 4] = *b"BRA1";

    pub fn new(home: &Path) -> Self {
        Self {
            file: DpapiFile {
                path: DataPaths::ai_key_file(home),
                magic: Self::MAGIC,
                description: "BetterRecall cloud describe key",
                label: "API key",
            },
        }
    }

    pub fn binding(a: &AiSettings) -> String {
        format!("{}|{}", a.provider, AiDefaults::effective_endpoint(a)).to_lowercase()
    }

    pub fn is_set(&self) -> bool {
        self.file.exists()
    }

    pub fn valid(key: Option<&str>) -> bool {
        let Some(k) = key else {
            return false;
        };
        let len = k.encode_utf16().count();
        (1..=Self::MAX_LENGTH).contains(&len)
            && k.trim().len() == k.len()
            && k.chars().all(|c| c > ' ' && (c as u32) < 127)
    }

    pub fn set(&self, key: &str, bound_to: &AiSettings) -> Result<(), String> {
        if !Self::valid(Some(key)) {
            return Err("Invalid API key.".to_string());
        }
        // PRIVACY: bind the API key to provider+endpoint.
        self.file.set(Zeroizing::new(format!("{}\n{key}", Self::binding(bound_to)).into_bytes()))?;
        Log::info("cloud describe API key stored");
        Ok(())
    }

    pub fn clear(&self) -> io::Result<()> {
        if self.file.clear()? {
            Log::info("cloud describe API key removed");
        }
        Ok(())
    }

    pub fn read(&self, a: &AiSettings) -> Option<String> {
        let (magic, plain) = self.file.read_magic(&[Self::MAGIC, Self::LEGACY_MAGIC])?;
        let text = std::str::from_utf8(&plain).ok()?;
        if magic == Self::LEGACY_MAGIC {
            if !a.endpoint.trim().is_empty() {
                Log::info("API key predates endpoint binding: enter it again for a custom endpoint");
                return None;
            }
            if Self::legacy_provider(text) != Some(a.provider.as_str()) {
                Log::info("API key predates provider binding and does not look like a key for this provider: enter it again");
                return None;
            }
            return Some(text.to_string());
        }
        // PRIVACY: refuse to hand an API key to a different provider or custom endpoint than the one it was bound to.
        match text.split_once('\n') {
            Some((bound, key)) if bound == Self::binding(a) => Some(key.to_string()),
            _ => {
                Log::info("API key was entered for another provider or endpoint");
                None
            }
        }
    }

    pub fn legacy_provider(key: &str) -> Option<&'static str> {
        if key.starts_with("sk-ant-") {
            Some(AiDefaults::CLAUDE)
        } else if key.starts_with("AIza") {
            Some(AiDefaults::GEMINI)
        } else if key.starts_with("sk-") {
            Some(AiDefaults::OPEN_AI)
        } else {
            None
        }
    }
}
