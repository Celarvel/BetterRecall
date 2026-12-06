// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Tamper-evident privacy settings guard (`keys\settings-guard.json` mirrored in
//! `EncryptedStore` `meta.settings_guard`).
//!
//! Stores every key [`br_contracts::weakened_keys`] can report together with a monotonic `seq`
//! and an HMAC-SHA256 authenticated by `KeyVault::derive("betterrecall-settings-guard")`.
//! When the data key becomes available, `check_and_reconcile` picks the highest-`seq` valid
//! copy (file or encrypted store meta), detects deletion/corruption of the guard, and reverts
//! out-of-app edits that lower privacy while keeping changes toward more privacy.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use br_contracts::{DataPaths, Settings, extract_guarded_values, restore_weakened_keys};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::crypto::KeyVault;
use crate::log::Log;
use crate::settings_store::SettingsStore;
use crate::store::EncryptedStore;
use crate::win32;

/// HKDF label for the settings-guard MAC subkey.
pub const GUARD_KEY_LABEL: &str = "betterrecall-settings-guard";

/// `EncryptedStore` `meta` table key holding the authenticated mirror of `settings-guard.json`.
pub const GUARD_META_KEY: &str = "settings_guard";

const GUARD_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct GuardFile {
    v: u32,
    seq: u64,
    values: BTreeMap<String, Value>,
    mac: String,
}

enum Candidate {
    Missing,
    Bad,
    Valid(GuardFile, String),
}

/// Outcome of reconciling `settings.json` against `keys\settings-guard.json` and
/// `EncryptedStore` `meta.settings_guard`.
#[derive(Debug, Clone, PartialEq)]
pub enum GuardCheckOutcome {
    /// Neither guard file nor store meta existed; wrote initial guard (trust on first use).
    FirstUseWritten,
    /// Guard file/meta had a bad MAC or was corrupted and no valid copy existed to restore from.
    /// Will be rebuilt after the next presence-confirmed save.
    BadMac,
    /// Guard matched `settings.json` and no tampering was detected.
    Unchanged,
    /// `settings.json` only had changes toward more privacy; kept them and updated the guard.
    UpdatedStronger,
    /// Guard file or meta was deleted/corrupted, repaired from the valid copy, with no weakened
    /// settings in `settings.json`.
    GuardTampered,
    /// Out-of-app edits weakened one or more guarded keys; they were restored and saved.
    /// `guard_tampered` is true if the guard file or meta was also missing or had a bad MAC.
    Restored {
        keys: Vec<&'static str>,
        updated: Box<Settings>,
        guard_tampered: bool,
    },
    /// Guard check could not run (e.g. data key not loaded, `settings.json` unreadable, or I/O error).
    Skipped(String),
}

pub struct SettingsGuard;

impl SettingsGuard {
    /// Writes `keys\settings-guard.json` (and `meta.settings_guard` when `db` is `Some`),
    /// incrementing `seq` above any existing valid copy.
    pub fn write(
        home: &Path,
        keys: &KeyVault,
        db: Option<&EncryptedStore>,
        settings: &Settings,
    ) -> Result<(), String> {
        let subkey = keys
            .derive(GUARD_KEY_LABEL)
            .map_err(|e| format!("guard key derive failed: {e}"))?;
        let next_seq = max_valid_seq(home, &subkey, db).saturating_add(1);
        write_with_seq(home, &subkey, db, next_seq, settings)
    }

    /// Updates the guard if a valid copy already exists (file or store meta). Used after
    /// strengthening saves so the guard tracks stronger values without overwriting a
    /// tampered/bad-MAC state before a presence-confirmed save.
    pub fn update_if_valid(
        home: &Path,
        keys: &KeyVault,
        db: Option<&EncryptedStore>,
        settings: &Settings,
    ) {
        let Ok(subkey) = keys.derive(GUARD_KEY_LABEL) else {
            return;
        };
        let cur_seq = max_valid_seq(home, &subkey, db);
        if cur_seq == 0 {
            return;
        }
        if let Err(e) = write_with_seq(home, &subkey, db, cur_seq.saturating_add(1), settings) {
            Log::warn_err("settings-guard update failed", &e);
        }
    }

    /// Compares `settings_store.current()` against the highest-`seq` valid guard copy across
    /// `keys\settings-guard.json` and `db` (`meta.settings_guard`). Never blocks start and never
    /// deletes `settings.json`.
    pub fn check_and_reconcile(
        home: &Path,
        keys: &KeyVault,
        settings_store: &SettingsStore,
        db: Option<&EncryptedStore>,
    ) -> GuardCheckOutcome {
        if settings_store.load_error().is_some() {
            return GuardCheckOutcome::Skipped("settings.json unreadable".to_string());
        }
        if br_contracts::developer::active(&settings_store.current()) {
            return GuardCheckOutcome::Skipped("dev mode: guard not enforced".to_string());
        }
        let Ok(subkey) = keys.derive(GUARD_KEY_LABEL) else {
            return GuardCheckOutcome::Skipped("data key not loaded".to_string());
        };
        let path = DataPaths::settings_guard_file(home);

        let file_cand = if !path.exists() {
            Candidate::Missing
        } else {
            match fs::read_to_string(&path) {
                Ok(raw) => match verify_guard_json(&raw, &subkey) {
                    Ok(gf) => Candidate::Valid(gf, raw),
                    Err(why) => {
                        Log::warn(&format!("settings-guard.json invalid ({why})"));
                        Candidate::Bad
                    }
                },
                Err(e) => {
                    Log::warn_err("settings-guard.json could not be read", &e.to_string());
                    return GuardCheckOutcome::Skipped(e.to_string());
                }
            }
        };

        let meta_cand = match db {
            None => Candidate::Missing,
            Some(store) => match store.get_meta(GUARD_META_KEY) {
                Ok(None) => Candidate::Missing,
                Ok(Some(raw)) => match verify_guard_json(&raw, &subkey) {
                    Ok(gf) => Candidate::Valid(gf, raw),
                    Err(why) => {
                        Log::warn(&format!("store meta settings_guard invalid ({why})"));
                        Candidate::Bad
                    }
                },
                Err(e) => {
                    Log::warn_err("store meta settings_guard read failed", &e.to_string());
                    Candidate::Missing
                }
            },
        };

        let guard_tampered = matches!(file_cand, Candidate::Bad)
            || matches!(meta_cand, Candidate::Bad)
            || (matches!(file_cand, Candidate::Missing)
                && matches!(meta_cand, Candidate::Valid(_, _)));

        let current = settings_store.current();

        // Pick authority: highest seq among valid candidates.
        let (auth, rewrite_file, promote_meta): (GuardFile, Option<String>, Option<String>) =
            match (file_cand, meta_cand) {
                (Candidate::Valid(f, f_raw), Candidate::Valid(m, m_raw)) => {
                    if f.seq >= m.seq {
                        let promote = (f.seq > m.seq).then_some(f_raw);
                        (f, None, promote)
                    } else {
                        (m, Some(m_raw), None)
                    }
                }
                (Candidate::Valid(f, f_raw), Candidate::Missing | Candidate::Bad) => {
                    let promote = db.is_some().then_some(f_raw);
                    (f, None, promote)
                }
                (Candidate::Missing | Candidate::Bad, Candidate::Valid(m, m_raw)) => {
                    (m, Some(m_raw), None)
                }
                (Candidate::Missing, Candidate::Missing) => {
                    match write_with_seq(home, &subkey, db, 1, &current) {
                        Ok(()) => return GuardCheckOutcome::FirstUseWritten,
                        Err(e) => {
                            Log::warn_err("settings-guard first-use write failed", &e);
                            return GuardCheckOutcome::Skipped(e);
                        }
                    }
                }
                (Candidate::Bad, Candidate::Missing)
                | (Candidate::Missing, Candidate::Bad)
                | (Candidate::Bad, Candidate::Bad) => {
                    Log::warn(
                        "settings-guard has no valid copy; will rebuild after next presence-confirmed save",
                    );
                    return GuardCheckOutcome::BadMac;
                }
            };

        if let Some(ref raw) = rewrite_file
            && let Err(e) = write_atomic(&path, raw.as_bytes())
        {
            Log::warn_err("settings-guard.json rewrite from meta failed", &e.to_string());
        }
        if let (Some(raw), Some(store)) = (promote_meta, db)
            && let Err(e) = store.set_meta(GUARD_META_KEY, Some(&raw))
        {
            Log::warn_err("settings-guard meta promote failed", &e.to_string());
        }

        let mut reconciled = current;
        let restored = restore_weakened_keys(&auth.values, &mut reconciled);
        if !restored.is_empty() {
            match settings_store.replace(reconciled.clone()) {
                Ok(None) => {}
                Ok(Some(msg)) => {
                    Log::warn(&format!("settings-guard restore validation failed: {msg}"));
                }
                Err(e) => {
                    Log::warn_err("settings-guard restore save failed", &e.to_string());
                }
            }
            if let Err(e) =
                write_with_seq(home, &subkey, db, auth.seq.saturating_add(1), &reconciled)
            {
                Log::warn_err("settings-guard update after restore failed", &e);
            }
            return GuardCheckOutcome::Restored {
                keys: restored,
                updated: Box::new(reconciled),
                guard_tampered,
            };
        }

        let cur_values = extract_guarded_values(&reconciled);
        if cur_values != auth.values {
            if let Err(e) =
                write_with_seq(home, &subkey, db, auth.seq.saturating_add(1), &reconciled)
            {
                Log::warn_err("settings-guard update for stronger settings failed", &e);
            }
            return if guard_tampered {
                GuardCheckOutcome::GuardTampered
            } else {
                GuardCheckOutcome::UpdatedStronger
            };
        }

        if guard_tampered {
            GuardCheckOutcome::GuardTampered
        } else {
            GuardCheckOutcome::Unchanged
        }
    }
}

fn max_valid_seq(home: &Path, subkey: &[u8], db: Option<&EncryptedStore>) -> u64 {
    let mut max_seq = 0u64;
    let path = DataPaths::settings_guard_file(home);
    if let Ok(raw) = fs::read_to_string(&path)
        && let Ok(gf) = verify_guard_json(&raw, subkey)
    {
        max_seq = max_seq.max(gf.seq);
    }
    if let Some(store) = db
        && let Ok(Some(raw)) = store.get_meta(GUARD_META_KEY)
        && let Ok(gf) = verify_guard_json(&raw, subkey)
    {
        max_seq = max_seq.max(gf.seq);
    }
    max_seq
}

fn write_with_seq(
    home: &Path,
    subkey: &[u8],
    db: Option<&EncryptedStore>,
    seq: u64,
    settings: &Settings,
) -> Result<(), String> {
    let values = extract_guarded_values(settings);
    let payload = canonical_mac_payload(seq, &values).map_err(|e| e.to_string())?;
    let mac = hex_lower(&hmac_sha256(subkey, payload.as_bytes()));
    let file = GuardFile {
        v: GUARD_VERSION,
        seq,
        values,
        mac,
    };
    let body = serde_json::to_string_pretty(&file).map_err(|e| e.to_string())?;
    let path = DataPaths::settings_guard_file(home);
    write_atomic(&path, body.as_bytes()).map_err(|e| e.to_string())?;
    if let Some(store) = db
        && let Err(e) = store.set_meta(GUARD_META_KEY, Some(&body))
    {
        Log::warn_err("settings-guard meta write failed", &e.to_string());
    }
    Ok(())
}

fn verify_guard_json(raw: &str, subkey: &[u8]) -> Result<GuardFile, &'static str> {
    let stripped = raw.strip_prefix('\u{FEFF}').unwrap_or(raw);
    let gf: GuardFile = serde_json::from_str(stripped).map_err(|_| "invalid JSON")?;
    if gf.v != GUARD_VERSION {
        return Err("unsupported version");
    }
    if gf.seq == 0 {
        return Err("invalid seq");
    }
    let payload = canonical_mac_payload(gf.seq, &gf.values).map_err(|_| "canonicalize failed")?;
    let expected = hmac_sha256(subkey, payload.as_bytes());
    let Some(given) = decode_hex_32(&gf.mac) else {
        return Err("malformed mac");
    };
    if !ct_eq(&expected, &given) {
        return Err("bad mac");
    }
    Ok(gf)
}

/// Canonical MAC input binding `seq` and sorted `values`.
fn canonical_mac_payload(
    seq: u64,
    values: &BTreeMap<String, Value>,
) -> Result<String, serde_json::Error> {
    let json = serde_json::to_string(values)?;
    Ok(format!("{seq}:{json}"))
}

/// RFC 2104 HMAC-SHA256 using `sha2::Sha256` (no extra dependencies).
pub(crate) fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut k_block = [0u8; BLOCK];
    if key.len() > BLOCK {
        let h = Sha256::digest(key);
        k_block[..32].copy_from_slice(&h);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; BLOCK];
    let mut opad = [0x5cu8; BLOCK];
    for i in 0..BLOCK {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(data);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    let out = outer.finalize();
    let mut res = [0u8; 32];
    res.copy_from_slice(&out);
    res
}

fn ct_eq(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

fn decode_hex_32(hex: &str) -> Option<[u8; 32]> {
    let b = hex.as_bytes();
    if b.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for i in 0..32 {
        let hi = hex_nibble(b[i * 2])?;
        let lo = hex_nibble(b[i * 2 + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

fn hex_nibble(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut tmp_os = path.as_os_str().to_os_string();
    tmp_os.push(".tmp");
    let tmp = PathBuf::from(tmp_os);
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .share_mode(0)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    let res = if path.exists() {
        win32::replace_file(&tmp, path)
    } else {
        win32::move_replace(&tmp, path)
    };
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_home(tag: &str) -> PathBuf {
        let mut dir = std::env::temp_dir();
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        dir.push(format!("br_guard_test_{tag}_{}_{n}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn vault_with_key(home: &Path) -> KeyVault {
        let kv = KeyVault::new(
            home,
            || {
                let mut s = Settings::default();
                s.security.key_protection = "dpapi".to_string();
                s
            },
            None,
            false,
        );
        let _ = kv.try_load_silent().unwrap();
        kv
    }

    fn open_store(home: &Path, kv: &KeyVault) -> EncryptedStore {
        let key = kv.derive("betterrecall-db-test").unwrap().to_vec();
        EncryptedStore::open(home, move || key.clone(), None).unwrap()
    }

    #[test]
    fn guard_round_trip_and_unchanged() {
        let home = temp_home("rt");
        let kv = vault_with_key(&home);
        let db = open_store(&home, &kv);
        let store = SettingsStore::load(&home);

        // Both missing -> first use writes file and store meta.
        assert_eq!(
            SettingsGuard::check_and_reconcile(&home, &kv, &store, Some(&db)),
            GuardCheckOutcome::FirstUseWritten
        );
        assert!(DataPaths::settings_guard_file(&home).exists());
        assert!(db.get_meta(GUARD_META_KEY).unwrap().is_some());

        // Second check sees unchanged.
        assert_eq!(
            SettingsGuard::check_and_reconcile(&home, &kv, &store, Some(&db)),
            GuardCheckOutcome::Unchanged
        );
        drop(db);
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn tampered_file_exclude_own_windows_restored() {
        let home = temp_home("tamper");
        let kv = vault_with_key(&home);
        let db = open_store(&home, &kv);
        let store = SettingsStore::load(&home);
        assert_eq!(
            SettingsGuard::check_and_reconcile(&home, &kv, &store, Some(&db)),
            GuardCheckOutcome::FirstUseWritten
        );

        let mut tampered = store.current();
        tampered.security.exclude_own_windows = false;
        tampered.log.level = "debug".to_string();
        fs::write(
            DataPaths::settings_file(&home),
            serde_json::to_string_pretty(&tampered).unwrap(),
        )
        .unwrap();

        let reloaded = SettingsStore::load(&home);
        let outcome = SettingsGuard::check_and_reconcile(&home, &kv, &reloaded, Some(&db));
        match outcome {
            GuardCheckOutcome::Restored {
                keys,
                updated,
                guard_tampered,
            } => {
                assert!(!guard_tampered);
                assert!(keys.contains(&"security.excludeOwnWindows"));
                assert!(keys.contains(&"log.level"));
                assert!(updated.security.exclude_own_windows);
                assert_eq!(updated.log.level, "error");
            }
            other => panic!("expected Restored, got {other:?}"),
        }
        drop(db);
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn bad_mac_without_meta_treated_as_bad_mac() {
        let home = temp_home("badmac");
        let kv = vault_with_key(&home);
        let store = SettingsStore::load(&home);
        SettingsGuard::write(&home, &kv, None, &store.current()).unwrap();

        let path = DataPaths::settings_guard_file(&home);
        let mut val: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        val["mac"] = Value::String("0".repeat(64));
        fs::write(&path, serde_json::to_string_pretty(&val).unwrap()).unwrap();

        assert_eq!(
            SettingsGuard::check_and_reconcile(&home, &kv, &store, None),
            GuardCheckOutcome::BadMac
        );
        assert!(DataPaths::settings_file(&home).exists());
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn deleted_file_with_meta_present_restores_and_reports_tamper() {
        let home = temp_home("del_meta");
        let kv = vault_with_key(&home);
        let db = open_store(&home, &kv);
        let store = SettingsStore::load(&home);
        assert_eq!(
            SettingsGuard::check_and_reconcile(&home, &kv, &store, Some(&db)),
            GuardCheckOutcome::FirstUseWritten
        );

        // Attacker deletes settings-guard.json AND edits settings.json.
        fs::remove_file(DataPaths::settings_guard_file(&home)).unwrap();
        let mut tampered = store.current();
        tampered.security.exclude_own_windows = false;
        fs::write(
            DataPaths::settings_file(&home),
            serde_json::to_string_pretty(&tampered).unwrap(),
        )
        .unwrap();

        let reloaded = SettingsStore::load(&home);
        match SettingsGuard::check_and_reconcile(&home, &kv, &reloaded, Some(&db)) {
            GuardCheckOutcome::Restored {
                keys,
                updated,
                guard_tampered,
            } => {
                assert!(guard_tampered, "deleted guard file must be reported as tampered");
                assert_eq!(keys, vec!["security.excludeOwnWindows"]);
                assert!(updated.security.exclude_own_windows);
            }
            other => panic!("expected Restored with guard_tampered, got {other:?}"),
        }
        // Guard file was rewritten from meta.
        assert!(DataPaths::settings_guard_file(&home).exists());
        drop(db);
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn garbage_file_with_meta_present_restores_and_reports_tamper() {
        let home = temp_home("garbage_meta");
        let kv = vault_with_key(&home);
        let db = open_store(&home, &kv);
        let store = SettingsStore::load(&home);
        assert_eq!(
            SettingsGuard::check_and_reconcile(&home, &kv, &store, Some(&db)),
            GuardCheckOutcome::FirstUseWritten
        );

        // Attacker overwrites settings-guard.json with garbage AND edits settings.json.
        fs::write(DataPaths::settings_guard_file(&home), "not-json-{{{").unwrap();
        let mut tampered = store.current();
        tampered.log.level = "debug".to_string();
        fs::write(
            DataPaths::settings_file(&home),
            serde_json::to_string_pretty(&tampered).unwrap(),
        )
        .unwrap();

        let reloaded = SettingsStore::load(&home);
        match SettingsGuard::check_and_reconcile(&home, &kv, &reloaded, Some(&db)) {
            GuardCheckOutcome::Restored {
                keys,
                updated,
                guard_tampered,
            } => {
                assert!(guard_tampered);
                assert_eq!(keys, vec!["log.level"]);
                assert_eq!(updated.log.level, "error");
            }
            other => panic!("expected Restored with guard_tampered, got {other:?}"),
        }
        // Guard file was rewritten cleanly.
        let subkey = kv.derive(GUARD_KEY_LABEL).unwrap();
        let raw = fs::read_to_string(DataPaths::settings_guard_file(&home)).unwrap();
        assert!(verify_guard_json(&raw, &subkey).is_ok());
        drop(db);
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn old_valid_file_replayed_loses_to_higher_seq_meta() {
        let home = temp_home("replay");
        let kv = vault_with_key(&home);
        let db = open_store(&home, &kv);
        let store = SettingsStore::load(&home);

        // seq=1: redact_emails is false (default).
        SettingsGuard::write(&home, &kv, Some(&db), &store.current()).unwrap();
        let old_guard_raw = fs::read_to_string(DataPaths::settings_guard_file(&home)).unwrap();

        // seq=2: user strengthens privacy (redact_emails = true).
        let mut stronger = store.current();
        stronger.privacy.redact_emails = true;
        store.replace(stronger.clone()).unwrap();
        SettingsGuard::write(&home, &kv, Some(&db), &stronger).unwrap();

        // Attacker replays old valid seq=1 file AND reverts settings.json to redact_emails=false.
        fs::write(DataPaths::settings_guard_file(&home), &old_guard_raw).unwrap();
        let mut weak = stronger.clone();
        weak.privacy.redact_emails = false;
        fs::write(
            DataPaths::settings_file(&home),
            serde_json::to_string_pretty(&weak).unwrap(),
        )
        .unwrap();

        let reloaded = SettingsStore::load(&home);
        match SettingsGuard::check_and_reconcile(&home, &kv, &reloaded, Some(&db)) {
            GuardCheckOutcome::Restored { keys, updated, .. } => {
                assert_eq!(keys, vec!["privacy.redactEmails"]);
                assert!(updated.privacy.redact_emails);
            }
            other => panic!("expected meta (seq=2) to win and restore, got {other:?}"),
        }
        drop(db);
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn write_while_store_closed_promotes_to_meta_on_reconcile() {
        let home = temp_home("closed_write");
        let kv = vault_with_key(&home);
        let db = open_store(&home, &kv);
        let store = SettingsStore::load(&home);

        // Initial guard written to both file and meta (seq=1).
        assert_eq!(
            SettingsGuard::check_and_reconcile(&home, &kv, &store, Some(&db)),
            GuardCheckOutcome::FirstUseWritten
        );

        // User makes a change while store is closed (db = None): file gets seq=2, meta stays seq=1.
        let mut next = store.current();
        next.privacy.redact_emails = true;
        store.replace(next.clone()).unwrap();
        SettingsGuard::write(&home, &kv, None, &next).unwrap();

        let subkey = kv.derive(GUARD_KEY_LABEL).unwrap();
        let meta_before = verify_guard_json(&db.get_meta(GUARD_META_KEY).unwrap().unwrap(), &subkey).unwrap();
        assert_eq!(meta_before.seq, 1);

        // Next reconcile with store open promotes file (seq=2) into meta.
        assert_eq!(
            SettingsGuard::check_and_reconcile(&home, &kv, &store, Some(&db)),
            GuardCheckOutcome::Unchanged
        );
        let meta_after = verify_guard_json(&db.get_meta(GUARD_META_KEY).unwrap().unwrap(), &subkey).unwrap();
        assert_eq!(meta_after.seq, 2);
        assert_eq!(meta_after.values.get("privacy.redactEmails"), Some(&Value::Bool(true)));
        drop(db);
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn stronger_file_value_kept_and_guard_updated() {
        let home = temp_home("stronger");
        let kv = vault_with_key(&home);
        let db = open_store(&home, &kv);
        let store = SettingsStore::load(&home);
        SettingsGuard::write(&home, &kv, Some(&db), &store.current()).unwrap();

        let mut stronger = store.current();
        stronger.privacy.redact_emails = true;
        stronger.security.unlock_timeout_min = 5;
        fs::write(
            DataPaths::settings_file(&home),
            serde_json::to_string_pretty(&stronger).unwrap(),
        )
        .unwrap();

        let reloaded = SettingsStore::load(&home);
        assert_eq!(
            SettingsGuard::check_and_reconcile(&home, &kv, &reloaded, Some(&db)),
            GuardCheckOutcome::UpdatedStronger
        );
        assert!(reloaded.current().privacy.redact_emails);
        assert_eq!(reloaded.current().security.unlock_timeout_min, 5);

        // Reverting redactEmails back to false out-of-app IS caught because the guard updated.
        let mut reverted = reloaded.current();
        reverted.privacy.redact_emails = false;
        fs::write(
            DataPaths::settings_file(&home),
            serde_json::to_string_pretty(&reverted).unwrap(),
        )
        .unwrap();
        let reloaded2 = SettingsStore::load(&home);
        match SettingsGuard::check_and_reconcile(&home, &kv, &reloaded2, Some(&db)) {
            GuardCheckOutcome::Restored { keys, updated, .. } => {
                assert_eq!(keys, vec!["privacy.redactEmails"]);
                assert!(updated.privacy.redact_emails);
            }
            other => panic!("expected Restored, got {other:?}"),
        }
        drop(db);
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn guard_skips_only_when_developer_mode_is_active() {
        let home = temp_home("devmode-active");
        let kv = vault_with_key(&home);
        let db = open_store(&home, &kv);
        let store = SettingsStore::load(&home);
        SettingsGuard::write(&home, &kv, Some(&db), &store.current()).unwrap();

        // Out-of-app edit turns on developer.mode and weakens excludeOwnWindows.
        let mut tampered = store.current();
        tampered.developer.mode = true;
        tampered.security.exclude_own_windows = false;
        fs::write(
            DataPaths::settings_file(&home),
            serde_json::to_string_pretty(&tampered).unwrap(),
        )
        .unwrap();

        // With machine flag PRESENT (ACTIVE): guard is not enforced and does not restore.
        let reloaded_active = SettingsStore::load(&home);
        br_contracts::developer::with_machine_flag_override(true, || {
            assert_eq!(
                SettingsGuard::check_and_reconcile(&home, &kv, &reloaded_active, Some(&db)),
                GuardCheckOutcome::Skipped("dev mode: guard not enforced".to_string())
            );
        });
        assert!(reloaded_active.current().developer.mode);
        assert!(!reloaded_active.current().security.exclude_own_windows);

        // With machine flag ABSENT (NOT active): guard enforces normally and restores both keys!
        let reloaded_inactive = SettingsStore::load(&home);
        br_contracts::developer::with_machine_flag_override(false, || {
            match SettingsGuard::check_and_reconcile(&home, &kv, &reloaded_inactive, Some(&db)) {
                GuardCheckOutcome::Restored { keys, updated, .. } => {
                    assert!(keys.contains(&"developer.mode"), "keys={keys:?}");
                    assert!(keys.contains(&"security.excludeOwnWindows"), "keys={keys:?}");
                    assert!(!updated.developer.mode);
                    assert!(updated.security.exclude_own_windows);
                }
                other => panic!("expected Restored when flag absent, got {other:?}"),
            }
        });

        drop(db);
        let _ = fs::remove_dir_all(&home);
    }
}
