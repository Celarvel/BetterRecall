// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! DPAPI-protected named secrets for integrations (webhook secrets, Home Assistant token); rules refer to them by name only.

use std::path::{Path, PathBuf};
use std::time::SystemTime;
use std::{fs, io};

use zeroize::Zeroizing;

use crate::dpapi_file::DpapiFile;
use crate::log::Log;

pub struct IntegrationSecrets {
    dir: PathBuf,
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

    fn file(&self, name: &str) -> DpapiFile {
        DpapiFile {
            path: self.dir.join(format!("{}{name}.bin", Self::PREFIX)),
            magic: Self::MAGIC,
            description: "BetterRecall integration secret",
            label: "integration secret",
        }
    }

    pub fn changed_at(&self, name: &str) -> Option<SystemTime> {
        if !Self::valid_name(name) {
            return None;
        }
        fs::metadata(self.file(name).path).and_then(|m| m.modified()).ok()
    }

    pub fn names(&self) -> Vec<String> {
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
        // PRIVACY: bind the secret to its name.
        self.file(name).set(Zeroizing::new(format!("{name}\n{value}").into_bytes()))?;
        Log::info("integration secret stored");
        Ok(())
    }

    pub fn clear(&self, name: &str) -> io::Result<()> {
        if !Self::valid_name(name) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "name"));
        }
        if self.file(name).clear()? {
            Log::info("integration secret removed");
        }
        Ok(())
    }

    pub fn read(&self, name: &str) -> Option<String> {
        if !Self::valid_name(name) {
            return None;
        }
        let plain = self.file(name).read()?;
        let (bound, value) = std::str::from_utf8(&plain).ok()?.split_once('\n')?;
        (bound == name).then(|| value.to_string())
    }
}
