// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Tamper-evident Recall Gate rules file guard (`keys\recall-gate-guard.json` mirrored in
//! `EncryptedStore` `meta.recall_gate_guard` and `meta.recall_gate_rules`).

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

use br_contracts::{DataPaths, InstallLayout};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::atomic_file;
use crate::crypto::KeyVault;
use crate::log::Log;
use crate::privacy_log;
use crate::settings_guard::{ct_eq, decode_hex_32, hex_lower};
use crate::store::EncryptedStore;
use crate::win32;

pub const GATE_GUARD_KEY_LABEL: &str = "betterrecall-recall-gate";
pub const GATE_GUARD_META_KEY: &str = "recall_gate_guard";
pub const GATE_RULES_META_KEY: &str = "recall_gate_rules";

const GUARD_VERSION: u32 = 1;
const MAX_REJECTED_FILES: usize = 10;
const MAX_REJECTED_BYTES: u64 = 1024 * 1024;
const PRIVACY_RESTORED: &str = "rules file changed outside BetterRecall; restored";
const PRIVACY_SET_ASIDE: &str = "rules file changed outside BetterRecall; set aside";

static LAST_WRITE: Mutex<BTreeMap<PathBuf, [u8; 32]>> = Mutex::new(BTreeMap::new());

#[derive(Debug, Clone, Serialize, Deserialize)]
struct GateGuardFile {
    v: u32,
    seq: u64,
    sha256: String,
    mac: String,
}

enum Candidate {
    Missing,
    Bad,
    Valid(GateGuardFile, String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateStartOutcome {
    Empty,
    Trusted(String),
    Restored {
        text: String,
        rejected: Option<PathBuf>,
    },
    Untrusted {
        rejected: PathBuf,
    },
}

pub struct GateGuard;

impl GateGuard {
    pub fn write(
        home: &Path,
        vault: &KeyVault,
        db: Option<&EncryptedStore>,
        text: &str,
    ) -> io::Result<()> {
        let subkey = vault
            .derive(GATE_GUARD_KEY_LABEL)
            .map_err(|e| io::Error::other(format!("gate guard key derive failed: {e}")))?;
        let bytes = text.as_bytes();
        let digest = sha256_bytes(bytes);
        let sha256_hex = hex_lower(&digest);
        let rules_path = DataPaths::gate_rules_file(home);
        let before = fs::read(&rules_path).ok();

        set_last_write(home, digest);
        if let Err(e) = atomic_file::write(&rules_path, bytes) {
            set_last_write(home, sha256_bytes(before.as_deref().unwrap_or_default()));
            return Err(e);
        }

        let next_seq = max_valid_seq(home, &subkey, db).saturating_add(1);
        let mac = compute_mac(&subkey, next_seq, &sha256_hex);
        let guard = GateGuardFile {
            v: GUARD_VERSION,
            seq: next_seq,
            sha256: sha256_hex,
            mac,
        };
        let body = serde_json::to_string_pretty(&guard)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let file_res = atomic_file::write(&DataPaths::gate_guard_file(home), body.as_bytes());

        let mut in_db = false;
        if let Some(store) = db {
            match store.set_meta(GATE_GUARD_META_KEY, Some(&body)) {
                Ok(()) => in_db = true,
                Err(e) => Log::warn_err("recall-gate-guard meta write failed", &e.to_string()),
            }
            if (in_db || file_res.is_ok())
                && let Err(e) = store.set_meta(GATE_RULES_META_KEY, Some(text))
            {
                Log::warn_err("recall-gate-rules meta write failed", &e.to_string());
            }
        }
        match file_res {
            Err(e) if in_db => {
                Log::warn_err("recall-gate-guard.json write failed, database copy kept", &e.to_string());
                Ok(())
            }
            // PRIVACY: Without a guard for the new text the next start would set the rules aside, so the old file goes back.
            Err(e) => {
                set_last_write(home, sha256_bytes(before.as_deref().unwrap_or_default()));
                let undo = match &before {
                    Some(old) => atomic_file::write(&rules_path, old),
                    None => fs::remove_file(&rules_path),
                };
                if let Err(u) = undo {
                    Log::warn_err("recall-gate rules could not be put back", &u.to_string());
                }
                Err(e)
            }
            Ok(()) => Ok(()),
        }
    }

    // PRIVACY: verify rules.toml against the highest-seq HMAC-signed guard; never load an unverified file.
    pub fn check_at_start(
        home: &Path,
        vault: &KeyVault,
        db: Option<&EncryptedStore>,
    ) -> GateStartOutcome {
        let Ok(subkey) = vault.derive(GATE_GUARD_KEY_LABEL) else {
            return GateStartOutcome::Empty;
        };

        let guard_path = DataPaths::gate_guard_file(home);
        let rules_path = DataPaths::gate_rules_file(home);

        let file_cand = if !guard_path.exists() {
            Candidate::Missing
        } else {
            match fs::read_to_string(&guard_path) {
                Ok(raw) => match verify_guard_json(&raw, &subkey) {
                    Ok(gf) => Candidate::Valid(gf, raw),
                    Err(why) => {
                        Log::warn(&format!("recall-gate-guard.json invalid ({why})"));
                        Candidate::Bad
                    }
                },
                Err(e) => {
                    Log::warn_err("recall-gate-guard.json could not be read", &e.to_string());
                    Candidate::Bad
                }
            }
        };

        let meta_cand = match db {
            None => Candidate::Missing,
            Some(store) => match store.get_meta(GATE_GUARD_META_KEY) {
                Ok(None) => Candidate::Missing,
                Ok(Some(raw)) => match verify_guard_json(&raw, &subkey) {
                    Ok(gf) => Candidate::Valid(gf, raw),
                    Err(why) => {
                        Log::warn(&format!("store meta recall_gate_guard invalid ({why})"));
                        Candidate::Bad
                    }
                },
                Err(e) => {
                    Log::warn_err("store meta recall_gate_guard read failed", &e.to_string());
                    Candidate::Missing
                }
            },
        };

        let meta_rules = db.and_then(|store| match store.get_meta(GATE_RULES_META_KEY) {
            Ok(v) => v,
            Err(e) => {
                Log::warn_err("store meta recall_gate_rules read failed", &e.to_string());
                None
            }
        });

        let auth_pair: Option<(GateGuardFile, Option<String>, Option<String>)> =
            match (file_cand, meta_cand) {
                (Candidate::Valid(f, f_raw), Candidate::Valid(m, m_raw)) => {
                    if f.seq >= m.seq {
                        let promote = (f.seq > m.seq).then_some(f_raw);
                        Some((f, None, promote))
                    } else {
                        Some((m, Some(m_raw), None))
                    }
                }
                (Candidate::Valid(f, f_raw), Candidate::Missing | Candidate::Bad) => {
                    let promote = db.is_some().then_some(f_raw);
                    Some((f, None, promote))
                }
                (Candidate::Missing | Candidate::Bad, Candidate::Valid(m, m_raw)) => {
                    Some((m, Some(m_raw), None))
                }
                (Candidate::Missing | Candidate::Bad, Candidate::Missing | Candidate::Bad) => None,
            };

        let Some((auth, rewrite_file, promote_meta)) = auth_pair else {
            if rules_path.exists()
                && let Ok(rejected) = move_to_rejected(home, &rules_path)
            {
                log_privacy(home, PRIVACY_SET_ASIDE);
                return GateStartOutcome::Untrusted { rejected };
            }
            return GateStartOutcome::Empty;
        };

        if let Some(ref raw) = rewrite_file
            && let Err(e) = atomic_file::write(&guard_path, raw.as_bytes())
        {
            Log::warn_err(
                "recall-gate-guard.json rewrite from meta failed",
                &e.to_string(),
            );
        }
        if let (Some(raw), Some(store)) = (promote_meta, db)
            && let Err(e) = store.set_meta(GATE_GUARD_META_KEY, Some(&raw))
        {
            Log::warn_err("recall-gate-guard meta promote failed", &e.to_string());
        }

        if let Some(expected_hash) = decode_hex_32(&auth.sha256)
            && let Ok(bytes) = fs::read(&rules_path)
            && let Ok(text) = String::from_utf8(bytes)
        {
            let actual_hash = sha256_bytes(text.as_bytes());
            if ct_eq(&expected_hash, &actual_hash) {
                set_last_write(home, actual_hash);
                if let Some(store) = db {
                    let meta_matches = meta_rules.as_ref().is_some_and(|m| {
                        let mh = sha256_bytes(m.as_bytes());
                        ct_eq(&expected_hash, &mh)
                    });
                    if !meta_matches
                        && let Err(e) = store.set_meta(GATE_RULES_META_KEY, Some(&text))
                    {
                        Log::warn_err("recall-gate-rules meta sync failed", &e.to_string());
                    }
                }
                return GateStartOutcome::Trusted(text);
            }
        }

        let rejected = if rules_path.exists() {
            match move_to_rejected(home, &rules_path) {
                Ok(p) => Some(p),
                Err(e) => {
                    Log::warn_err("recall-gate rejected move failed", &e.to_string());
                    None
                }
            }
        } else {
            None
        };

        if let Some(text) = meta_rules {
            let digest = sha256_bytes(text.as_bytes());
            set_last_write(home, digest);
            if let Err(e) = atomic_file::write(&rules_path, text.as_bytes()) {
                Log::warn_err("recall-gate rules restore write failed", &e.to_string());
            }
            log_privacy(home, PRIVACY_RESTORED);
            return GateStartOutcome::Restored { text, rejected };
        }

        if let Some(path) = rejected {
            log_privacy(home, PRIVACY_SET_ASIDE);
            return GateStartOutcome::Untrusted { rejected: path };
        }
        GateStartOutcome::Empty
    }

    pub fn delete_files(home: &Path) {
        set_last_write(home, sha256_bytes(b""));
        let rules = DataPaths::gate_rules_file(home);
        let temps = br_contracts::atomic_file::temps_of(&rules);
        for path in [rules, DataPaths::gate_guard_file(home)].into_iter().chain(temps) {
            if path.exists()
                && let Err(e) = fs::remove_file(&path)
            {
                Log::error_err("recall-gate file delete failed", &e.to_string());
            }
        }
        remove_dir(&DataPaths::gate_rejected_dir(home));
        Self::sweep_leftovers(home);
    }

    // PRIVACY: Edit copies and script files hold rule text (match words, headers, commands) in plain files and outlive a crash.
    pub fn sweep_leftovers(home: &Path) {
        remove_dir(&DataPaths::gate_edit_dir(home));
        remove_dir(&DataPaths::gate_dir(home).join("run"));
    }

    pub fn is_own_write(home: &Path, bytes: &[u8]) -> bool {
        let digest = sha256_bytes(bytes);
        let g = LAST_WRITE.lock().unwrap_or_else(|e| e.into_inner());
        g.get(home).is_some_and(|last| ct_eq(last, &digest))
    }

    pub fn restore_last_good(
        home: &Path,
        vault: &KeyVault,
        db: Option<&EncryptedStore>,
    ) -> io::Result<Option<String>> {
        let Some(store) = db else {
            return Ok(None);
        };
        let Some(text) = store
            .get_meta(GATE_RULES_META_KEY)
            .map_err(|e| io::Error::other(e.to_string()))?
        else {
            let rules_path = DataPaths::gate_rules_file(home);
            if rules_path.exists() {
                move_to_rejected(home, &rules_path)?;
                log_privacy(home, PRIVACY_SET_ASIDE);
            }
            return Ok(None);
        };
        let digest = sha256_bytes(text.as_bytes());
        set_last_write(home, digest);
        atomic_file::write(&DataPaths::gate_rules_file(home), text.as_bytes())?;

        if let Ok(subkey) = vault.derive(GATE_GUARD_KEY_LABEL)
            && let Ok(Some(meta_guard)) = store.get_meta(GATE_GUARD_META_KEY)
            && verify_guard_json(&meta_guard, &subkey).is_ok()
        {
            let _ = atomic_file::write(&DataPaths::gate_guard_file(home), meta_guard.as_bytes());
        }
        log_privacy(home, PRIVACY_RESTORED);
        Ok(Some(text))
    }

    pub fn rejected_files(home: &Path) -> Vec<PathBuf> {
        let dir = DataPaths::gate_rejected_dir(home);
        let Ok(entries) = fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut files: Vec<PathBuf> = entries
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(is_rejected_filename)
            })
            .collect();
        files.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
        files
    }

    // PRIVACY: restrict rejected-file reads to regular files inside gate\rejected with a 1 MiB cap.
    pub fn read_rejected(path: &Path) -> io::Result<String> {
        validate_rejected_path(path)?;
        let meta = fs::symlink_metadata(path)?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "rejected path is not a regular file",
            ));
        }
        if meta.len() > MAX_REJECTED_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "rejected file exceeds 1 MiB",
            ));
        }
        let f = File::open(path)?;
        let mut buf = Vec::new();
        f.take(MAX_REJECTED_BYTES + 1).read_to_end(&mut buf)?;
        if buf.len() as u64 > MAX_REJECTED_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "rejected file exceeds 1 MiB",
            ));
        }
        String::from_utf8(buf).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    pub fn delete_rejected(path: &Path) -> io::Result<()> {
        validate_rejected_path(path)?;
        let meta = fs::symlink_metadata(path)?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "rejected path is not a regular file",
            ));
        }
        fs::remove_file(path)
    }
}

fn remove_dir(dir: &Path) {
    if let Err(e) = fs::remove_dir_all(dir)
        && e.kind() != io::ErrorKind::NotFound
    {
        Log::error_err("recall-gate folder delete failed", &e.to_string());
    }
}

fn set_last_write(home: &Path, digest: [u8; 32]) {
    let mut g = LAST_WRITE.lock().unwrap_or_else(|e| e.into_inner());
    g.insert(home.to_path_buf(), digest);
}

pub const ERR_RULES_CHANGED: &str = "The rules changed since you opened them.";

pub fn rules_hash(text: &str) -> String {
    hex_lower(&sha256_bytes(text.as_bytes()))
}

fn sha256_bytes(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

fn compute_mac(subkey: &[u8], seq: u64, sha256_hex: &str) -> String {
    let payload = format!("{seq}:{sha256_hex}");
    hex_lower(&win32::hmac_sha256(subkey, payload.as_bytes()))
}

fn max_valid_seq(home: &Path, subkey: &[u8], db: Option<&EncryptedStore>) -> u64 {
    let mut max_seq = 0u64;
    let path = DataPaths::gate_guard_file(home);
    if let Ok(raw) = fs::read_to_string(&path)
        && let Ok(gf) = verify_guard_json(&raw, subkey)
    {
        max_seq = max_seq.max(gf.seq);
    }
    if let Some(store) = db
        && let Ok(Some(raw)) = store.get_meta(GATE_GUARD_META_KEY)
        && let Ok(gf) = verify_guard_json(&raw, subkey)
    {
        max_seq = max_seq.max(gf.seq);
    }
    max_seq
}

// PRIVACY: verify HMAC-SHA256 in constant time over seq:sha256 so forged or rolled-back guards are rejected.
fn verify_guard_json(raw: &str, subkey: &[u8]) -> Result<GateGuardFile, &'static str> {
    let stripped = raw.strip_prefix('\u{FEFF}').unwrap_or(raw);
    let gf: GateGuardFile = serde_json::from_str(stripped).map_err(|_| "invalid JSON")?;
    if gf.v != GUARD_VERSION {
        return Err("unsupported version");
    }
    if gf.seq == 0 {
        return Err("invalid seq");
    }
    if decode_hex_32(&gf.sha256).is_none() {
        return Err("malformed sha256");
    }
    let payload = format!("{}:{}", gf.seq, gf.sha256);
    let expected = win32::hmac_sha256(subkey, payload.as_bytes());
    let Some(given) = decode_hex_32(&gf.mac) else {
        return Err("malformed mac");
    };
    if !ct_eq(&expected, &given) {
        return Err("bad mac");
    }
    Ok(gf)
}

fn move_to_rejected(home: &Path, src: &Path) -> io::Result<PathBuf> {
    let dir = DataPaths::gate_rejected_dir(home);
    fs::create_dir_all(&dir)?;
    let stamp = Utc::now().format("%Y%m%d-%H%M%S");
    let mut dest = dir.join(format!("rules-{stamp}.toml"));
    let mut suffix = 1u32;
    while dest.exists() {
        dest = dir.join(format!("rules-{stamp}-{suffix}.toml"));
        suffix += 1;
    }
    if fs::rename(src, &dest).is_err() {
        fs::copy(src, &dest)?;
        let _ = fs::remove_file(src);
    }
    prune_rejected(home);
    Ok(dest)
}

fn prune_rejected(home: &Path) {
    let files = GateGuard::rejected_files(home);
    for old in files.iter().skip(MAX_REJECTED_FILES) {
        let _ = fs::remove_file(old);
    }
}

fn is_rejected_filename(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("rules-")
        && lower.ends_with(".toml")
        && !name.contains(['\\', '/', ':'])
}

fn is_inside_gate_rejected(path: &Path) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };
    let Some(grand) = parent.parent() else {
        return false;
    };
    let parent_ok = parent
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("rejected"));
    let grand_ok = grand
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("gate"));
    parent_ok && grand_ok
}

fn validate_rejected_path(path: &Path) -> io::Result<()> {
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "rejected path contains parent traversal",
        ));
    }
    let name_ok = path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(is_rejected_filename);
    if !name_ok || !is_inside_gate_rejected(path) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path is not inside gate\\rejected",
        ));
    }
    let real = InstallLayout::real_path(path);
    if !is_inside_gate_rejected(&real) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "resolved path escapes gate\\rejected",
        ));
    }
    Ok(())
}

fn log_privacy(home: &Path, event: &str) {
    if let Err(e) = privacy_log::append(home, Utc::now(), event, &[]) {
        Log::warn_err("privacy.log append failed", &e.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use br_contracts::Settings;

    fn temp_home(tag: &str) -> PathBuf {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::var_os("BR_TEST_TMP")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(format!("br_gate_guard_test_{tag}_{}_{n}", std::process::id()));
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
    fn delete_files_leaves_nothing_to_flag_at_start() {
        let _why = br_testwhy::why!("S18-3-01: purge all kept rules.toml and its guard, so the next start (new key, new store) set the rules aside as changed outside BetterRecall; purge all now deletes both");
        let home = temp_home("purge");
        let kv = vault_with_key(&home);
        let db = open_store(&home, &kv);
        GateGuard::write(&home, &kv, Some(&db), "[[rule]]\n").unwrap();
        assert!(DataPaths::gate_rules_file(&home).exists());
        GateGuard::delete_files(&home);
        assert!(!DataPaths::gate_rules_file(&home).exists());
        assert!(!DataPaths::gate_guard_file(&home).exists());
        let other = temp_home("other");
        GateGuard::write(&other, &kv, None, "[[rule]]\n").unwrap();
        assert!(GateGuard::is_own_write(&home, b""), "the last write counts per data folder");
        drop(db);
        let fresh = temp_home("purge_fresh_store");
        let db2 = open_store(&fresh, &kv);
        assert_eq!(
            GateGuard::check_at_start(&home, &kv, Some(&db2)),
            GateStartOutcome::Empty
        );
        assert!(GateGuard::rejected_files(&home).is_empty());
        drop(db2);
        for d in [&home, &fresh, &other] {
            let _ = fs::remove_dir_all(d);
        }
    }

    #[test]
    fn purge_and_start_remove_plain_copies_of_rules() {
        let _why = br_testwhy::why!("s20 F10: Delete everything left rule text in gate\\rejected, and a crash left copies in gate\\edit and gate\\run for good; both are swept");
        let home = temp_home("leftovers");
        let left = [
            DataPaths::gate_rejected_dir(&home).join("rules-20261222-101112.toml"),
            DataPaths::gate_edit_dir(&home).join("rules-abc.toml"),
            DataPaths::gate_dir(&home).join("run").join("cmd-1-2.ps1"),
        ];
        let write_all = || {
            for f in &left {
                fs::create_dir_all(f.parent().unwrap()).unwrap();
                fs::write(f, "[[rule]]\n").unwrap();
            }
        };
        write_all();
        GateGuard::sweep_leftovers(&home);
        assert!(left[0].exists() && !left[1].exists() && !left[2].exists());
        write_all();
        GateGuard::delete_files(&home);
        assert!(left.iter().all(|f| !f.exists()));
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn delete_everything_removes_the_temp_copy_of_the_rules() {
        let _why = br_testwhy::why!("s22 D1: a crash while the rules were saved left rules.toml.tmp (0.7) or rules.toml.<pid>-<n>.tmp with the rule text, and Delete everything kept it; delete_files removes both");
        let home = temp_home("temp_copy");
        let gate = DataPaths::gate_dir(&home);
        fs::create_dir_all(&gate).unwrap();
        for name in ["rules.toml", "rules.toml.tmp", "rules.toml.77-1.tmp", "other.txt"] {
            fs::write(gate.join(name), "[[rule]]\n").unwrap();
        }
        GateGuard::delete_files(&home);
        let left: Vec<_> = fs::read_dir(&gate).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(left, ["other.txt"]);
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn saved_rules_survive_a_locked_guard_file() {
        let _why = br_testwhy::why!("s20 F2: with recall-gate-guard.json held by another program the new rules were on disk without a guard and the next start set them aside; the database copy is written anyway, and without one the old rules go back");
        use std::os::windows::fs::OpenOptionsExt;
        let home = temp_home("locked_guard");
        let kv = vault_with_key(&home);
        let db = open_store(&home, &kv);
        GateGuard::write(&home, &kv, Some(&db), "# one\n").unwrap();

        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(DataPaths::gate_guard_file(&home))
            .unwrap();
        assert!(GateGuard::write(&home, &kv, None, "# refused\n").is_err());
        assert_eq!(fs::read_to_string(DataPaths::gate_rules_file(&home)).unwrap(), "# one\n");
        GateGuard::write(&home, &kv, Some(&db), "# two\n").unwrap();
        drop(held);

        assert_eq!(
            GateGuard::check_at_start(&home, &kv, Some(&db)),
            GateStartOutcome::Trusted("# two\n".to_string())
        );
        drop(db);
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn restore_without_saved_rules_sets_the_file_aside() {
        let _why = br_testwhy::why!("S18-2-10: with no rules ever saved, restore_last_good returned Ok(None) and left a planted rules.toml in place; it now moves the file to gate\\rejected");
        let home = temp_home("restore_none");
        let kv = vault_with_key(&home);
        let db = open_store(&home, &kv);
        let rules = DataPaths::gate_rules_file(&home);
        fs::create_dir_all(rules.parent().unwrap()).unwrap();
        fs::write(&rules, "[[rule]]\n").unwrap();
        assert_eq!(GateGuard::restore_last_good(&home, &kv, Some(&db)).unwrap(), None);
        assert!(!rules.exists());
        assert_eq!(GateGuard::rejected_files(&home).len(), 1);
        drop(db);
        let _ = fs::remove_dir_all(&home);
    }
}
