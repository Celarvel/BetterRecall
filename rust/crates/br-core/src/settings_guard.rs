// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Tamper-evident privacy settings guard (`keys\settings-guard.json` mirrored in
//! `EncryptedStore` `meta.settings_guard`).

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use br_contracts::{
    DataPaths, Settings, extract_guarded_values, restore_weakened_keys_trusting,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::crypto::KeyVault;
use crate::log::Log;
use crate::settings_store::SettingsStore;
use crate::store::EncryptedStore;
use crate::win32;

pub const GUARD_KEY_LABEL: &str = "betterrecall-settings-guard";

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

#[derive(Debug, Clone, PartialEq)]
pub enum GuardCheckOutcome {
    FirstUseWritten,
    BadMac,
    Unchanged,
    UpdatedStronger,
    GuardTampered,
    Restored {
        keys: Vec<&'static str>,
        updated: Box<Settings>,
        guard_tampered: bool,
    },
    Skipped(String),
}

pub struct SettingsGuard;

impl SettingsGuard {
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

    // PRIVACY: compare the file and encrypted-DB copies by highest verified seq and restore any weakened privacy keys.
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

        // PRIVACY: if neither copy has a valid HMAC, do not silently trust tampered settings; wait for a presence-confirmed save.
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

        let mut trust_missing: Vec<&'static str> = Vec::new();
        if !auth.values.contains_key("gate.enabled")
            && current.gate.enabled
            && DataPaths::gate_rules_file(home).exists()
        {
            trust_missing.push("gate.enabled");
        }
        if !auth.values.contains_key("integrations.http") && current.integrations.http {
            // PRIVACY: check guarded allowHosts from auth.values when present so tampering cannot forge migration eligibility.
            let had_hosts = match auth.values.get("gate.allowHosts") {
                Some(v) => v
                    .as_array()
                    .is_some_and(|a| a.iter().any(|h| h.as_str().is_some_and(|s| !s.trim().is_empty()))),
                None => current.gate.allow_hosts.iter().any(|h| !h.trim().is_empty()),
            };
            if had_hosts {
                trust_missing.push("integrations.http");
            }
        }
        let mut reconciled = current;
        let restored = restore_weakened_keys_trusting(&auth.values, &trust_missing, &mut reconciled);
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
    let mac = hex_lower(&win32::hmac_sha256(subkey, payload.as_bytes()));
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

// PRIVACY: verify the HMAC-SHA256 in constant time over canonical seq:values so forged or rolled-back guards are rejected.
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
    let expected = win32::hmac_sha256(subkey, payload.as_bytes());
    let Some(given) = decode_hex_32(&gf.mac) else {
        return Err("malformed mac");
    };
    if !ct_eq(&expected, &given) {
        return Err("bad mac");
    }
    Ok(gf)
}

fn canonical_mac_payload(
    seq: u64,
    values: &BTreeMap<String, Value>,
) -> Result<String, serde_json::Error> {
    let json = serde_json::to_string(values)?;
    Ok(format!("{seq}:{json}"))
}

pub(crate) fn ct_eq(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

pub(crate) fn hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

pub(crate) fn decode_hex_32(hex: &str) -> Option<[u8; 32]> {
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

pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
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
        let _why = br_testwhy::why!("PRIVACY tag (settings_guard.rs): first-use writes HMAC-signed settings-guard.json and DB meta mirror, then reconciles unchanged (agents.md 3.4)");
        let home = temp_home("rt");
        let kv = vault_with_key(&home);
        let db = open_store(&home, &kv);
        let store = SettingsStore::load(&home);

        assert_eq!(
            SettingsGuard::check_and_reconcile(&home, &kv, &store, Some(&db)),
            GuardCheckOutcome::FirstUseWritten
        );
        assert!(DataPaths::settings_guard_file(&home).exists());
        assert!(db.get_meta(GUARD_META_KEY).unwrap().is_some());

        assert_eq!(
            SettingsGuard::check_and_reconcile(&home, &kv, &store, Some(&db)),
            GuardCheckOutcome::Unchanged
        );
        drop(db);
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn tampered_file_exclude_own_windows_restored() {
        let _why = br_testwhy::why!("PRIVACY tag (settings_guard.rs): out-of-app weakening edits to guarded privacy keys are detected and restored on load (agents.md 3.4)");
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
        let _why = br_testwhy::why!("PRIVACY tag (settings_guard.rs): forged HMAC in settings-guard.json without a valid DB mirror must return BadMac (agents.md 3.4)");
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
        let _why = br_testwhy::why!("PRIVACY tag (settings_guard.rs): deleting settings-guard.json recovers from encrypted DB meta, restores keys and flags guard_tampered (agents.md 3.4)");
        let home = temp_home("del_meta");
        let kv = vault_with_key(&home);
        let db = open_store(&home, &kv);
        let store = SettingsStore::load(&home);
        assert_eq!(
            SettingsGuard::check_and_reconcile(&home, &kv, &store, Some(&db)),
            GuardCheckOutcome::FirstUseWritten
        );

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
        assert!(DataPaths::settings_guard_file(&home).exists());
        drop(db);
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn garbage_file_with_meta_present_restores_and_reports_tamper() {
        let _why = br_testwhy::why!("PRIVACY tag (settings_guard.rs): corrupting settings-guard.json recovers from encrypted DB meta, rewrites guard and flags guard_tampered (agents.md 3.4)");
        let home = temp_home("garbage_meta");
        let kv = vault_with_key(&home);
        let db = open_store(&home, &kv);
        let store = SettingsStore::load(&home);
        assert_eq!(
            SettingsGuard::check_and_reconcile(&home, &kv, &store, Some(&db)),
            GuardCheckOutcome::FirstUseWritten
        );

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
        let subkey = kv.derive(GUARD_KEY_LABEL).unwrap();
        let raw = fs::read_to_string(DataPaths::settings_guard_file(&home)).unwrap();
        assert!(verify_guard_json(&raw, &subkey).is_ok());
        drop(db);
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn old_valid_file_replayed_loses_to_higher_seq_meta() {
        let _why = br_testwhy::why!("PRIVACY tag (settings_guard.rs): monotonic seq prevents replaying an older valid settings-guard.json against higher-seq DB meta (agents.md 3.4)");
        let home = temp_home("replay");
        let kv = vault_with_key(&home);
        let db = open_store(&home, &kv);
        let store = SettingsStore::load(&home);

        SettingsGuard::write(&home, &kv, Some(&db), &store.current()).unwrap();
        let old_guard_raw = fs::read_to_string(DataPaths::settings_guard_file(&home)).unwrap();

        let mut stronger = store.current();
        stronger.privacy.redact_emails = true;
        store.replace(stronger.clone()).unwrap();
        SettingsGuard::write(&home, &kv, Some(&db), &stronger).unwrap();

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
        let _why = br_testwhy::why!("PRIVACY tag (settings_guard.rs): a higher-seq guard written while the store is closed promotes to DB meta on reconcile (agents.md 3.4)");
        let home = temp_home("closed_write");
        let kv = vault_with_key(&home);
        let db = open_store(&home, &kv);
        let store = SettingsStore::load(&home);

        assert_eq!(
            SettingsGuard::check_and_reconcile(&home, &kv, &store, Some(&db)),
            GuardCheckOutcome::FirstUseWritten
        );

        let mut next = store.current();
        next.privacy.redact_emails = true;
        store.replace(next.clone()).unwrap();
        SettingsGuard::write(&home, &kv, None, &next).unwrap();

        let subkey = kv.derive(GUARD_KEY_LABEL).unwrap();
        let meta_before = verify_guard_json(&db.get_meta(GUARD_META_KEY).unwrap().unwrap(), &subkey).unwrap();
        assert_eq!(meta_before.seq, 1);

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
        let _why = br_testwhy::why!("PRIVACY tag (settings_guard.rs): out-of-app edits that strengthen privacy are kept and advance the guard sequence (agents.md 3.4)");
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
        let _why = br_testwhy::why!("PRIVACY tag (settings_guard.rs): SettingsGuard skips only when Developer Mode is active with HKLM flag, else restores developer.mode (agents.md 3.4)");
        let home = temp_home("devmode-active");
        let kv = vault_with_key(&home);
        let db = open_store(&home, &kv);
        let store = SettingsStore::load(&home);
        SettingsGuard::write(&home, &kv, Some(&db), &store.current()).unwrap();

        let mut tampered = store.current();
        tampered.developer.mode = true;
        tampered.security.exclude_own_windows = false;
        fs::write(
            DataPaths::settings_file(&home),
            serde_json::to_string_pretty(&tampered).unwrap(),
        )
        .unwrap();

        let reloaded_active = SettingsStore::load(&home);
        br_contracts::developer::with_machine_flag_override(true, || {
            assert_eq!(
                SettingsGuard::check_and_reconcile(&home, &kv, &reloaded_active, Some(&db)),
                GuardCheckOutcome::Skipped("dev mode: guard not enforced".to_string())
            );
        });
        assert!(reloaded_active.current().developer.mode);
        assert!(!reloaded_active.current().security.exclude_own_windows);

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
