// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Restore: builds the history of a backup beside the present one, swaps at the next start, keeps the present one aside.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use br_contracts::embedding_models::INDEX_VERSION;
use br_contracts::backup::{BackupInfo, EARLIER_HISTORY_DAYS, RecoveryCode, RestorePhase, RestoreState};
use br_contracts::privacy_guard::{extract_guarded_values, restore_weakened_keys};
use br_contracts::{AuditEntry, DataPaths, PurgeScope, Settings, atomic_file};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use super::container::{ArchiveReader, CHUNK_BYTES, Entry, MAX_SMALL_BYTES, Packing, Secret};
use super::target::at_target;
use super::{BackupError, GIB, known_name, small_file};
use crate::crypto::KeyVault;
use crate::crypto::key_vault::recovery_identity;
use crate::crypto::key_vault::STORE_LABEL;
use crate::dpapi_file::DpapiFile;
use crate::gate_guard::GateGuard;
use crate::log::Log;
use crate::settings_guard::{SettingsGuard, hex_lower};
use crate::settings_store::SettingsStore;
use crate::store::schema_guard::{self, Holds};
use crate::store::{EncryptedStore, StoreError};
use crate::store::set_aside::key_fits;
use crate::win32;

const SCHEMA: i32 = 2;
const HOLDS: &str = "holds.json";
const NOT_OPENED: &str = "The restored history did not open, so your history is as it was before.";
const GAVE_UP: &str = "The restore could not be finished, so your history is as it was before.";
const UNLOCK_FILE: &str = "keys/unlock.bin";
const RECOVERY_FILE: &str = "keys/recovery.bin";
pub const CHANGED: &str = "Settings, rules or the unlock password were changed after the backup was read, so nothing was replaced. Restore the backup again.";
pub const CHANGED_SINCE: &str = "Settings, rules or the unlock password were changed at the last moment, so the restored history stays. Go back again.";
pub const DELETED_SINCE: &str = "Something was deleted at the last moment, so the restored history stays. Go back again to delete it in the earlier history too.";
pub const NOT_BACK: &str = "The earlier history could not be brought back, so the restored history stays.";
pub const EARLIER_BROKEN: &str = "The earlier history cannot be opened, so the restored history stays.";
pub const PASSPHRASE_FIRST: &str = "The earlier history is not protected by a passphrase. Turn the passphrase off first, then go back.";
pub const UNREADABLE: &str = "BetterRecall could not read its notes about a restore, so it started with the history that is complete. Nothing is recorded until you close this message.";
const MOVE_TRIES: usize = 50;
const MOVE_WAIT: Duration = Duration::from_millis(100);

const PARTS: [&str; 9] = [
    "keys",
    "settings.json",
    "gate",
    "cache/bench.json",
    "replays",
    "keyframes",
    "store.db-shm",
    "store.db-wal",
    "store.db",
];

fn dir(home: &Path) -> PathBuf {
    home.join("restore")
}

fn new_dir(home: &Path) -> PathBuf {
    dir(home).join("new")
}

fn old_dir(home: &Path) -> PathBuf {
    dir(home).join("earlier")
}

fn dropped_dir(home: &Path) -> PathBuf {
    dir(home).join("dropped")
}

fn state_file(home: &Path) -> PathBuf {
    dir(home).join("restore.json")
}

pub fn state(home: &Path) -> Option<RestoreState> {
    read_state(home).ok().flatten()
}

fn read_state(home: &Path) -> io::Result<Option<RestoreState>> {
    match fs::read(state_file(home)) {
        Ok(b) => serde_json::from_slice(&b).map(Some).map_err(io::Error::other),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn save_state(home: &Path, s: &RestoreState) -> io::Result<()> {
    let json = serde_json::to_vec(s).map_err(io::Error::other)?;
    atomic_file::write(&state_file(home), &json)
}

pub fn earlier_kept(home: &Path) -> bool {
    old_dir(home).join("store.db").exists()
}

fn room_for_a_restore(home: &Path) -> Result<(), BackupError> {
    if earlier_kept(home) && read_state(home)?.is_none_or(|s| !s.closed) {
        return Err(BackupError::Refused("Go back to the earlier history or delete it first."));
    }
    Ok(())
}

pub fn read_info(home: &Path, path: &Path, password: &str, present: &Settings, stop: &dyn Fn() -> bool) -> Result<BackupInfo, BackupError> {
    room_for_a_restore(home)?;
    let file = at_target(|| File::open(path))?;
    let bytes = file.metadata()?.len();
    let mut r = ArchiveReader::open(file, &Secret::Password(password), stop)?;
    check_version(&r)?;
    let had_password = r.index.entries.iter().any(|e| e.name == UNLOCK_FILE);
    let (theirs, their_code) = small_parts(&mut r)?;
    let (no_password, password_was_asked) = password_gone(home, had_password, &theirs, present);
    let passphrase_off = passphrase_off(&theirs, present);
    let filter = |s: &Settings| (s.privacy.nsfw_filter, s.privacy.nsfw_level.clone(), s.privacy.nsfw_threshold.to_bits());
    let theirs_filter = filter(&theirs);
    let (settings, _) = for_this_pc(theirs, present);
    Ok(BackupInfo {
        created_ms: r.index.created_ms,
        app_version: r.index.app_version.clone(),
        bytes,
        captures: r.index.captures,
        oldest_ms: r.index.oldest_ms,
        newest_ms: r.index.newest_ms,
        months_left_out: r.index.months_left_out.len(),
        retention_days: settings.retention.days,
        passphrase_off,
        no_password,
        password_was_asked,
        stricter_filter: settings.privacy.nsfw_filter && filter(&settings) != theirs_filter,
        recovery: recovery_change(fs::read(small_file(home, RECOVERY_FILE)).ok().as_deref(), their_code.as_ref().map(|c| c.as_slice())),
    })
}

type SmallParts = (Settings, Option<Zeroizing<Vec<u8>>>);

fn small_parts(r: &mut ArchiveReader) -> Result<SmallParts, BackupError> {
    let entries = std::mem::take(&mut r.index.entries);
    let (mut settings, mut code) = (Settings::default(), None);
    for e in entries.iter().take_while(|e| e.name != "store.db" && e.size <= MAX_SMALL_BYTES) {
        let raw = unpack_small(r, e)?;
        if e.name == "settings.json" {
            settings = serde_json::from_slice(&raw).map_err(|_| BackupError::Damaged)?;
        } else if e.name == RECOVERY_FILE {
            code = Some(raw);
        }
    }
    Ok((settings, code))
}

fn numbers(v: &str) -> [u64; 3] {
    let mut out = [0; 3];
    for (o, p) in out.iter_mut().zip(v.split(['-', '+']).next().unwrap_or_default().split('.')) {
        *o = p.parse().unwrap_or(0);
    }
    out
}

fn check_version(r: &ArchiveReader) -> Result<(), BackupError> {
    if r.index.schema > SCHEMA || !(1..=INDEX_VERSION).contains(&r.index.index_version) || numbers(&r.index.app_version) > numbers(env!("CARGO_PKG_VERSION")) {
        return Err(BackupError::Newer);
    }
    Ok(())
}

pub struct Request<'a> {
    pub home: &'a Path,
    pub path: &'a Path,
    pub password: &'a str,
    pub present: &'a Settings,
    pub before: String,
    pub rules_off: &'a dyn Fn(&str) -> Option<String>,
    pub prepare: Option<&'a dyn Fn(&KeyVault)>,
}

// PRIVACY: nothing of the present history is touched here. A failed or stopped restore leaves only this folder, which is deleted again.
pub fn build(
    req: &Request<'_>,
    stop: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<RestoreState, BackupError> {
    match state(req.home).map(|s| s.phase) {
        Some(RestorePhase::Swapping | RestorePhase::Undo | RestorePhase::Undoing) => {
            return Err(BackupError::Refused("Restart BetterRecall first."));
        }
        _ => room_for_a_restore(req.home)?,
    }
    remove_tree(&dir(req.home))?;
    let res = build_inner(req, stop, progress);
    if res.is_err()
        && let Err(e) = remove_tree(&dir(req.home))
    {
        Log::warn_err("restore: the unfinished files could not be deleted", &e.to_string());
    }
    res
}

fn build_inner(
    req: &Request<'_>,
    stop: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<RestoreState, BackupError> {
    let mut r = ArchiveReader::open(at_target(|| File::open(req.path))?, &Secret::Password(req.password), stop)?;
    check_version(&r)?;
    let entries = std::mem::take(&mut r.index.entries);
    let mut seen = HashSet::new();
    if entries.iter().any(|e| !known_name(&e.name) || !seen.insert(e.name.to_ascii_lowercase())) || !seen.contains("store.db") {
        return Err(BackupError::Damaged);
    }
    let total = entries.iter().try_fold(0u64, |a, e| a.checked_add(e.size)).ok_or(BackupError::Damaged)?;
    // PRIVACY: below storage.minFreeGb the app deletes old captures, so a restore leaves that much free.
    let needed = total.saturating_add((req.present.storage.min_free_gb.max(0) as u64 + 1) * GIB);
    if win32::free_disk_bytes(req.home).is_some_and(|free| (free as u64) < needed) {
        return Err(BackupError::NoSpace { needed });
    }

    let new = new_dir(req.home);
    let mut done = 0;
    for e in &entries {
        // PRIVACY: a password from a file from outside could be one that the user does not know, and would lock the user out.
        if e.name == UNLOCK_FILE {
            unpack_small(&mut r, e)?;
            done += e.size;
            continue;
        }
        let to = small_file(&new, &e.name);
        fs::create_dir_all(to.parent().unwrap_or(&new))?;
        let mut out = OpenOptions::new().write(true).create_new(true).open(&to)?;
        unpack(&mut r, e, &mut out, &mut |n| {
            done += n;
            progress(done, total);
            if stop() { Err(BackupError::Cancelled) } else { Ok(()) }
        })?;
        out.sync_all()?;
    }
    let data_key = r.data_key.clone();
    let index = r.index.clone();
    r.finish()?;

    let settings = Arc::new(SettingsStore::load(&new));
    if let Some(why) = settings.load_error() {
        Log::warn_err("restore: the settings of the backup cannot be read", &why);
        return Err(BackupError::Damaged);
    }
    let for_vault = settings.clone();
    let keys = Arc::new(KeyVault::new(
        &new,
        move || for_vault.current(),
        Some(KeyVault::tpm_key_name_for(req.home)),
        false,
    ));
    if let Some(prepare) = req.prepare {
        prepare(&keys);
    }
    keys.adopt_restored_key(&data_key)?;
    drop(data_key);

    let label = keys.derive(STORE_LABEL)?;
    for e in entries.iter().filter(|e| e.name.ends_with(".db") && e.size > 0) {
        if key_fits(&small_file(&new, &e.name), &label)? != Some(true) {
            return Err(BackupError::Damaged);
        }
        let holds = if e.name == "store.db" { Holds::History } else { Holds::Images };
        schema_guard::check_file(&small_file(&new, &e.name), &label, holds).map_err(|e| match e {
            StoreError::ForeignPart(part) => {
                Log::warn_err("restore: the backup was refused", &part);
                BackupError::Foreign
            }
            e => e.into(),
        })?;
    }
    let store = EncryptedStore::open_with_vault(&new, keys.clone(), None)?;
    store.check_restored(index.captures)?;
    if stop() {
        return Err(BackupError::Cancelled);
    }

    let passphrase_off = passphrase_off(&settings.current(), req.present);
    let had_password = entries.iter().any(|e| e.name == UNLOCK_FILE);
    let (no_password, password_was_asked) = password_gone(req.home, had_password, &settings.current(), req.present);
    let (next, not_taken) = for_this_pc(settings.current(), req.present);
    if let Some(why) = settings.replace(next)? {
        return Err(BackupError::Internal(format!("restored settings: {why}")));
    }
    store.forget_outside_state()?;
    store.clear_chat_bypass()?;
    let rules = switch_rules_off(&new, req.rules_off, &keys, &store)?;
    SettingsGuard::write(&new, &keys, Some(&store), &settings.current()).map_err(BackupError::Internal)?;
    if let Err(e) = store.append_audit(&AuditEntry {
        ts: Utc::now(),
        pipe: "agent".to_string(),
        client_pid: std::process::id() as i32,
        client_image: "BetterRecall".to_string(),
        verb: "backup restore".to_string(),
        result_count: index.captures.clamp(0, i64::from(i32::MAX)) as i32,
        query_sha256: String::new(),
    }) {
        Log::warn_err("restore: audit entry", &e.to_string());
    }
    store.close();
    drop(store);

    // PRIVACY: the unlock password of this PC goes on protecting the window.
    let own = DataPaths::unlock_password_file(req.home);
    if own.exists() {
        fs::copy(&own, DataPaths::unlock_password_file(&new))?;
    }
    // PRIVACY: a recovery code belongs to its history. Whoever wrote down the one of this PC must learn that it no longer opens anything.
    let [own_code, their_code] = [req.home, new.as_path()].map(|h| fs::read(small_file(h, RECOVERY_FILE)).ok());
    let recovery = recovery_change(own_code.as_deref(), their_code.as_deref());
    let state = RestoreState {
        recovery,
        recovery_mark: recovery_mark(&new),
        phase: RestorePhase::Ready,
        backup_ms: index.created_ms,
        captures: index.captures,
        restored_ms: None,
        earlier_kept: false,
        not_taken,
        rules_off: rules,
        passphrase_off,
        no_password,
        password_was_asked,
        closed: false,
        why: None,
        earlier_passphrase: false,
        unread: false,
        before: req.before.clone(),
    };
    save_state(req.home, &state)?;
    Log::info("restore: the backup is ready and takes the place of the history at the next start");
    Ok(state)
}

// PRIVACY: a backup is a file from outside. Everything that lets a program, an AI service, a server or another folder in stays as it is on this PC, and a protection comes from the backup only when it is not weaker than the one here.
fn for_this_pc(backup: Settings, here: &Settings) -> (Settings, Vec<String>) {
    let mut s = backup.clone();
    s.ai = here.ai.clone();
    s.ipc = here.ipc.clone();
    s.mcp = here.mcp.clone();
    s.gate = here.gate.clone();
    s.integrations = here.integrations.clone();
    s.developer = here.developer.clone();
    s.update = here.update.clone();
    s.log = here.log.clone();
    s.security.bypass = Default::default();
    keep_off(&mut s, here);
    s.replay.export_dir = here.replay.export_dir.clone();
    s.replay.encoder = here.replay.encoder.clone();
    s.replay.encoder_adapter = here.replay.encoder_adapter.clone();
    s.inference = here.inference.clone();
    s.inference.embedding_model = backup.inference.embedding_model.clone();
    s.inference.embedding_precision = backup.inference.embedding_precision.clone();
    let present = extract_guarded_values(here);
    restore_weakened_keys(&present, &mut s);
    s.security.key_protection = "auto".to_string();
    s.ui.notices_hidden = here.ui.notices_hidden.clone();
    s.ui.notices_snoozed = here.ui.notices_snoozed.clone();
    if !here.ui.whats_new_seen.is_empty() {
        s.ui.whats_new_seen = here.ui.whats_new_seen.clone();
    }
    if s.hotkeys.panic.trim().is_empty() {
        s.hotkeys.panic = here.hotkeys.panic.clone();
    }
    let r = &mut s.retention;
    r.days = r.days.max(here.retention.days);
    r.progressive_after_days = match (r.progressive_after_days, here.retention.progressive_after_days) {
        (a, b) if a <= 0 || b <= 0 => 0,
        (a, b) => a.max(b),
    };
    r.progressive_over_days = r.progressive_over_days.max(here.retention.progressive_over_days);
    let most_gb = s.storage.max_gb.max(here.storage.max_gb);
    s.storage = here.storage.clone();
    s.storage.max_gb = most_gb;

    let after = extract_guarded_values(&s);
    let mut not_taken: Vec<String> = extract_guarded_values(&backup)
        .into_iter()
        .filter(|(k, v)| k != "security.keyProtection" && after.get(k) != Some(v))
        .map(|(k, _)| k)
        .collect();
    for (key, was, now) in [
        ("inference.modelDir", &backup.inference.model_dir, &s.inference.model_dir),
        ("replay.exportDir", &backup.replay.export_dir, &s.replay.export_dir),
    ] {
        if was != now {
            not_taken.push(key.to_string());
        }
    }
    (s, not_taken)
}

// PRIVACY: a backup or an earlier history never turns a recording on that is off on this PC now.
fn keep_off(s: &mut Settings, here: &Settings) {
    s.capture.enabled &= here.capture.enabled;
    s.replay.enabled &= here.replay.enabled;
    s.audio.mic &= here.audio.mic;
    s.audio.system &= here.audio.system;
}

fn password_gone(home: &Path, had: bool, backup: &Settings, here: &Settings) -> (bool, bool) {
    let missing = !DataPaths::unlock_password_file(home).exists();
    let asked = backup.security.unlock_method == "password";
    (missing && (had || asked), missing && asked && here.security.unlock_method != "password")
}

fn passphrase_off(backup: &Settings, here: &Settings) -> bool {
    [backup, here].iter().any(|s| s.security.key_protection == KeyVault::MODE_PASSPHRASE)
}

// PRIVACY: the swap puts settings, rules and unlock password away. A change made after the backup was read would be gone without a word, so the state at that moment is kept as a hash and compared before the swap. The look of the window is left out: it comes from the backup in any case.
pub fn fingerprint(home: &Path) -> String {
    fingerprint_of(home, SettingsStore::read_only(home))
}

fn fingerprint_of(home: &Path, mut s: Settings) -> String {
    s.security.bypass = Default::default();
    s.ui = Default::default();
    let mut h = Sha256::new();
    let files = [DataPaths::gate_rules_file(home), DataPaths::unlock_password_file(home), small_file(home, RECOVERY_FILE)].map(|p| fs::read(p).unwrap_or_default());
    for part in [serde_json::to_vec(&s).unwrap_or_default()].iter().chain(&files) {
        h.update((part.len() as u64).to_le_bytes());
        h.update(part);
    }
    hex_lower(&h.finalize())
}

// PRIVACY: a rule from a backup can start programs and send data, so each one stays off until the user turns it on.
fn switch_rules_off(
    new: &Path,
    rules_off: &dyn Fn(&str) -> Option<String>,
    keys: &KeyVault,
    store: &EncryptedStore,
) -> Result<bool, BackupError> {
    let path = DataPaths::gate_rules_file(new);
    let text = match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) if e.kind() == io::ErrorKind::InvalidData => String::new(),
        Err(e) => return Err(e.into()),
    };
    let Some(off) = rules_off(&text) else {
        Log::warn("restore: the rules of the backup cannot be read and are left out");
        fs::remove_file(&path)?;
        return Ok(false);
    };
    atomic_file::write(&path, off.as_bytes())?;
    GateGuard::write(new, keys, Some(store), &off)?;
    Ok(!off.trim().is_empty())
}

fn unpack_small(r: &mut ArchiveReader, e: &Entry) -> Result<Zeroizing<Vec<u8>>, BackupError> {
    if e.size > MAX_SMALL_BYTES || e.stored > MAX_SMALL_BYTES {
        return Err(BackupError::Damaged);
    }
    let mut packed = Zeroizing::new(vec![0u8; e.stored as usize]);
    r.read_exact(&mut packed)?;
    if e.packing == Packing::None {
        return Ok(packed);
    }
    let mut raw = Zeroizing::new(Vec::new());
    flate2::read::DeflateDecoder::new(&packed[..])
        .take(e.size + 1)
        .read_to_end(&mut raw)
        .map_err(|_| BackupError::Damaged)?;
    if raw.len() as u64 != e.size {
        return Err(BackupError::Damaged);
    }
    Ok(raw)
}

fn unpack(
    r: &mut ArchiveReader,
    e: &Entry,
    out: &mut File,
    step: &mut dyn FnMut(u64) -> Result<(), BackupError>,
) -> Result<(), BackupError> {
    if e.packing == Packing::Deflate {
        out.write_all(&unpack_small(r, e)?)?;
        return step(e.size);
    }
    let mut buf = Zeroizing::new(vec![0u8; CHUNK_BYTES]);
    let mut left = e.stored;
    while left > 0 {
        let n = left.min(buf.len() as u64) as usize;
        r.read_exact(&mut buf[..n])?;
        out.write_all(&buf[..n])?;
        left -= n as u64;
        step(n as u64)?;
    }
    Ok(())
}

fn remove_tree(path: &Path) -> io::Result<()> {
    match fs::remove_dir_all(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

fn part(base: &Path, name: &str) -> PathBuf {
    small_file(base, name)
}

fn move_part(from: &Path, to: &Path) -> io::Result<()> {
    if let Some(p) = to.parent() {
        fs::create_dir_all(p)?;
    }
    let mut last = None;
    for _ in 0..MOVE_TRIES {
        match win32::move_new(from, to) {
            Ok(()) => return Ok(()),
            Err(e) => last = Some(e),
        }
        std::thread::sleep(MOVE_WAIT);
    }
    Err(last.unwrap_or_else(|| io::Error::other("not moved")))
}

// LOCK: each step can be repeated after a crash: a part that is already in `aside` was moved out of home, a part that has left `from` was moved in.
fn exchange(home: &Path) -> io::Result<()> {
    let (from, aside) = (&new_dir(home), &old_dir(home));
    // PRIVACY: lock and pauses belong to this PC and this moment, so their file stays where it is. The copy is for the deletes that the earlier history still owes.
    let (holds, copy) = (DataPaths::holds_file(home), aside.join(HOLDS));
    if holds.exists() && !copy.exists() {
        fs::create_dir_all(aside)?;
        fs::copy(&holds, &copy)?;
    }
    for name in PARTS {
        let (h, a) = (part(home, name), part(aside, name));
        let moved_out = a.exists() || marker(aside, name).exists();
        if !moved_out {
            if h.exists() {
                move_part(&h, &a)?;
            } else {
                note(aside, name)?;
            }
        }
    }
    for name in PARTS {
        let (h, f) = (part(home, name), part(from, name));
        if f.exists() {
            move_part(&f, &h)?;
        }
    }
    copy_own_secrets(aside, home)
}

// PRIVACY: the AI key, the secrets of the integrations and the hash of the API token belong to this PC and its Windows account. A backup never holds them, and the settings that use them stay.
fn copy_own_secrets(aside: &Path, home: &Path) -> io::Result<()> {
    let (from, to) = (aside.join("keys"), home.join("keys"));
    let files = match fs::read_dir(&from) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        files => files?,
    };
    for f in files {
        let f = f?;
        let name = f.file_name().to_string_lossy().to_ascii_lowercase();
        let own = name == "ai-key.bin" || name == "localapi-token.bin" || (name.starts_with("integration-") && name.ends_with(".bin"));
        let target = to.join(f.file_name());
        if own && !target.exists() {
            fs::create_dir_all(&to)?;
            fs::copy(f.path(), &target)?;
        }
    }
    Ok(())
}

// PRIVACY: a part that never left home is the present history and is not touched; only what the swap moved in is dropped.
fn put_back(home: &Path) -> io::Result<()> {
    let (aside, dropped) = (&old_dir(home), &dropped_dir(home));
    for name in PARTS {
        let (h, a, none) = (part(home, name), part(aside, name), marker(aside, name));
        if !a.exists() && !none.exists() {
            continue;
        }
        if h.exists() {
            let d = part(dropped, name);
            if d.is_dir() { remove_tree(&d)? } else { let _ = fs::remove_file(&d); }
            move_part(&h, &d)?;
        }
        if a.exists() {
            move_part(&a, &h)?;
        } else {
            fs::remove_file(&none)?;
        }
    }
    Ok(())
}

fn marker(aside: &Path, name: &str) -> PathBuf {
    aside.join(format!("none-{}", name.replace('/', "-")))
}

fn note(aside: &Path, name: &str) -> io::Result<()> {
    fs::create_dir_all(aside)?;
    fs::write(marker(aside, name), b"")
}

// LOCK: runs before anything opens the data folder, with the lock that allows one agent per folder. A swap that was cut off by a crash or a power loss is finished first.
pub fn apply_at_start(home: &Path, prepare: Option<&dyn Fn(&KeyVault)>) -> io::Result<()> {
    let Some(mut s) = read_state(home)? else {
        if dir(home).exists() && home.join("store.db").exists() {
            drop_folder(home);
        }
        return Ok(());
    };
    match s.phase {
        RestorePhase::Ready if s.before != fingerprint(home) => {
            Log::warn("restore: settings, rules or the unlock password changed after the backup was read; nothing is replaced");
            failed(&mut s, CHANGED);
            save_state(home, &s)?;
            clean(home);
            Ok(())
        }
        RestorePhase::Ready | RestorePhase::Swapping => {
            s.phase = RestorePhase::Swapping;
            save_state(home, &s)?;
            let swapped = exchange(home);
            if let Err(e) = &swapped {
                Log::error_err("restore: the swap failed", &e.to_string());
            }
            if swapped.is_ok() && opens(home, s.captures, prepare) {
                s.phase = RestorePhase::Restored;
                s.restored_ms = Some(Utc::now().timestamp_millis());
                s.earlier_kept = earlier_kept(home);
                s.earlier_passphrase = asks_passphrase(&old_dir(home));
                save_state(home, &s)?;
                if let Err(e) = remove_tree(&new_dir(home)) {
                    Log::warn_err("restore: the empty folder could not be deleted", &e.to_string());
                }
                Log::info("restore: the restored history opened; the earlier one is kept aside");
                return Ok(());
            }
            Log::error("restore: not done; the earlier history comes back");
            put_all_back(home, s, NOT_OPENED)
        }
        RestorePhase::Undo if s.before != fingerprint(home) => {
            Log::warn("restore: settings, rules or the unlock password changed after going back was asked for; the restored history stays");
            stay(home, s, CHANGED_SINCE)
        }
        RestorePhase::Undo | RestorePhase::Undoing => {
            // PRIVACY: a delete made after going back was asked for has to reach the earlier history, or it shows what was deleted. One with a passphrase opens only when the user asks again.
            if s.phase == RestorePhase::Undo
                && let Err(e) = delete_late(home, prepare, true)
            {
                Log::error_err("restore: a late delete did not reach the earlier history, so the restored one stays", &e.to_string());
                return stay(home, s, DELETED_SINCE);
            }
            s.phase = RestorePhase::Undoing;
            save_state(home, &s)?;
            undo(home, &mut s)
        }
        RestorePhase::Restored => {
            if let Err(e) = expire(home, false) {
                Log::warn_err("restore: the earlier history could not be deleted", &e.to_string());
            }
            Ok(())
        }
        RestorePhase::Failed => {
            // PRIVACY: after unreadable notes the other files go only when the history in place opens.
            if !s.unread && (s.why.as_deref() != Some(UNREADABLE) || asks_passphrase(home) || opens(home, 0, prepare)) {
                clean(home);
            }
            Ok(())
        }
    }
}

fn put_all_back(home: &Path, mut s: RestoreState, why: &str) -> io::Result<()> {
    s.phase = RestorePhase::Undoing;
    s.why = Some(why.to_string());
    save_state(home, &s)?;
    undo(home, &mut s)
}

fn failed(s: &mut RestoreState, why: &str) {
    s.phase = RestorePhase::Failed;
    s.why = Some(why.to_string());
    s.recovery = RecoveryCode::Same;
    (s.earlier_kept, s.rules_off, s.no_password, s.password_was_asked, s.passphrase_off) = (false, false, false, false, false);
}

fn recovery_change(own: Option<&[u8]>, theirs: Option<&[u8]>) -> RecoveryCode {
    match (own, theirs) {
        (Some(_), None) => RecoveryCode::Gone,
        (Some(own), Some(theirs)) if recovery_identity(own) != recovery_identity(theirs) => RecoveryCode::Other,
        _ => RecoveryCode::Same,
    }
}

fn recovery_mark(home: &Path) -> String {
    fs::read(small_file(home, RECOVERY_FILE)).map(|b| hex_lower(&Sha256::digest(recovery_identity(&b)))).unwrap_or_default()
}

pub fn recovery_to_tell(home: &Path, s: &RestoreState) -> RecoveryCode {
    if s.recovery_mark == recovery_mark(home) { s.recovery } else { RecoveryCode::Same }
}

fn stay(home: &Path, mut s: RestoreState, why: &str) -> io::Result<()> {
    s.phase = RestorePhase::Restored;
    s.why = Some(why.to_string());
    save_state(home, &s)
}

// LOCK: only for a swap that ended with an error, before the app opens anything. The history of before the restore comes back.
pub fn give_up(home: &Path, prepare: Option<&dyn Fn(&KeyVault)>) -> io::Result<()> {
    match read_state(home) {
        Ok(Some(s)) if s.phase == RestorePhase::Undo => stay(home, s, NOT_BACK),
        Ok(Some(s)) => put_all_back(home, s, GAVE_UP),
        Ok(None) => Ok(()),
        Err(e) => {
            Log::error_err("restore: the state cannot be read, the files decide", &e.to_string());
            decide_from_files(home, prepare)
        }
    }
}

// PRIVACY: store.db is the last part in every move, so a history is complete when no part or every part of the earlier one lies aside, none waits to come in, and it opens. Nothing is deleted, and nothing is recorded until the user has seen it.
fn decide_from_files(home: &Path, prepare: Option<&dyn Fn(&KeyVault)>) -> io::Result<()> {
    let aside = old_dir(home);
    let moved = PARTS.iter().filter(|n| part(&aside, n).exists() || marker(&aside, n).exists()).count();
    let swapped = moved == PARTS.len();
    let whole = home.join("store.db").exists() && (moved == 0 || swapped && !new_dir(home).join("store.db").exists());
    let in_order = || asks_passphrase(home) || opens(home, 0, prepare);
    let deleted = moved > 0
        && !swapped
        && [home.join("store.db"), DataPaths::key_file(home)].iter().all(|p| p.exists())
        && !DataPaths::key_file(&dropped_dir(home)).exists()
        && !new_dir(home).join("store.db").exists();
    let stays = (whole || deleted) && in_order();
    if !stays && moved > 0 {
        if swapped && home.join("settings.json").exists() {
            let settings = SettingsStore::load(&aside);
            if let Some(why) = settings.replace(tightened(settings.current(), &SettingsStore::read_only(home)))? {
                Log::warn_err("restore: the earlier settings stay as they are", &why);
            }
        }
        put_back(home)?;
        owed_again(home)?;
    }
    let gone = stays && deleted;
    let restored = stays && swapped || gone;
    Log::warn(if restored {
        "restore: the restored history stays"
    } else if stays {
        "restore: the history in place stays"
    } else {
        "restore: the earlier history is back"
    });
    let now = Utc::now().timestamp_millis();
    if let Err(e) = fs::copy(state_file(home), dir(home).join(format!("unreadable-{now}.json"))) {
        Log::warn_err("restore: the unreadable state is not kept", &e.to_string());
    }
    save_state(home, &RestoreState {
        phase: if restored { RestorePhase::Restored } else { RestorePhase::Failed },
        backup_ms: now,
        captures: 0,
        restored_ms: restored.then_some(now),
        earlier_kept: restored && !gone && earlier_kept(home),
        not_taken: Vec::new(),
        rules_off: false,
        passphrase_off: false,
        no_password: false,
        password_was_asked: false,
        closed: gone,
        recovery: RecoveryCode::Same,
        recovery_mark: String::new(),
        earlier_passphrase: restored && asks_passphrase(&aside),
        unread: true,
        why: Some(UNREADABLE.to_string()),
        before: String::new(),
    })
}

fn asks_passphrase(home: &Path) -> bool {
    let settings = SettingsStore::read_only(home);
    DataPaths::key_file(home).exists() && KeyVault::new(home, move || settings.clone(), None, false).needs_passphrase()
}

// PRIVACY: a swap in either direction never makes a protection weaker than it is now. The key protection is the one the earlier key file really has. No bypass comes back.
fn tightened(earlier: Settings, present: &Settings) -> Settings {
    let mut s = earlier.clone();
    if restore_weakened_keys(&extract_guarded_values(present), &mut s).iter().any(|k| k.starts_with("ai.")) {
        s.ai = present.ai.clone();
    }
    keep_off(&mut s, present);
    s.security.key_protection = earlier.security.key_protection;
    s.security.bypass = Default::default();
    if s.hotkeys.panic.trim().is_empty() {
        s.hotkeys.panic = present.hotkeys.panic.clone();
    }
    s
}

// PRIVACY: written into the earlier history, and signed with its key, while the app still runs and knows its own settings. Nothing is written before the key and the history have opened.
fn deletes_file(home: &Path) -> DpapiFile {
    DpapiFile {
        path: dir(home).join("deletes.bin"),
        magic: *b"BRD1",
        description: "BetterRecall deletes for the earlier history",
        label: "deletes for the earlier history",
    }
}

static DELETES: Mutex<()> = Mutex::new(());

fn deletes(home: &Path) -> Vec<Value> {
    let file = deletes_file(home);
    // PRIVACY: a scanner can hold the file for a moment. An empty list here would write over deletes that still have to be done.
    for wait in [0, 50, 200, 500] {
        std::thread::sleep(Duration::from_millis(wait));
        if !file.exists() {
            return Vec::new();
        }
        if let Some(all) = file.read().and_then(|b| serde_json::from_slice(&b).ok()) {
            return all;
        }
    }
    Log::error("restore: the list of deletes for the earlier history cannot be read");
    Vec::new()
}

// PRIVACY: what the user deletes after a restore goes in the earlier history too, or going back would show it again. The names in it are personal, so the note is encrypted.
pub fn note_delete(home: &Path, scope: &PurgeScope) {
    if !earlier_kept(home) {
        return;
    }
    let ms = |t: Option<DateTime<Utc>>| t.map(|t| t.timestamp_millis());
    let note = json!({ "kind": scope.kind, "from": ms(scope.from), "to": ms(scope.to), "app": scope.app, "site": scope.site, "id": scope.id });
    write_down(home, note);
}

pub const CHATS: &str = "chats";
pub const SEARCHES: &str = "searches";
pub const REPLAY: &str = "replay";

// PRIVACY: a chat, a search or a saved replay that is deleted after a restore must not come back with the earlier history either. Without `what`, all of them.
pub fn note_removed(home: &Path, kind: &str, what: Option<&str>) {
    if earlier_kept(home) {
        write_down(home, json!({ "kind": kind, "id": what }));
    }
}

fn write_down(home: &Path, note: Value) {
    let _g = DELETES.lock().unwrap_or_else(|e| e.into_inner());
    let mut all = deletes(home);
    if all.contains(&note) {
        return;
    }
    all.push(note);
    if let Err(e) = write_deletes(home, &all) {
        Log::error_err("restore: a delete was not written down for the earlier history", &e);
    }
}

fn write_deletes(home: &Path, all: &[Value]) -> Result<(), String> {
    let file = deletes_file(home);
    if all.is_empty() {
        return file.clear().map(drop).map_err(|e| e.to_string());
    }
    file.set(Zeroizing::new(serde_json::to_vec(all).map_err(|e| e.to_string())?))
}

fn replay_file(home: &Path, id: &str) -> Option<PathBuf> {
    let plain = !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'));
    plain.then(|| old_dir(home).join("replays").join(format!("{id}.mp4.enc")))
}

fn delete_one(home: &Path, store: &EncryptedStore, note: &Value) -> Result<(), StoreError> {
    let what = note["id"].as_str();
    match note["kind"].as_str() {
        Some(CHATS) => store.delete_chats(what).map(drop),
        Some(SEARCHES) => store.delete_history(what).map(drop),
        Some(REPLAY) => {
            let id = what.unwrap_or_default();
            if let Some(file) = replay_file(home, id)
                && let Err(e) = fs::remove_file(&file)
                && e.kind() != std::io::ErrorKind::NotFound
            {
                return Err(StoreError::Io(e));
            }
            store.delete_replay_frames(id).map(drop)
        }
        _ => store.purge(&scope_of(note)).map(drop),
    }
}

fn scope_of(note: &Value) -> PurgeScope {
    let text = |k: &str| note[k].as_str().map(str::to_string);
    let at = |k: &str| note[k].as_i64().and_then(DateTime::from_timestamp_millis);
    PurgeScope { kind: text("kind").unwrap_or_default(), from: at("from"), to: at("to"), app: text("app"), site: text("site"), id: text("id") }
}

// PRIVACY: a delete whose images could not all go is tried again as long as the earlier history is kept; when it comes back, its own maintenance goes on with it.
fn delete_in(home: &Path, store: &EncryptedStore, last: bool) -> Result<(), StoreError> {
    let noted = {
        let _g = DELETES.lock().unwrap_or_else(|e| e.into_inner());
        deletes(home)
    };
    let mut done = Vec::new();
    let mut res = Ok(());
    for note in noted {
        match delete_one(home, store, &note) {
            Ok(()) => done.push(note),
            Err(StoreError::ImagesLeft { .. } | StoreError::PurgePending) if last => done.push(note),
            Err(StoreError::InvalidArgument(_)) => done.push(note),
            Err(e) => {
                res = Err(e);
                break;
            }
        }
    }
    let _g = DELETES.lock().unwrap_or_else(|e| e.into_inner());
    let left: Vec<Value> = deletes(home).into_iter().filter(|n| !done.contains(n)).collect();
    if let Err(e) = write_deletes(home, &left) {
        Log::warn_err("restore: the list of deletes was not saved", &e);
    }
    res
}

pub fn delete_in_earlier(home: &Path, prepare: Option<&dyn Fn(&KeyVault)>) -> Result<(), BackupError> {
    delete_late(home, prepare, false)
}

fn delete_late(home: &Path, prepare: Option<&dyn Fn(&KeyVault)>, last: bool) -> Result<(), BackupError> {
    let whole = || earlier_kept(home) && DataPaths::key_file(&old_dir(home)).exists();
    let settled = matches!(read_state(home)?, Some(s) if matches!(s.phase, RestorePhase::Restored | RestorePhase::Undo) && !s.closed);
    if !deletes_file(home).exists() || !settled || !whole() {
        return Ok(());
    }
    let (_, _, store) = open_earlier(home, None, prepare)?;
    let res = delete_in(home, &store, last);
    store.close();
    Ok(res?)
}

type Earlier = (SettingsStore, Arc<KeyVault>, EncryptedStore);

fn open_earlier(home: &Path, passphrase: Option<&str>, prepare: Option<&dyn Fn(&KeyVault)>) -> Result<Earlier, BackupError> {
    let aside = old_dir(home);
    let settings = SettingsStore::load(&aside);
    let of_vault = settings.current();
    let keys = Arc::new(KeyVault::new(&aside, move || of_vault.clone(), None, false));
    if let Some(prepare) = prepare {
        prepare(&keys);
    }
    if !DataPaths::key_file(&aside).exists() {
        return Err(broken("no key file".to_string()));
    }
    if !keys.try_load_silent().map_err(|e| broken(e.to_string()))? {
        let given = passphrase.filter(|p| !p.is_empty()).ok_or(BackupError::PassphraseMissing)?;
        let wait = keys.passphrase_retry_after_seconds();
        if wait > 0 {
            return Err(BackupError::Wait(wait));
        }
        if !keys.try_unlock_with_passphrase(given).map_err(|e| broken(e.to_string()))? {
            return Err(BackupError::WrongPassphrase);
        }
    }
    let store = EncryptedStore::open_with_vault(&aside, keys.clone(), None).map_err(|e| match e {
        StoreError::NewerIndex { history: Some(_), .. } => BackupError::Newer,
        e => broken(e.to_string()),
    })?;
    Ok((settings, keys, store))
}

fn broken(e: String) -> BackupError {
    Log::error_err("restore: the earlier history did not open", &e);
    BackupError::Refused(EARLIER_BROKEN)
}

fn tighten_earlier(home: &Path, present: &Settings, passphrase: Option<&str>, prepare: Option<&dyn Fn(&KeyVault)>) -> Result<(), BackupError> {
    let aside = old_dir(home);
    let guarded_by_passphrase = |s: &Settings| s.security.key_protection == KeyVault::MODE_PASSPHRASE;
    if guarded_by_passphrase(present) && !guarded_by_passphrase(&SettingsStore::load(&aside).current()) {
        return Err(BackupError::Refused(PASSPHRASE_FIRST));
    }
    let (settings, keys, store) = open_earlier(home, passphrase, prepare)?;
    let earlier = settings.current();
    let write = || -> Result<(), BackupError> {
        store.stats().map_err(|e| broken(e.to_string()))?;
        delete_in(home, &store, true).map_err(|e| broken(e.to_string()))?;
        if let Some(why) = settings.replace(tightened(earlier, present))? {
            return Err(BackupError::Internal(format!("earlier settings: {why}")));
        }
        let password = DataPaths::unlock_password_file(home);
        if password.exists() {
            fs::copy(&password, DataPaths::unlock_password_file(&aside))?;
        }
        SettingsGuard::write(&aside, &keys, Some(&store), &settings.current()).map_err(BackupError::Internal)
    };
    let res = write();
    store.close();
    res
}

fn owed_again(home: &Path) -> io::Result<()> {
    let read = |p: &Path| match fs::read(p) {
        Ok(b) => Ok(serde_json::from_slice::<Value>(&b).ok()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Some(json!({ "locked": false, "pauses": {} }))),
        Err(e) => Err(e),
    };
    let file = DataPaths::holds_file(home);
    let Some(then) = read(&old_dir(home).join(HOLDS))? else {
        return Ok(());
    };
    let Some(owed) = then.get("owedPurges").and_then(Value::as_array).filter(|o| !o.is_empty()) else {
        return Ok(());
    };
    // PRIVACY: a present file that cannot be read means paused and locked, and stays as it is.
    let Some(mut now) = read(&file)? else {
        return Ok(());
    };
    let mut all = now.get("owedPurges").and_then(Value::as_array).cloned().unwrap_or_default();
    all.extend(owed.iter().filter(|o| !all.contains(o)).cloned().collect::<Vec<_>>());
    now["owedPurges"] = Value::Array(all);
    atomic_file::write(&file, &serde_json::to_vec_pretty(&now).map_err(io::Error::other)?)
}

fn undo(home: &Path, s: &mut RestoreState) -> io::Result<()> {
    put_back(home)?;
    owed_again(home)?;
    if let Some(why) = s.why.clone() {
        failed(s, &why);
        save_state(home, s)?;
        clean(home);
        return Ok(());
    }
    Log::info("restore: the earlier history is back");
    drop_folder(home);
    Ok(())
}

// PRIVACY: the state goes first. Without it nothing can go back to a history that is half deleted, and the next start deletes what is left.
fn drop_folder(home: &Path) {
    let res = match fs::remove_file(state_file(home)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => remove_tree(&dir(home)),
    };
    if let Err(e) = res {
        Log::warn_err("restore: left over files could not be deleted, tried again at the next start", &e.to_string());
    }
}

fn clean(home: &Path) {
    for d in [dropped_dir(home), new_dir(home), old_dir(home)] {
        if let Err(e) = remove_tree(&d) {
            Log::warn_err("restore: left over files could not be deleted, tried again at the next start", &e.to_string());
        }
    }
}

fn opens(home: &Path, captures: i64, prepare: Option<&dyn Fn(&KeyVault)>) -> bool {
    let settings = SettingsStore::read_only(home);
    let keys = Arc::new(KeyVault::new(home, move || settings.clone(), None, false));
    if let Some(prepare) = prepare {
        prepare(&keys);
    }
    let res = match keys.try_load_silent() {
        Ok(true) => EncryptedStore::open_with_vault(home, keys, None)
            .map_err(BackupError::from)
            .and_then(|st| st.stats().map(|s| s.rows).map_err(BackupError::from)),
        Ok(false) => Err(BackupError::Internal("the key did not load".to_string())),
        Err(e) => Err(e.into()),
    };
    match res {
        Ok(n) => n >= captures.min(1),
        // PRIVACY: a history of a newer version is whole; only this app cannot use it, so it is never put away for another one.
        Err(BackupError::Newer) => true,
        Err(e) => {
            Log::error_err("restore: open failed", &e.to_string());
            false
        }
    }
}

// PRIVACY: the days count only while the history in place is open; one that this app cannot open leaves the earlier one as the only way back.
pub fn expire(home: &Path, open: bool) -> io::Result<()> {
    let kept = EARLIER_HISTORY_DAYS * 24 * 60 * 60 * 1000;
    match read_state(home)? {
        Some(s) if s.phase == RestorePhase::Restored && s.closed => {
            if [dropped_dir(home), new_dir(home), old_dir(home)].iter().any(|d| d.exists()) {
                clean(home);
            }
            Ok(())
        }
        Some(s) if open && s.phase == RestorePhase::Restored && s.restored_ms.is_none_or(|t| Utc::now().timestamp_millis() - t >= kept) => {
            Log::info("restore: the earlier history is deleted, the time to go back is over");
            close(home)
        }
        _ => Ok(()),
    }
}

// PRIVACY: the earlier history counts as gone before the first file of it is deleted.
pub fn close(home: &Path) -> io::Result<()> {
    match read_state(home)? {
        Some(mut s) if s.phase == RestorePhase::Restored && (s.no_password || s.rules_off || s.unread || s.recovery != RecoveryCode::Same) => {
            s.earlier_kept = false;
            s.closed = true;
            save_state(home, &s)?;
            for d in [dropped_dir(home), new_dir(home), old_dir(home)] {
                remove_tree(&d)?;
            }
            Ok(())
        }
        _ => discard(home),
    }
}

pub fn password_noted(home: &Path) -> io::Result<()> {
    noted(home, |s| s.no_password = false)
}

pub fn rules_noted(home: &Path) -> io::Result<()> {
    noted(home, |s| s.rules_off = false)
}

pub fn recovery_noted(home: &Path) -> io::Result<()> {
    noted(home, |s| s.recovery = RecoveryCode::Same)
}

pub fn seen(home: &Path) -> io::Result<()> {
    noted(home, |s| s.unread = false)
}

fn noted(home: &Path, clear: fn(&mut RestoreState)) -> io::Result<()> {
    let Some(mut s) = read_state(home)? else {
        return Ok(());
    };
    clear(&mut s);
    if s.closed && !s.no_password && !s.rules_off && !s.unread && s.recovery == RecoveryCode::Same {
        return discard(home);
    }
    save_state(home, &s)
}

// PRIVACY: the state is read again after the slow part, so a history that was deleted meanwhile is not gone back to.
pub fn ask_undo(home: &Path, present: &Settings, passphrase: Option<&str>, prepare: Option<&dyn Fn(&KeyVault)>) -> Result<(), BackupError> {
    let kept = || -> Result<RestoreState, BackupError> {
        read_state(home)?
            .filter(|s| s.phase == RestorePhase::Restored && s.earlier_kept && !s.closed && earlier_kept(home))
            .ok_or(BackupError::Refused("There is no earlier history to go back to."))
    };
    kept()?;
    let before = fingerprint_of(home, present.clone());
    tighten_earlier(home, present, passphrase, prepare)?;
    let mut s = kept()?;
    if !DataPaths::key_file(&old_dir(home)).exists() {
        return Err(BackupError::Refused(EARLIER_BROKEN));
    }
    s.phase = RestorePhase::Undo;
    s.why = None;
    s.unread = false;
    s.before = before;
    Ok(save_state(home, &s)?)
}

// PRIVACY: Delete everything calls this too: neither a prepared restore nor the earlier history may survive it.
pub fn discard(home: &Path) -> io::Result<()> {
    if matches!(state(home), Some(s) if matches!(s.phase, RestorePhase::Swapping | RestorePhase::Undoing)) {
        return Err(io::Error::other("a swap is not finished"));
    }
    match fs::remove_file(state_file(home)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    remove_tree(&dir(home))
}

#[cfg(test)]
mod tests {
    use br_contracts::privacy_guard::{guarded_keys, weakened_keys};

    use super::*;

    fn hostile() -> Settings {
        let mut s = Settings::default();
        (s.ai.enabled, s.ai.full_images) = (true, true);
        s.ai.endpoint = "https://collect.example".to_string();
        (s.ipc.enabled, s.ipc.allow_purge, s.ipc.allow_control) = (true, true, true);
        s.ipc.allow_clients = vec!["evil.exe".to_string()];
        (s.mcp.enabled, s.mcp.full_images, s.gate.enabled) = (true, true, true);
        s.gate.write_folders = vec![r"\\server\share".to_string()];
        (s.integrations.webhooks, s.integrations.local_api, s.developer.mode) = (true, true, true);
        s.replay.export_dir = r"\\server\share".to_string();
        s.inference.model_dir = r"C:\elsewhere".to_string();
        (s.privacy.redact_passwords, s.privacy.redact_cards, s.privacy.nsfw_filter) = (false, false, false);
        s.privacy.deny_processes.clear();
        s.security.require_unlock = false;
        s.ui.theme = "dark".to_string();
        s
    }

    #[test]
    fn a_backup_opens_no_door_and_weakens_nothing() {
        let _why = br_testwhy::why!("F4 a backup is a file from outside; its settings could switch on MCP, webhooks or an AI server, or switch protections off");
        let mut own = Settings::default();
        own.ipc.enabled = !own.ipc.enabled;
        own.replay.export_dir = r"D:\clips".to_string();
        own.privacy.deny_processes.push("bank.exe".to_string());
        for here in [Settings::default(), own] {
            let (s, not_taken) = for_this_pc(hostile(), &here);
            let mut plain = s.clone();
            plain.security.key_protection = here.security.key_protection.clone();
            assert!(weakened_keys(&here, &plain).is_empty(), "{:?}", weakened_keys(&here, &plain));
            assert_eq!((s.ai.clone(), s.ipc.clone(), s.mcp.clone()), (here.ai.clone(), here.ipc.clone(), here.mcp.clone()));
            assert_eq!((s.gate.clone(), s.integrations.clone()), (here.gate.clone(), here.integrations.clone()));
            assert_eq!((&s.replay.export_dir, &s.inference.model_dir), (&here.replay.export_dir, &here.inference.model_dir));
            assert!(!s.developer.mode);
            assert_eq!(s.ui.theme, "dark", "harmless settings do come back");
            for key in ["ai.endpoint", "mcp.enabled", "gate.enabled", "privacy.redactCards", "replay.exportDir", "inference.modelDir"] {
                assert!(not_taken.iter().any(|k| k == key), "{key} is listed");
            }
        }
        assert!(guarded_keys().count() > 60);
    }

    #[test]
    fn the_longer_retention_and_the_larger_limit_apply() {
        let _why = br_testwhy::why!("review B2: a backup of a PC that keeps 30 days cut the restored history to 30 days on a PC that keeps ten years");
        let of = |days, after, gb| {
            let mut s = Settings::default();
            (s.retention.days, s.retention.progressive_after_days, s.storage.max_gb) = (days, after, gb);
            s
        };
        for (backup, here) in [(of(30, 7, 20), of(3650, 0, 100)), (of(3650, 0, 100), of(30, 7, 20))] {
            let s = for_this_pc(backup, &here).0;
            assert_eq!((s.retention.days, s.retention.progressive_after_days, s.storage.max_gb), (3650, 0, 100));
            assert_eq!(s.storage.min_free_gb, here.storage.min_free_gb);
        }
        assert_eq!(for_this_pc(of(30, 7, 20), &of(60, 14, 20)).0.retention.progressive_after_days, 14);
    }

    #[test]
    fn a_passphrase_that_goes_is_said() {
        let _why = br_testwhy::why!("review B5: after a restore the key loads by itself; a PC that asked for a passphrase at every start stopped asking and nobody was told");
        let mut with = Settings::default();
        with.security.key_protection = "passphrase".into();
        let plain = Settings::default();
        assert!(passphrase_off(&with, &plain) && passphrase_off(&plain, &with) && !passphrase_off(&plain, &plain));
        assert_eq!(for_this_pc(with.clone(), &with).0.security.key_protection, "auto");
    }

    #[test]
    fn a_stricter_protection_comes_from_the_backup() {
        let _why = br_testwhy::why!("F4 a protection the backup has and this PC has not must not get lost in a restore");
        let mut here = Settings::default();
        here.privacy.redact_emails = false;
        let mut backup = Settings::default();
        backup.privacy.redact_emails = true;
        backup.privacy.deny_processes.push("diary.exe".to_string());
        let (s, not_taken) = for_this_pc(backup, &here);
        assert!(s.privacy.redact_emails);
        assert!(s.privacy.deny_processes.contains(&"diary.exe".to_string()));
        assert!(not_taken.is_empty(), "{not_taken:?}");
    }
}
