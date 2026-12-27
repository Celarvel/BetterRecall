// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! What a backup needs to know between runs. Kept in the encrypted store, never in settings.json.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use br_contracts::backup::{BACKUP_KEEP, BackupFailed, BackupMade};
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use super::BackupError;
use super::container::{KdfParams, MasterKey, SALT_BYTES};
use crate::log::Log;
use crate::settings_guard::{decode_hex_32, hex_lower};
use crate::store::EncryptedStore;

pub const META_KEY: &str = "backup_state";
const HOUR_MS: i64 = 60 * 60 * 1000;
const DAY_MS: i64 = 24 * HOUR_MS;

#[derive(Serialize, Deserialize)]
struct Secret {
    salt: String,
    key: String,
    kdf: KdfParams,
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.key.zeroize();
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Kept {
    path: String,
    salt: String,
}

// PRIVACY: folder, interval and key live in the encrypted store, where no other program can change them; settings.json could be edited to send the history somewhere else.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BackupState {
    secret: Option<Secret>,
    pub password_set_ms: Option<i64>,
    pub wrong_tries: i32,
    pub locked_until_ms: i64,
    pub folder: String,
    pub every_days: i32,
    pub last: Option<BackupMade>,
    pub failed: Option<BackupFailed>,
    pub try_after_ms: i64,
    pub stopped: i32,
    pub due_from_ms: i64,
    kept: Vec<Kept>,
}

impl BackupState {
    pub fn load(store: &EncryptedStore) -> Result<Self, BackupError> {
        let Some(raw) = store.get_meta(META_KEY)?.map(Zeroizing::new) else {
            return Ok(Self::default());
        };
        serde_json::from_str(&raw).map_err(|e| BackupError::Internal(format!("backup state: {e}")))
    }

    pub fn save(&self, store: &EncryptedStore) -> Result<(), BackupError> {
        let raw = Zeroizing::new(serde_json::to_string(self).map_err(|e| BackupError::Internal(e.to_string()))?);
        Ok(store.set_meta(META_KEY, Some(&raw))?)
    }

    pub fn password_set(&self) -> bool {
        self.secret.is_some()
    }

    pub fn master(&self) -> Option<MasterKey> {
        let s = self.secret.as_ref()?;
        Some(MasterKey {
            salt: decode_hex_32(&s.salt)?,
            kdf: s.kdf,
            key: Zeroizing::new(Zeroizing::new(decode_hex_32(&s.key)?).to_vec()),
        })
    }

    pub fn set_master(&mut self, m: Option<&MasterKey>, now_ms: i64) {
        self.password_set_ms = m.map(|_| now_ms);
        self.wrong_tries = 0;
        self.locked_until_ms = 0;
        self.secret = m.map(|m| Secret { salt: hex_lower(&m.salt), key: hex_lower(&m.key), kdf: m.kdf });
        if m.is_none() {
            self.every_days = 0;
        }
        self.failed = None;
        self.stopped = 0;
        self.try_after_ms = 0;
    }

    pub fn set_folder(&mut self, folder: &str) {
        if self.folder != folder {
            self.kept.clear();
        }
        self.folder = folder.to_string();
        self.failed = None;
        self.stopped = 0;
        self.try_after_ms = 0;
    }

    pub fn ready(&self) -> bool {
        self.password_set() && !self.folder.is_empty()
    }

    // PRIVACY: a clock that jumps ahead or back must not start one backup after the other: a time in the future counts as due, and every run moves the next one a whole interval on from the clock of that run.
    pub fn due(&mut self, now_ms: i64) -> bool {
        if self.every_days <= 0 || !self.ready() {
            return false;
        }
        let ahead = |t: i64| t > now_ms + 2 * HOUR_MS;
        if ahead(self.try_after_ms) {
            self.try_after_ms = 0;
        }
        if ahead(self.due_from_ms) {
            self.due_from_ms = 0;
        }
        let interval = i64::from(self.every_days) * DAY_MS;
        now_ms >= self.try_after_ms && (self.due_from_ms == 0 || now_ms - self.due_from_ms >= interval - HOUR_MS / 2)
    }

    pub fn succeeded(&mut self, made: BackupMade, master: &MasterKey) {
        self.due_from_ms = made.at_ms;
        self.try_after_ms = 0;
        self.stopped = 0;
        self.failed = None;
        if made.automatic {
            self.kept.push(Kept { path: made.path.clone(), salt: hex_lower(&master.salt) });
        }
        self.last = Some(made);
    }

    pub fn failed(&mut self, now_ms: i64, text: String, automatic: bool) {
        self.try_after_ms = now_ms + HOUR_MS;
        let automatic = automatic || self.failed.as_ref().is_some_and(|f| f.automatic);
        self.failed = Some(BackupFailed { at_ms: now_ms, text, automatic });
    }

    // PRIVACY: only automatic backups that this install wrote and that still start with the salt it used are deleted, never another file at that path.
    pub fn delete_old(&self) -> Vec<String> {
        let extra = self.kept.len().saturating_sub(BACKUP_KEEP);
        let mut gone: Vec<String> = Vec::new();
        for k in &self.kept[..extra] {
            let path = PathBuf::from(&k.path);
            match first_bytes(&path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound && path.parent().is_some_and(Path::is_dir) => gone.push(k.path.clone()),
                Ok(salt) if hex_lower(&salt) != k.salt => {
                    Log::warn("backup: an old automatic backup was replaced by another file and stays");
                    gone.push(k.path.clone());
                }
                Ok(_) => match fs::remove_file(&path) {
                    Ok(()) => {
                        Log::info("backup: an old automatic backup was deleted");
                        gone.push(k.path.clone());
                    }
                    Err(e) => Log::warn_err("backup: an old automatic backup could not be deleted", &e.to_string()),
                },
                Err(e) => Log::warn_err("backup: an old automatic backup could not be read", &e.to_string()),
            }
        }
        gone
    }

    pub fn forget_deleted(&mut self, gone: &[String]) {
        self.kept.retain(|k| !gone.contains(&k.path));
    }
}

fn first_bytes(path: &Path) -> io::Result<[u8; SALT_BYTES]> {
    let mut b = [0u8; SALT_BYTES];
    File::open(path)?.read_exact(&mut b)?;
    Ok(b)
}
