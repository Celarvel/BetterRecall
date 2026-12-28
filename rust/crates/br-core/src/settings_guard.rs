// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Tamper-evident privacy settings guard (`keys\settings-guard.json` mirrored in
//! `EncryptedStore` `meta.settings_guard`).

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use br_contracts::bypass::{BYPASS_KEY, BypassFeature, BypassTerms};
use br_contracts::{
    DataPaths, KEY_PROTECTION, Settings, UNLOCK_METHOD, extract_guarded_values, key_protection_weaker,
    restore_weakened_keys_trusting,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::atomic_file;
use crate::bypass_ends::{self, Saved};
use crate::crypto::KeyVault;
use crate::log::Log;
use crate::settings_store::SettingsStore;
use crate::store::EncryptedStore;
use crate::win32;

pub const GUARD_KEY_LABEL: &str = "betterrecall-settings-guard";

pub const GUARD_META_KEY: &str = "settings_guard";

const GUARD_VERSION: u32 = 1;
const READ_RETRIES: usize = 5;
const READ_RETRY_WAIT: Duration = Duration::from_millis(50);

static BASELINE_WRITE: Mutex<()> = Mutex::new(());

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
        let _g = BASELINE_WRITE.lock().unwrap_or_else(|e| e.into_inner());
        let next_seq = newest_valid(home, &subkey, db).map_or(1, |g| g.seq.saturating_add(1));
        write_with_seq(home, &subkey, db, next_seq, settings)
    }

    // PRIVACY: Only the keys that changed go into the signed baseline, so an out-of-app edit that was not checked yet is still found later.
    pub fn record_change(
        home: &Path,
        keys: &KeyVault,
        db: Option<&EncryptedStore>,
        store: &SettingsStore,
        old: &Settings,
        new: &Settings,
    ) {
        let before = extract_guarded_values(old);
        let after = extract_guarded_values(new);
        if before == after {
            return;
        }
        let Ok(subkey) = keys.derive(GUARD_KEY_LABEL) else {
            return;
        };
        // LOCK: BASELINE_WRITE covers reading the newest copy, merging and writing, so two changes cannot lose each other.
        let _g = BASELINE_WRITE.lock().unwrap_or_else(|e| e.into_inner());
        let Some(mut base) = newest_valid(home, &subkey, db) else {
            return;
        };
        let approved = store.take_approved();
        for (k, v) in &after {
            if before.get(k) != Some(v) || approved.contains(k.as_str()) {
                base.values.insert(k.clone(), v.clone());
            }
        }
        if let Err(e) = write_values(home, &subkey, db, base.seq.saturating_add(1), base.values) {
            Log::warn_err("settings-guard update failed", &e);
            store.approve_weaker(&approved.into_iter().collect::<Vec<_>>());
        }
    }

    pub fn confirm(
        home: &Path,
        keys: &KeyVault,
        db: Option<&EncryptedStore>,
        settings: &Settings,
        weakened: &[&'static str],
    ) -> Result<(), String> {
        let subkey = keys
            .derive(GUARD_KEY_LABEL)
            .map_err(|e| format!("guard key derive failed: {e}"))?;
        let _g = BASELINE_WRITE.lock().unwrap_or_else(|e| e.into_inner());
        let Some(mut base) = newest_valid(home, &subkey, db) else {
            return write_with_seq(home, &subkey, db, 1, settings);
        };
        let now = extract_guarded_values(settings);
        let mut stale = false;
        for &k in weakened {
            if let Some(v) = now.get(k)
                && base.values.get(k) != Some(v)
            {
                base.values.insert(k.to_string(), v.clone());
                stale = true;
            }
        }
        if !stale {
            return Ok(());
        }
        write_values(home, &subkey, db, base.seq.saturating_add(1), base.values)
    }

    // PRIVACY: compare the file and encrypted-DB copies by highest verified seq and restore any weakened privacy keys.
    pub fn check_and_reconcile(
        home: &Path,
        keys: &KeyVault,
        settings_store: &SettingsStore,
        db: Option<&EncryptedStore>,
    ) -> GuardCheckOutcome {
        let changing = settings_store.approved(KEY_PROTECTION);
        drop_unsigned_bypass(home, keys, settings_store, db);
        let outcome = Self::reconcile(home, keys, settings_store, db);
        if matches!(outcome, GuardCheckOutcome::BadMac | GuardCheckOutcome::FirstUseWritten) {
            end_bypass(settings_store, db, "its signature is missing or damaged");
        }
        load_bypass(home, keys, settings_store, db);
        if !changing
            && matches!(
                outcome,
                GuardCheckOutcome::FirstUseWritten | GuardCheckOutcome::UpdatedStronger | GuardCheckOutcome::Unchanged
            )
        {
            show_passphrase_in_use(home, keys, settings_store, db);
        }
        outcome
    }

    // PRIVACY: a stored bypass needs its signature in Developer Mode too, where the rest of the guard is off.
    pub fn settle_bypass(
        home: &Path,
        keys: &KeyVault,
        settings_store: &SettingsStore,
        db: Option<&EncryptedStore>,
    ) {
        drop_unsigned_bypass(home, keys, settings_store, db);
        load_bypass(home, keys, settings_store, db);
    }

    fn reconcile(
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
        let wrap = keys.protection();
        let path = DataPaths::settings_guard_file(home);
        // LOCK: Held from reading the baseline to writing it, so a save at the same moment is not overwritten by an older copy. Dropped before replace(), whose listener takes it.
        let guard = BASELINE_WRITE.lock().unwrap_or_else(|e| e.into_inner());

        // PRIVACY: A guard file held open by another program must not end the check; the database copy is used then, and only without one is the check skipped.
        let mut unreadable: Option<String> = None;
        let file_cand = if !path.exists() {
            Candidate::Missing
        } else {
            match read_guard_file(&path) {
                Ok(raw) => match verify_guard_json(&raw, &subkey) {
                    Ok(gf) => Candidate::Valid(gf, raw),
                    Err(why) => {
                        Log::warn(&format!("settings-guard.json invalid ({why})"));
                        Candidate::Bad
                    }
                },
                Err(e) if e.kind() == ErrorKind::InvalidData => {
                    Log::warn("settings-guard.json invalid (not text)");
                    Candidate::Bad
                }
                Err(e) => {
                    Log::warn_err("settings-guard.json could not be read", &e.to_string());
                    unreadable = Some(e.to_string());
                    Candidate::Missing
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

        if let Some(why) = &unreadable
            && !matches!(meta_cand, Candidate::Valid(_, _))
        {
            return GuardCheckOutcome::Skipped(why.clone());
        }

        let guard_tampered = matches!(file_cand, Candidate::Bad)
            || matches!(meta_cand, Candidate::Bad)
            || (unreadable.is_none()
                && matches!(file_cand, Candidate::Missing)
                && matches!(meta_cand, Candidate::Valid(_, _)));

        let current = settings_store.current();
        let approved = settings_store.take_approved();
        // PRIVACY: the wrap of the key file cannot be edited like settings.json, so it is what an unapproved, weaker setting goes back to.
        let kept_wrap = key_protection_weaker(wrap, &current.security.key_protection)
            .then(|| if wrap == KeyVault::MODE_PASSPHRASE { wrap } else { "auto" });

        // PRIVACY: before keyProtection was guarded, auto could be picked in the app and left a passphrase wrap. Auto alone never re-wraps, so it is taken over without a notice.
        let old_auto =
            wrap == KeyVault::MODE_PASSPHRASE && current.security.key_protection == "auto";
        let meta_valid = matches!(meta_cand, Candidate::Valid(_, _));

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
                (Candidate::Missing, Candidate::Missing)
                    if kept_wrap.is_some()
                        && !old_auto
                        && !approved.contains(KEY_PROTECTION) =>
                {
                    let mut values = extract_guarded_values(&current);
                    values.remove(KEY_PROTECTION);
                    let first = GuardFile { v: GUARD_VERSION, seq: 0, values, mac: String::new() };
                    (first, None, None)
                }
                (Candidate::Missing, Candidate::Missing) => {
                    match write_with_seq(home, &subkey, db, 1, &current) {
                        Ok(()) => return GuardCheckOutcome::FirstUseWritten,
                        Err(e) => {
                            settings_store.approve_weaker(&approved.into_iter().collect::<Vec<_>>());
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
                    let unapproved = !approved.contains(KEY_PROTECTION);
                    settings_store.approve_weaker(&approved.into_iter().collect::<Vec<_>>());
                    if let Some(mode) = kept_wrap.filter(|_| unapproved) {
                        drop(guard);
                        let mut fixed = current;
                        fixed.security.key_protection = mode.to_string();
                        if let Err(e) = settings_store.replace(fixed.clone()) {
                            Log::warn_err("settings-guard restore save failed", &e.to_string());
                        }
                        return GuardCheckOutcome::Restored {
                            keys: vec![KEY_PROTECTION],
                            updated: Box::new(fixed),
                            guard_tampered: true,
                        };
                    }
                    return GuardCheckOutcome::BadMac;
                }
            };

        if unreadable.is_none()
            && let Some(ref raw) = rewrite_file
            && let Err(e) = atomic_file::write(&path, raw.as_bytes())
        {
            Log::warn_err("settings-guard.json rewrite from meta failed", &e.to_string());
        }
        if let (Some(raw), Some(store)) = (promote_meta, db)
            && let Err(e) = store.set_meta(GUARD_META_KEY, Some(&raw))
        {
            Log::warn_err("settings-guard meta promote failed", &e.to_string());
        }

        // PRIVACY: Baselines signed before these keys were guarded do not hold them; the value in use at the upgrade counts, not a default the user never chose.
        let mut trust_missing: Vec<&'static str> = vec![
            "privacy.panicPurgeMinutes",
            "capture.consented",
            "ocr.enabled",
            "inference.edition",
            UNLOCK_METHOD,
            "security.osIntegrity",
            "ai.localVision",
            "ai.rulePlaceholders",
            "update.auto",
        ];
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
        let mut baseline = auth.values.clone();
        let current_values = extract_guarded_values(&current);
        let approved_now = approved.contains(KEY_PROTECTION);
        for k in approved {
            if let Some(v) = current_values.get(k) {
                baseline.insert(k.to_string(), v.clone());
            }
        }
        // PRIVACY: a signed method that this PC cannot use already gives way to the other one at the unlock, so taking the other one over opens nothing. BetterRecall sets it itself after a password setup, also while the key is not loaded.
        let has_password = DataPaths::unlock_password_file(home).exists();
        let takes_over = match (
            baseline.get(UNLOCK_METHOD).and_then(Value::as_str),
            current.security.unlock_method.as_str(),
        ) {
            (Some("hello"), "password") => {
                has_password && if keys.hello_checked() { !keys.hello_available() } else { !keys.reprobe_hello() }
            }
            (Some("password"), "hello") => !has_password,
            _ => false,
        };
        if takes_over {
            baseline.insert(UNLOCK_METHOD.to_string(), Value::from(current.security.unlock_method.as_str()));
        }
        if let Some(mode) = kept_wrap {
            let signed = baseline.get(KEY_PROTECTION);
            let same = signed.is_some() && signed == current_values.get(KEY_PROTECTION);
            if same && (meta_valid || old_auto || approved_now) {
                // PRIVACY: the change was approved but not finished, for example after a crash. Only a valid database copy proves that the file copy is not an old one. A signed auto over a passphrase can also come from a rescue that could not save the setting, so it never re-wraps here.
                if meta_valid && !old_auto {
                    keys.migrate_approved();
                }
            } else if signed.is_none() && old_auto {
                trust_missing.push(KEY_PROTECTION);
            } else if wrap == KeyVault::MODE_PASSPHRASE || signed.is_none() || same {
                baseline.insert(KEY_PROTECTION.to_string(), Value::from(mode));
            }
        } else if !baseline.contains_key(KEY_PROTECTION) {
            trust_missing.push(KEY_PROTECTION);
        }
        let mut reconciled = current;
        let restored = restore_weakened_keys_trusting(&baseline, &trust_missing, &mut reconciled);
        if !restored.is_empty() {
            drop(guard);
            let mut signed = reconciled.clone();
            match settings_store.replace(reconciled.clone()) {
                Ok(None) => signed = settings_store.current(),
                Ok(Some(msg)) => {
                    Log::warn(&format!("settings-guard restore validation failed: {msg}"));
                }
                Err(e) => {
                    Log::warn_err("settings-guard restore save failed", &e.to_string());
                }
            }
            let _g = BASELINE_WRITE.lock().unwrap_or_else(|e| e.into_inner());
            let seq = newest_valid(home, &subkey, db).map_or(auth.seq, |g| g.seq.max(auth.seq));
            if let Err(e) = write_with_seq(home, &subkey, db, seq.saturating_add(1), &signed) {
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

fn end_bypass(settings: &SettingsStore, db: Option<&EncryptedStore>, why: &str) {
    if settings.current().security.bypass.is_empty() && settings.bypass().active().is_empty() {
        return;
    }
    Log::warn(&format!("bypass permissions ended: {why}"));
    if let Err(e) = settings.end_bypass(&BypassFeature::ALL, db) {
        Log::warn_err("bypass: end not saved, tried again", &e);
    }
}

// PRIVACY: an old file copy can be put back, so the signed value counts only with a valid copy in the encrypted history beside it.
fn signed_bypass(home: &Path, subkey: &[u8], db: &EncryptedStore) -> Option<BypassTerms> {
    let raw = db.get_meta(GUARD_META_KEY).ok().flatten()?;
    verify_guard_json(&raw, subkey).ok()?;
    let newest = newest_valid(home, subkey, Some(db))?;
    BypassTerms::deserialize(newest.values.get(BYPASS_KEY)?).ok()
}

// PRIVACY: runs before the baseline is written, so a bypass from an edited settings.json is never signed as a first use.
fn drop_unsigned_bypass(
    home: &Path,
    keys: &KeyVault,
    settings: &SettingsStore,
    db: Option<&EncryptedStore>,
) {
    if settings.load_error().is_some()
        || settings.bypass().loaded()
        || settings.current().security.bypass.is_empty()
    {
        return;
    }
    let Ok(subkey) = keys.derive(GUARD_KEY_LABEL) else {
        return;
    };
    let signed = match db {
        Some(db) => signed_bypass(home, &subkey, db).is_some(),
        None => newest_valid(home, &subkey, None).is_some_and(|g| g.values.contains_key(BYPASS_KEY)),
    };
    if !signed {
        end_bypass(settings, db, "it was never signed");
    }
}

fn load_bypass(
    home: &Path,
    keys: &KeyVault,
    settings: &SettingsStore,
    db: Option<&EncryptedStore>,
) {
    let Some(db) = db else {
        return;
    };
    if settings.load_error().is_some() || settings.bypass().loaded() {
        return;
    }
    let Ok(subkey) = keys.derive(GUARD_KEY_LABEL) else {
        return;
    };
    let mut stored = settings.current().security.bypass;
    if !stored.is_empty()
        && let Some(why) = bypass_is_void(home, &subkey, settings, db, &stored)
    {
        end_bypass(settings, Some(db), why);
        stored = BypassTerms::default();
    }
    let over = match bypass_ends::read(home, db) {
        Some(mut kept) => {
            settings.bypass().unsaved_ends().iter().for_each(|(f, at)| bypass_ends::add(&mut kept, f, *at));
            bypass_ends::ended(&kept, &stored)
        }
        None => BypassFeature::ALL.to_vec(),
    };
    if !over.is_empty() {
        Log::warn("bypass permissions ended: they were turned off before, or the record of that cannot be read");
        if let Err(e) = settings.end_bypass(&over, Some(db)) {
            Log::warn_err("bypass: end not saved, tried again", &e);
        }
        over.iter().for_each(|f| {
            stored.remove(*f);
        });
    }
    if bypass_ends::save(home, Some(db), &settings.bypass().unsaved_ends()) != Saved::History {
        Log::warn("bypass: end not saved in the history, tried again");
    }
    settings.bypass().load(&stored);
}

pub(crate) fn bypass_signed(
    home: &Path,
    keys: &KeyVault,
    settings: &SettingsStore,
    db: &EncryptedStore,
    features: &[BypassFeature],
) -> bool {
    let Some(signed) = keys.derive(GUARD_KEY_LABEL).ok().and_then(|k| signed_bypass(home, &k, db)) else {
        return false;
    };
    let now = settings.current().security.bypass;
    features.iter().all(|f| signed.get(*f).is_some() && signed.get(*f) == now.get(*f))
}

fn bypass_is_void(
    home: &Path,
    subkey: &[u8],
    settings: &SettingsStore,
    db: &EncryptedStore,
    stored: &BypassTerms,
) -> Option<&'static str> {
    if signed_bypass(home, subkey, db).as_ref() != Some(stored) {
        return Some("the stored value is not the signed one");
    }
    settings.bypass().clock_went_back(db).then_some("the PC clock was set back")
}

fn read_guard_file(path: &Path) -> std::io::Result<String> {
    let mut tries = 0;
    loop {
        match fs::read_to_string(path) {
            Err(e) if tries < READ_RETRIES && e.kind() != ErrorKind::InvalidData => {
                tries += 1;
                std::thread::sleep(READ_RETRY_WAIT);
            }
            other => return other,
        }
    }
}

// PRIVACY: a change from the passphrase to Automatic that was cut off left the passphrase in use while the settings said Automatic. The settings follow the key file, so the change can be made again; nothing is re-wrapped here.
fn show_passphrase_in_use(
    home: &Path,
    keys: &KeyVault,
    settings_store: &SettingsStore,
    db: Option<&EncryptedStore>,
) {
    let mut s = settings_store.current();
    if keys.protection() != KeyVault::MODE_PASSPHRASE || s.security.key_protection != "auto" {
        return;
    }
    let Ok(subkey) = keys.derive(GUARD_KEY_LABEL) else {
        return;
    };
    s.security.key_protection = KeyVault::MODE_PASSPHRASE.to_string();
    match settings_store.replace(s) {
        Ok(None) => {}
        Ok(Some(msg)) => return Log::warn(&format!("key protection in use not shown: {msg}")),
        Err(e) => return Log::warn_err("key protection in use not shown", &e.to_string()),
    }
    let _g = BASELINE_WRITE.lock().unwrap_or_else(|e| e.into_inner());
    let seq = newest_valid(home, &subkey, db).map_or(0, |g| g.seq);
    if let Err(e) = write_with_seq(home, &subkey, db, seq.saturating_add(1), &settings_store.current()) {
        Log::warn_err("settings-guard update for the key protection in use failed", &e);
    }
    Log::info("key protection setting set to passphrase, which the key file uses");
}

fn newest_valid(home: &Path, subkey: &[u8], db: Option<&EncryptedStore>) -> Option<GuardFile> {
    let in_file = fs::read_to_string(DataPaths::settings_guard_file(home))
        .ok()
        .and_then(|raw| verify_guard_json(&raw, subkey).ok());
    let in_db = db
        .and_then(|store| store.get_meta(GUARD_META_KEY).ok().flatten())
        .and_then(|raw| verify_guard_json(&raw, subkey).ok());
    match (in_file, in_db) {
        (Some(f), Some(d)) if d.seq > f.seq => Some(d),
        (Some(f), _) => Some(f),
        (None, d) => d,
    }
}

fn write_with_seq(
    home: &Path,
    subkey: &[u8],
    db: Option<&EncryptedStore>,
    seq: u64,
    settings: &Settings,
) -> Result<(), String> {
    write_values(home, subkey, db, seq, extract_guarded_values(settings))
}

fn write_values(
    home: &Path,
    subkey: &[u8],
    db: Option<&EncryptedStore>,
    seq: u64,
    values: BTreeMap<String, Value>,
) -> Result<(), String> {
    let payload = canonical_mac_payload(seq, &values).map_err(|e| e.to_string())?;
    let mac = hex_lower(&win32::hmac_sha256(subkey, payload.as_bytes()));
    let file = GuardFile {
        v: GUARD_VERSION,
        seq,
        values,
        mac,
    };
    let body = serde_json::to_string_pretty(&file).map_err(|e| e.to_string())?;
    let file_res = atomic_file::write(&DataPaths::settings_guard_file(home), body.as_bytes());
    let mut in_db = false;
    if let Some(store) = db {
        match store.set_meta(GUARD_META_KEY, Some(&body)) {
            Ok(()) => in_db = true,
            Err(e) => Log::warn_err("settings-guard meta write failed", &e.to_string()),
        }
    }
    match file_res {
        // PRIVACY: One current copy is enough: the higher seq wins at the next start and rewrites the older copy.
        Err(e) if in_db => {
            Log::warn_err("settings-guard.json write failed, database copy kept", &e.to_string());
            Ok(())
        }
        res => res.map_err(|e| e.to_string()),
    }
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

pub(crate) fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |diff, (x, y)| diff | (x ^ y)) == 0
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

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
    fn an_edited_file_cannot_say_a_model_was_checked_h2() {
        let _why = br_testwhy::why!("H2 review: a line in settings.json could claim that the Local AI model was checked and runs on this PC; it is put back at the next start, and the agent's own check is kept");
        let home = temp_home("checked");
        let kv = vault_with_key(&home);
        let db = open_store(&home, &kv);
        let store = SettingsStore::load(&home);
        SettingsGuard::check_and_reconcile(&home, &kv, &store, Some(&db));
        let mut s = store.current();
        s.ai.local_checked_model = "my-alias http://127.0.0.1:11434".to_string();
        fs::write(DataPaths::settings_file(&home), serde_json::to_string_pretty(&s).unwrap()).unwrap();
        let edited = SettingsStore::load(&home);
        match SettingsGuard::check_and_reconcile(&home, &kv, &edited, Some(&db)) {
            GuardCheckOutcome::Restored { keys, updated, .. } => {
                assert_eq!(vec!["ai.localCheckedModel"], keys);
                assert_eq!("", updated.ai.local_checked_model);
            }
            other => panic!("expected Restored, got {other:?}"),
        }
        SettingsGuard::confirm(&home, &kv, Some(&db), &s, &["ai.localCheckedModel"]).unwrap();
        fs::write(DataPaths::settings_file(&home), serde_json::to_string_pretty(&s).unwrap()).unwrap();
        let checked = SettingsStore::load(&home);
        assert_eq!(GuardCheckOutcome::Unchanged, SettingsGuard::check_and_reconcile(&home, &kv, &checked, Some(&db)));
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

    fn hold_without_delete_share(path: &Path) -> fs::File {
        use std::os::windows::fs::OpenOptionsExt;
        fs::OpenOptions::new().read(true).share_mode(1).open(path).unwrap()
    }

    #[test]
    fn locked_guard_file_does_not_skip_the_check() {
        let _why = br_testwhy::why!("s20 L10: a settings-guard.json held open without sharing, or made unreadable as text, ended the check, so a privacy setting weakened outside the app stayed weakened without a notice; the database copy is used now");
        for locked in [true, false] {
            let home = temp_home(if locked { "l10_locked" } else { "l10_bytes" });
            let kv = vault_with_key(&home);
            let db = open_store(&home, &kv);
            let store = SettingsStore::load(&home);
            assert_eq!(
                SettingsGuard::check_and_reconcile(&home, &kv, &store, Some(&db)),
                GuardCheckOutcome::FirstUseWritten
            );
            let mut weak = store.current();
            weak.security.exclude_own_windows = false;
            fs::write(DataPaths::settings_file(&home), serde_json::to_string_pretty(&weak).unwrap()).unwrap();

            let guard_file = DataPaths::settings_guard_file(&home);
            let held = if locked {
                use std::os::windows::fs::OpenOptionsExt;
                Some(fs::OpenOptions::new().read(true).share_mode(0).open(&guard_file).unwrap())
            } else {
                fs::write(&guard_file, [0xFF, 0xFE, 0x00]).unwrap();
                None
            };
            let reloaded = SettingsStore::load(&home);
            match SettingsGuard::check_and_reconcile(&home, &kv, &reloaded, Some(&db)) {
                GuardCheckOutcome::Restored { keys, guard_tampered, .. } => {
                    assert!(keys.contains(&"security.excludeOwnWindows"));
                    assert_eq!(!locked, guard_tampered);
                }
                other => panic!("expected Restored, got {other:?}"),
            }
            assert!(reloaded.current().security.exclude_own_windows);
            drop(held);
            drop(db);
            let _ = fs::remove_dir_all(&home);
        }
    }

    #[test]
    fn approved_change_survives_a_locked_guard_file() {
        let _why = br_testwhy::why!("s20 F2: with settings-guard.json held by another program the approved change was only in settings.json and the next start undid it; the write retries and the database copy is written either way");
        let home = temp_home("locked_guard");
        let kv = vault_with_key(&home);
        let db = open_store(&home, &kv);
        let store = SettingsStore::load(&home);
        assert_eq!(
            SettingsGuard::check_and_reconcile(&home, &kv, &store, Some(&db)),
            GuardCheckOutcome::FirstUseWritten
        );

        let held = hold_without_delete_share(&DataPaths::settings_guard_file(&home));
        assert_eq!(None, store.try_update(&serde_json::json!({"security": {"excludeOwnWindows": false}})));
        SettingsGuard::confirm(&home, &kv, Some(&db), &store.current(), &["security.excludeOwnWindows"]).unwrap();
        drop(held);

        let reloaded = SettingsStore::load(&home);
        assert_eq!(
            SettingsGuard::check_and_reconcile(&home, &kv, &reloaded, Some(&db)),
            GuardCheckOutcome::Unchanged
        );
        assert!(!reloaded.current().security.exclude_own_windows);
        drop(db);
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn approved_change_without_any_copy_written_is_taken_over_later() {
        let _why = br_testwhy::why!("s20 F2: when no copy of the baseline could be written the approved change was undone; it is remembered and the next baseline write takes it over");
        let home = temp_home("approved_later");
        let kv = vault_with_key(&home);
        let store = SettingsStore::load(&home);
        SettingsGuard::write(&home, &kv, None, &store.current()).unwrap();

        let held = hold_without_delete_share(&DataPaths::settings_guard_file(&home));
        assert_eq!(None, store.try_update(&serde_json::json!({"security": {"excludeOwnWindows": false}})));
        assert!(
            SettingsGuard::confirm(&home, &kv, None, &store.current(), &["security.excludeOwnWindows"]).is_err()
        );
        store.approve_weaker(&["security.excludeOwnWindows"]);
        drop(held);

        assert_eq!(
            SettingsGuard::check_and_reconcile(&home, &kv, &store, None),
            GuardCheckOutcome::UpdatedStronger
        );
        assert!(!store.current().security.exclude_own_windows);
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn recorded_change_keeps_an_unchecked_edit_visible() {
        let _why = br_testwhy::why!("s20 E9: a settings change before the first check signed the whole file, including an edit made outside the app; only the changed keys go into the baseline");
        let home = temp_home("record_delta");
        let kv = vault_with_key(&home);
        SettingsGuard::write(&home, &kv, None, &SettingsStore::load(&home).current()).unwrap();

        let mut tampered = SettingsStore::load(&home).current();
        tampered.security.exclude_own_windows = false;
        fs::write(DataPaths::settings_file(&home), serde_json::to_string_pretty(&tampered).unwrap()).unwrap();

        let store = SettingsStore::load(&home);
        let old = store.current();
        assert_eq!(None, store.try_update(&serde_json::json!({"privacy": {"redactEmails": true}})));
        SettingsGuard::record_change(&home, &kv, None, &store, &old, &store.current());

        match SettingsGuard::check_and_reconcile(&home, &kv, &store, None) {
            GuardCheckOutcome::Restored { keys, updated, .. } => {
                assert_eq!(keys, vec!["security.excludeOwnWindows"]);
                assert!(updated.privacy.redact_emails);
            }
            other => panic!("expected Restored, got {other:?}"),
        }
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn baseline_from_06x_keeps_the_gate_and_http_only_with_signed_hosts() {
        let _why = br_testwhy::why!("sweep 20 B1 (ac4e868c): a baseline from 0.6.x has no value for the Recall Gate and HTTP, so the first unlock after the update turned both off with a tamper alert; they stay on only when the rules file exists and the signed hosts allow it");
        for (rules, hosts, gate, http) in [(true, true, true, true), (false, true, false, true), (true, false, true, false)] {
            let home = temp_home("old_baseline_06x");
            let kv = vault_with_key(&home);
            let subkey = kv.derive(GUARD_KEY_LABEL).unwrap();
            let store = SettingsStore::load(&home);
            let mut mine = store.current();
            mine.gate.enabled = true;
            mine.integrations.http = true;
            mine.gate.allow_hosts = if hosts { vec!["example.com".into()] } else { Vec::new() };
            let mut values = extract_guarded_values(&mine);
            values.remove("gate.enabled");
            values.remove("integrations.http");
            write_values(&home, &subkey, None, 1, values).unwrap();
            mine.gate.allow_hosts = vec!["example.com".into()];
            store.replace(mine).unwrap();
            if rules {
                let file = DataPaths::gate_rules_file(&home);
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                fs::write(file, "version = 1\n").unwrap();
            }
            let outcome = SettingsGuard::check_and_reconcile(&home, &kv, &store, None);
            let now = store.current();
            assert_eq!((gate, http), (now.gate.enabled, now.integrations.http), "rules {rules}, signed hosts {hosts}: {outcome:?}");
            let _ = fs::remove_dir_all(&home);
        }
    }

    #[test]
    fn baseline_from_before_071_keeps_the_new_guarded_values_d3() {
        let _why = br_testwhy::why!("D-3: a baseline signed before 0.7.1 has no unlock method, OS Integrity, local vision, placeholder or update value; comparing with the defaults would change what the user chose at the upgrade, and a later edit of the file must be undone");
        let home = temp_home("old_baseline_071");
        let kv = vault_with_key(&home);
        let subkey = kv.derive(GUARD_KEY_LABEL).unwrap();
        let store = SettingsStore::load(&home);
        let mut mine = store.current();
        mine.security.unlock_method = "password".into();
        mine.ai.local_vision = true;
        mine.ai.rule_placeholders = false;
        mine.update.auto = false;
        store.replace(mine.clone()).unwrap();
        let keys = [UNLOCK_METHOD, "security.osIntegrity", "ai.localVision", "ai.rulePlaceholders", "update.auto"];
        let mut values = extract_guarded_values(&mine);
        for k in keys {
            values.remove(k);
        }
        write_values(&home, &subkey, None, 1, values).unwrap();
        assert_eq!(GuardCheckOutcome::UpdatedStronger, SettingsGuard::check_and_reconcile(&home, &kv, &store, None));
        assert_eq!(mine, store.current());

        fs::write(DataPaths::unlock_password_file(&home), b"x").unwrap();
        let mut edited = mine.clone();
        edited.security.unlock_method = "hello".into();
        fs::write(DataPaths::settings_file(&home), serde_json::to_string_pretty(&edited).unwrap()).unwrap();
        let store = SettingsStore::load(&home);
        match SettingsGuard::check_and_reconcile(&home, &kv, &store, None) {
            GuardCheckOutcome::Restored { keys, .. } => assert_eq!(keys, vec![UNLOCK_METHOD]),
            other => panic!("expected Restored, got {other:?}"),
        }
        assert_eq!("password", store.current().security.unlock_method);
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn a_method_this_pc_cannot_use_gives_way_without_an_alarm_c3() {
        let _why = br_testwhy::why!("D-3 review C3: without Windows Hello the password setup switched the unlock method while the key was not loaded; after a restart the check put hello back with a false alarm. The signed method gives way only when this PC cannot use it");
        for (signed, now, file, hello, kept) in [
            ("hello", "password", true, false, true),
            ("hello", "password", false, false, false),
            ("hello", "password", true, true, false),
            ("password", "hello", false, false, true),
            ("password", "hello", true, false, false),
        ] {
            let home = temp_home("unusable_method");
            let kv = vault_with_key(&home);
            kv.set_hello_available_for_test(hello);
            let store = SettingsStore::load(&home);
            let mut s = store.current();
            s.security.unlock_method = signed.into();
            SettingsGuard::write(&home, &kv, None, &s).unwrap();
            s.security.unlock_method = now.into();
            store.replace(s).unwrap();
            if file {
                fs::write(DataPaths::unlock_password_file(&home), b"x").unwrap();
            }
            let outcome = SettingsGuard::check_and_reconcile(&home, &kv, &store, None);
            let case = format!("{signed} to {now}, file {file}, hello {hello}: {outcome:?}");
            assert_eq!(kept, outcome == GuardCheckOutcome::UpdatedStronger, "{case}");
            assert_eq!(!kept, matches!(outcome, GuardCheckOutcome::Restored { .. }), "{case}");
            assert_eq!(if kept { now } else { signed }, store.current().security.unlock_method, "{case}");
            let _ = fs::remove_dir_all(&home);
        }
    }

    #[test]
    fn baseline_from_before_a_key_was_guarded_keeps_the_users_value() {
        let _why = br_testwhy::why!("s20 G7: a baseline signed before 0.7.0 has no edition, consent, ocr or panic delete value; comparing with the defaults would turn a Lite install back to Full and withdraw consent at the upgrade");
        let home = temp_home("old_baseline");
        let kv = vault_with_key(&home);
        let subkey = kv.derive(GUARD_KEY_LABEL).unwrap();
        let store = SettingsStore::load(&home);
        let mut mine = store.current();
        mine.inference.edition = "lite".into();
        mine.capture.consented = true;
        mine.ocr.enabled = false;
        store.replace(mine.clone()).unwrap();
        let mut values = extract_guarded_values(&mine);
        for k in ["privacy.panicPurgeMinutes", "capture.consented", "ocr.enabled", "inference.edition"] {
            values.remove(k);
        }
        write_values(&home, &subkey, None, 1, values).unwrap();

        assert_eq!(
            SettingsGuard::check_and_reconcile(&home, &kv, &store, None),
            GuardCheckOutcome::UpdatedStronger
        );
        let now = store.current();
        assert!(now.capture.consented && !now.ocr.enabled && now.inference.edition == "lite");

        let mut back = now.clone();
        back.privacy.panic_purge_minutes = 5;
        store.replace(back.clone()).unwrap();
        SettingsGuard::write(&home, &kv, None, &back).unwrap();
        back.privacy.panic_purge_minutes = 0;
        store.replace(back).unwrap();
        match SettingsGuard::check_and_reconcile(&home, &kv, &store, None) {
            GuardCheckOutcome::Restored { keys, .. } => assert_eq!(keys, vec!["privacy.panicPurgeMinutes"]),
            other => panic!("expected Restored, got {other:?}"),
        }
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
