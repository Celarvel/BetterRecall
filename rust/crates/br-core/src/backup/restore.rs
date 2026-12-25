// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Restore: builds the history of a backup beside the present one, swaps at the next start, keeps the present one aside.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use br_contracts::backup::{BackupInfo, EARLIER_HISTORY_DAYS, RestorePhase, RestoreState};
use br_contracts::privacy_guard::{extract_guarded_values, restore_weakened_keys};
use br_contracts::{AuditEntry, DataPaths, Settings, atomic_file};
use chrono::Utc;
use zeroize::Zeroizing;

use super::container::{ArchiveReader, CHUNK_BYTES, Entry, Packing, Secret};
use super::{BackupError, GIB, known_name, small_file};
use crate::crypto::KeyVault;
use crate::crypto::key_vault::STORE_LABEL;
use crate::gate_guard::GateGuard;
use crate::log::Log;
use crate::settings_guard::SettingsGuard;
use crate::settings_store::SettingsStore;
use crate::store::EncryptedStore;
use crate::store::set_aside::key_fits;
use crate::win32;

const SCHEMA: i32 = 2;
const MOVE_TRIES: usize = 50;
const MOVE_WAIT: Duration = Duration::from_millis(100);

// Everything that belongs to one history. Models, logs, updates and the app itself stay where they are.
const PARTS: [&str; 11] = [
    "keys",
    "settings.json",
    "gate",
    "replay-folders.json",
    "holds.json",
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
    serde_json::from_slice(&fs::read(state_file(home)).ok()?).ok()
}

fn save_state(home: &Path, s: &RestoreState) -> io::Result<()> {
    let json = serde_json::to_vec(s).map_err(io::Error::other)?;
    atomic_file::write(&state_file(home), &json)
}

pub fn earlier_kept(home: &Path) -> bool {
    old_dir(home).join("store.db").exists()
}

pub fn read_info(path: &Path, password: &str, retention_days: i32, stop: &dyn Fn() -> bool) -> Result<BackupInfo, BackupError> {
    let file = File::open(path)?;
    let bytes = file.metadata()?.len();
    let r = ArchiveReader::open(file, &Secret::Password(password), stop)?;
    check_version(&r)?;
    Ok(BackupInfo {
        created_ms: r.index.created_ms,
        app_version: r.index.app_version.clone(),
        bytes,
        captures: r.index.captures,
        oldest_ms: r.index.oldest_ms,
        newest_ms: r.index.newest_ms,
        months_left_out: r.index.months_left_out.len(),
        retention_days,
    })
}

fn numbers(v: &str) -> [u64; 3] {
    let mut out = [0; 3];
    for (o, p) in out.iter_mut().zip(v.split(['-', '+']).next().unwrap_or_default().split('.')) {
        *o = p.parse().unwrap_or(0);
    }
    out
}

fn check_version(r: &ArchiveReader) -> Result<(), BackupError> {
    if r.index.schema > SCHEMA || numbers(&r.index.app_version) > numbers(env!("CARGO_PKG_VERSION")) {
        return Err(BackupError::Newer);
    }
    Ok(())
}

pub struct Request<'a> {
    pub home: &'a Path,
    pub path: &'a Path,
    pub password: &'a str,
    pub present: &'a Settings,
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
        _ if earlier_kept(req.home) => {
            return Err(BackupError::Refused("Go back to the earlier history or delete it first."));
        }
        _ => {}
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
    let mut r = ArchiveReader::open(File::open(req.path)?, &Secret::Password(req.password), stop)?;
    check_version(&r)?;
    let entries = std::mem::take(&mut r.index.entries);
    let mut seen = HashSet::new();
    if entries.iter().any(|e| !known_name(&e.name) || !seen.insert(e.name.to_ascii_lowercase())) || !seen.contains("store.db") {
        return Err(BackupError::Damaged);
    }
    let total = entries.iter().try_fold(0u64, |a, e| a.checked_add(e.size)).ok_or(BackupError::Damaged)?;
    let needed = total.saturating_add(GIB);
    if win32::free_disk_bytes(req.home).is_some_and(|free| (free as u64) < needed) {
        return Err(BackupError::NoSpace { needed });
    }

    let new = new_dir(req.home);
    let mut done = 0;
    for e in &entries {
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
    }
    let store = EncryptedStore::open_with_vault(&new, keys.clone(), None)?;
    store.check_restored(index.captures)?;
    if stop() {
        return Err(BackupError::Cancelled);
    }

    let (next, not_taken) = for_this_pc(settings.current(), req.present);
    if let Some(why) = settings.replace(next)? {
        return Err(BackupError::Internal(format!("restored settings: {why}")));
    }
    store.forget_outside_state()?;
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

    // PRIVACY: the unlock password of this PC goes on protecting the window; the one in the backup is used only where none is set.
    let own = DataPaths::unlock_password_file(req.home);
    if own.exists() {
        fs::copy(&own, DataPaths::unlock_password_file(&new))?;
    }
    let state = RestoreState {
        phase: RestorePhase::Ready,
        backup_ms: index.created_ms,
        captures: index.captures,
        restored_ms: None,
        earlier_kept: false,
        not_taken,
        rules_off: rules,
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
    s.replay.export_dir = here.replay.export_dir.clone();
    s.replay.encoder = here.replay.encoder.clone();
    s.replay.encoder_adapter = here.replay.encoder_adapter.clone();
    s.inference = here.inference.clone();
    s.inference.embedding_model = backup.inference.embedding_model.clone();
    s.inference.embedding_precision = backup.inference.embedding_precision.clone();
    let present = extract_guarded_values(here);
    restore_weakened_keys(&present, &mut s);
    s.security.key_protection = "auto".to_string();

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

fn unpack(
    r: &mut ArchiveReader,
    e: &Entry,
    out: &mut File,
    step: &mut dyn FnMut(u64) -> Result<(), BackupError>,
) -> Result<(), BackupError> {
    if e.packing == Packing::Deflate {
        let mut packed = Zeroizing::new(vec![0u8; e.stored as usize]);
        r.read_exact(&mut packed)?;
        let mut raw = Zeroizing::new(Vec::new());
        flate2::read::DeflateDecoder::new(&packed[..])
            .take(e.size + 1)
            .read_to_end(&mut raw)
            .map_err(|_| BackupError::Damaged)?;
        if raw.len() as u64 != e.size {
            return Err(BackupError::Damaged);
        }
        out.write_all(&raw)?;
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

// Each step can be repeated: a part that is already in `aside` was moved out of home, a part that has left `from` was moved in.
fn exchange(home: &Path) -> io::Result<()> {
    let (from, aside) = (&new_dir(home), &old_dir(home));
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
    let Some(mut s) = state(home) else {
        if new_dir(home).exists() && !old_dir(home).exists() {
            remove_tree(&dir(home))?;
        }
        return Ok(());
    };
    match s.phase {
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
                save_state(home, &s)?;
                remove_tree(&new_dir(home))?;
                Log::info("restore: the restored history opened; the earlier one is kept aside");
                return Ok(());
            }
            Log::error("restore: not done; the earlier history comes back");
            s.phase = RestorePhase::Undoing;
            save_state(home, &s)?;
            undo(home, &mut s, RestorePhase::Failed)
        }
        RestorePhase::Undo | RestorePhase::Undoing => {
            s.phase = RestorePhase::Undoing;
            save_state(home, &s)?;
            undo(home, &mut s, RestorePhase::Undo)
        }
        RestorePhase::Restored => {
            if let Err(e) = expire(home) {
                Log::warn_err("restore: the earlier history could not be deleted", &e.to_string());
            }
            Ok(())
        }
        RestorePhase::Failed => Ok(()),
    }
}

fn undo(home: &Path, s: &mut RestoreState, then: RestorePhase) -> io::Result<()> {
    put_back(home)?;
    if then == RestorePhase::Failed {
        s.phase = then;
        s.earlier_kept = false;
        save_state(home, s)?;
        for d in [dropped_dir(home), new_dir(home), old_dir(home)] {
            remove_tree(&d)?;
        }
        return Ok(());
    }
    Log::info("restore: the earlier history is back");
    fs::remove_file(state_file(home))?;
    remove_tree(&dir(home))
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
        Err(e) => {
            Log::error_err("restore: open failed", &e.to_string());
            false
        }
    }
}

pub fn expire(home: &Path) -> io::Result<()> {
    let kept = EARLIER_HISTORY_DAYS * 24 * 60 * 60 * 1000;
    match state(home) {
        Some(s) if s.phase == RestorePhase::Restored && s.restored_ms.is_none_or(|t| Utc::now().timestamp_millis() - t >= kept) => {
            Log::info("restore: the earlier history is deleted, the time to go back is over");
            discard(home)
        }
        _ => Ok(()),
    }
}

pub fn ask_undo(home: &Path) -> Result<(), BackupError> {
    let mut s = state(home)
        .filter(|s| s.phase == RestorePhase::Restored && earlier_kept(home))
        .ok_or(BackupError::Refused("There is no earlier history to go back to."))?;
    s.phase = RestorePhase::Undo;
    Ok(save_state(home, &s)?)
}

// PRIVACY: Delete everything calls this too: neither a prepared restore nor the earlier history may survive it.
pub fn discard(home: &Path) -> io::Result<()> {
    if matches!(state(home), Some(s) if matches!(s.phase, RestorePhase::Swapping | RestorePhase::Undoing)) {
        return Err(io::Error::other("a swap is not finished"));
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
