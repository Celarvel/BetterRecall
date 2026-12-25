// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Damaged keyframe month files: the proof that a file is damaged, moving it aside, and its later removal.

use std::collections::{BTreeSet, HashSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use chrono::Utc;
use sha2::{Digest, Sha512};
use zeroize::Zeroizing;

use crate::log::Log;
use crate::sqlite::Value;
use crate::store::schema_guard::is_month;
use crate::store::StoreError;
use crate::store::encrypted_store::{EncryptedStore, WriteState, db_trio, in_list, wal_path};

const PAGE: usize = 4096;
const MAC: usize = 64;
const SALT: usize = 16;
const PAGES_CHECKED: usize = 64;
const LEFT_KEY: &str = "set_aside_left";
const DAMAGED: &str = ".damaged-";
const UNREADABLE: &str = ".unreadable-";

fn hmac_sha512(key: &[u8], parts: &[&[u8]]) -> Zeroizing<[u8; 64]> {
    let mut block = Zeroizing::new([0u8; 128]);
    block[..key.len()].copy_from_slice(key);
    let pad = |x: u8| Zeroizing::new(block.map(|b| b ^ x));
    let mut inner = Sha512::new();
    inner.update(*pad(0x36));
    for p in parts {
        inner.update(p);
    }
    let mut outer = Sha512::new();
    outer.update(*pad(0x5c));
    outer.update(inner.finalize());
    let mut out = Zeroizing::new([0u8; 64]);
    out.copy_from_slice(&outer.finalize());
    out
}

fn first_pages(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut data = Vec::new();
    File::open(path)?.take((PAGE * PAGES_CHECKED) as u64).read_to_end(&mut data)?;
    Ok(data)
}

fn blank_salt(data: &[u8]) -> bool {
    data[..SALT].iter().all(|b| *b == data[0])
}

// PRIVACY: a wrong key and a damaged first page give the same SQLite error. Only a page that this key signed, or a salt that no random source makes, proves that the file is ours and damaged; anything else stays where it is.
pub(crate) fn proves_damage(path: &Path, key: &[u8]) -> bool {
    let Ok(data) = first_pages(path) else {
        return false;
    };
    if data.len() < PAGE {
        return !data.is_empty();
    }
    blank_salt(&data) || signed_by(&data, key)
}

// PRIVACY: reads the file only. SQLite would throw away the write-ahead log of a store that it opens with a wrong key. None means it cannot be told: there is no store, or nothing is left of it. A store that cannot be read now is an error.
pub(crate) fn key_fits(db: &Path, key: &[u8]) -> std::io::Result<Option<bool>> {
    let data = match first_pages(db) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        r => r?,
    };
    if data.len() < PAGE {
        return Ok(None);
    }
    if signed_by(&data, key) {
        return Ok(Some(true));
    }
    Ok((!blank_salt(&data)).then_some(false))
}

fn signed_by(data: &[u8], key: &[u8]) -> bool {
    if key.len() > 128 {
        return false;
    }
    let salt = &data[..SALT];
    let mac_salt: Vec<u8> = salt.iter().map(|b| b ^ 0x3a).collect();
    let first = hmac_sha512(key, &[&mac_salt, &1u32.to_be_bytes()]);
    let second = hmac_sha512(key, &[&*first]);
    let mac_key: Zeroizing<Vec<u8>> =
        Zeroizing::new(first.iter().zip(second.iter()).take(32).map(|(a, b)| a ^ b).collect());
    data.as_chunks::<PAGE>().0.iter().zip(1u32..).any(|(page, number)| {
        let from = if number == 1 { SALT } else { 0 };
        let (body, mac) = page.split_at(PAGE - MAC);
        hmac_sha512(&mac_key, &[&body[from..], &number.to_le_bytes()])[..] == *mac
    })
}

struct SetAside {
    month: String,
    last: i64,
    at_ms: i64,
    path: PathBuf,
}

pub(crate) fn is_unreadable(path: &Path) -> bool {
    path.file_name().is_some_and(|n| n.to_string_lossy().contains(UNREADABLE))
}

impl EncryptedStore {
    pub(crate) fn month_is_damaged(&self, path: &Path, e: &StoreError) -> bool {
        e.is_corrupt()
            || (e.is_not_a_db() && (self.key_fn)().is_ok_and(|key| proves_damage(path, &key)))
    }

    // PRIVACY: "not a database" with a first page that our key signed comes from a write-ahead log that belongs to another file, for example after a month file was copied back from a backup. The images are fine.
    fn first_page_is_good(&self, path: &Path) -> bool {
        (self.key_fn)().is_ok_and(|key| {
            first_pages(path).is_ok_and(|d| d.len() >= PAGE && signed_by(&d[..PAGE], &key))
        })
    }

    // PRIVACY: a file that this key does not open, also when only its random start is damaged, is never deleted by a purge of single captures. It keeps its images under another name, so that new captures go on.
    fn month_is_unreadable(&self, path: &Path, e: &StoreError) -> bool {
        e.is_not_a_db() && (self.key_fn)().is_ok_and(|key| matches!(key_fits(path, &key), Ok(Some(false))))
    }

    // PRIVACY: only the write-ahead log of the other file goes. True means that the month file is worth another try.
    fn set_foreign_log_aside(&self, st: &WriteState, month: &str, e: &StoreError) -> bool {
        let path = self.kf_path(month);
        if !e.is_not_a_db() || !wal_path(&path).exists() || !self.first_page_is_good(&path) {
            return false;
        }
        // PRIVACY: the log can hold the newest images of the month, so it is named like a damaged file and goes with the captures it may hold.
        let last = match Self::last_rid_of(st, month) {
            Ok(last) => last,
            Err(e) => {
                Log::warn_err("log of another keyframe file could not be set aside", &e.to_string());
                return false;
            }
        };
        let name = format!("{month}{DAMAGED}{last}-{}.db", Utc::now().timestamp_millis());
        let from = db_trio(&path);
        let to = db_trio(&self.kf_dir.join(&name));
        for (a, b) in from.iter().zip(&to).filter(|(a, _)| **a != path && a.exists()) {
            if let Err(e) = fs::rename(a, b) {
                Log::warn_err("log of another keyframe file could not be set aside", &e.to_string());
                return false;
            }
        }
        Log::warn(&format!("the log next to the keyframes of {month} belongs to another file; it is kept as {name}-wal"));
        true
    }

    pub(crate) fn make_month_usable(&self, st: &mut WriteState, month: &str, e: &StoreError, create: bool) -> bool {
        let path = self.kf_path(month);
        if self.set_foreign_log_aside(st, month, e) {
            return true;
        }
        if !create || (e.is_not_a_db() && wal_path(&path).exists() && self.first_page_is_good(&path)) {
            return false;
        }
        if self.month_is_damaged(&path, e) {
            return self.set_month_aside(st, month).is_ok();
        }
        self.month_is_unreadable(&path, e) && self.set_month_aside_as(st, month, UNREADABLE).is_ok()
    }

    pub(crate) fn set_month_aside(&self, st: &mut WriteState, month: &str) -> Result<(), StoreError> {
        self.set_month_aside_as(st, month, DAMAGED)
    }

    fn last_rid_of(st: &WriteState, month: &str) -> Result<i64, StoreError> {
        let last = st.w()?.query_scalar_i64(
            "SELECT max(rid) FROM captures WHERE kf_month=$m AND rid<>$new",
            &[("$m", Value::Text(month)), ("$new", Value::Int64(st.adding.unwrap_or(-1)))],
        )?;
        Ok(last.unwrap_or(0))
    }

    fn set_month_aside_as(&self, st: &mut WriteState, month: &str, mark: &str) -> Result<(), StoreError> {
        self.end_snapshot();
        st.kf.remove(month);
        if st.rebuild.as_ref().is_some_and(|r| r.month == month) {
            Self::abort_rebuild_locked(st, Some("the month file is damaged"));
        }
        let last = Self::last_rid_of(st, month)?;
        let name = format!("{month}{mark}{last}-{}.db", Utc::now().timestamp_millis());
        let from = db_trio(&self.kf_path(month));
        let to = db_trio(&self.kf_dir.join(&name));
        // PRIVACY: the main file goes last, so a new month file never finds the write-ahead log of the damaged one.
        let mut moved = Vec::new();
        for (a, b) in from.iter().zip(&to).rev() {
            if !a.exists() {
                continue;
            }
            if let Err(e) = fs::rename(a, b) {
                for (a, b) in moved {
                    let _ = fs::rename(b, a);
                }
                Log::warn_err("damaged keyframe file could not be set aside", &e.to_string());
                return Err(e.into());
            }
            moved.push((a, b));
        }
        st.unreadable_months.remove(month);
        Log::error(&format!(
            "keyframes of {month} cannot be read; the file is kept as {name}, new captures go into a new file, older ones of that month have no image"
        ));
        self.months_set_aside.lock().unwrap_or_else(|e| e.into_inner()).push(month.to_string());
        Ok(())
    }

    pub fn take_months_set_aside(&self) -> Vec<String> {
        std::mem::take(&mut *self.months_set_aside.lock().unwrap_or_else(|e| e.into_inner()))
    }

    // PRIVACY: a purge deletes the rows, but not the images of a month file that is damaged. Set aside before that, the file goes with them; later nothing would say that it holds purged images.
    pub(crate) fn set_damaged_months_aside(
        &self,
        st: &mut WriteState,
        rids: &[i64],
        stuck: &HashSet<String>,
    ) -> Result<(), StoreError> {
        let mut months = BTreeSet::new();
        for chunk in rids.chunks(500) {
            let mut stmt = st.w()?.prepare(&format!(
                "SELECT DISTINCT kf_month FROM captures WHERE rid IN ({}) AND kf_month IS NOT NULL",
                in_list(chunk)
            ))?;
            while stmt.step()? {
                months.insert(stmt.get_string(0)?);
            }
        }
        for m in months.into_iter().filter(|m| !stuck.contains(m)) {
            // PRIVACY: only a file that cannot be opened. After an error of a single statement other images may still be readable.
            if let Some(e) = self.kf_conn(st, &m, false).err() {
                self.set_damaged_month_aside(st, &m, &e);
            }
        }
        Ok(())
    }

    pub(crate) fn set_damaged_month_aside(&self, st: &mut WriteState, month: &str, e: &StoreError) -> bool {
        let path = self.kf_path(month);
        self.month_is_damaged(&path, e)
            && !(e.is_not_a_db() && self.first_page_is_good(&path))
            && self.set_month_aside(st, month).is_ok()
    }

    pub(crate) fn set_aside_bytes(&self) -> i64 {
        self.files_set_aside()
            .iter()
            .map(|f| Self::file_size(&f.path) + Self::file_size(&wal_path(&f.path)))
            .sum()
    }

    fn files_set_aside(&self) -> Vec<SetAside> {
        let Ok(entries) = fs::read_dir(&self.kf_dir) else {
            return Vec::new();
        };
        let mut out: Vec<SetAside> = entries
            .flatten()
            .filter_map(|e| {
                let file = e.file_name().into_string().ok()?;
                let name = file.strip_suffix("-wal").or(file.strip_suffix("-shm")).unwrap_or(&file);
                let (month, last, at_ms) = set_aside_name(name)?;
                Some(SetAside {
                    month,
                    last,
                    at_ms,
                    path: self.kf_dir.join(name),
                })
            })
            .collect();
        out.sort_by(|a, b| a.path.cmp(&b.path));
        out.dedup_by(|a, b| a.path == b.path);
        out
    }

    // PRIVACY: single images cannot be deleted from a damaged file, so a purge that covers one of its captures takes the whole file.
    pub(crate) fn set_aside_with(
        &self,
        st: &WriteState,
        rids: &[i64],
    ) -> Result<Vec<PathBuf>, StoreError> {
        let mut out = Vec::new();
        for SetAside { month, last, path, .. } in self.files_set_aside() {
            for chunk in rids.chunks(500) {
                let hit = st.w()?.query_scalar_i64(
                    &format!(
                        "SELECT 1 FROM captures WHERE rid IN ({}) AND rid<=$last AND +kf_month=$m LIMIT 1",
                        in_list(chunk)
                    ),
                    &[("$last", Value::Int64(last)), ("$m", Value::Text(&month))],
                )?;
                if hit.is_some() {
                    out.push(path);
                    break;
                }
            }
        }
        Ok(out)
    }

    pub(crate) fn delete_set_aside_since(
        &self,
        first: &str,
        last: &str,
        from_ms: i64,
        to_ms: i64,
    ) -> Result<(), StoreError> {
        let st = self.wl.lock();
        self.purge_set_aside_locked(&st, &[])?;
        for f in self.files_set_aside() {
            if !(first..=last).contains(&f.month.as_str()) {
                continue;
            }
            // PRIVACY: the purge itself deleted a damaged file that was there already, but it had to leave an unreadable one. Only one set aside before the window began cannot hold images of it.
            if is_unreadable(&f.path) {
                if f.at_ms >= from_ms {
                    return Err(StoreError::ImagesUnreadable);
                }
            } else if f.at_ms > to_ms {
                delete_set_aside(&f.path)?;
            }
        }
        Ok(())
    }

    // PRIVACY: a file that a purge could not delete is written down, also for the next start. Until it is gone every retry reports it. An unreadable file stays while other captures may have their images in it.
    pub(crate) fn purge_set_aside_locked(
        &self,
        st: &WriteState,
        paths: &[PathBuf],
    ) -> Result<(), StoreError> {
        let w = st.w()?;
        let mut names: Vec<String> = w
            .query_scalar_string("SELECT v FROM meta WHERE k=$k", &[("$k", Value::Text(LEFT_KEY))])?
            .and_then(|j| serde_json::from_str(&j).ok())
            .unwrap_or_default();
        // PRIVACY: a name from the store is deleted as a file, so only the names that this app gives are accepted, never a path.
        names.retain(|n| set_aside_name(n).is_some());
        let known = names.len();
        let mut kept = Vec::new();
        if paths.iter().any(|p| is_unreadable(p)) {
            for f in self.files_set_aside() {
                if is_unreadable(&f.path) && paths.contains(&f.path) && Self::has_rows(st, &f)? {
                    kept.push(f.path);
                }
            }
        }
        names.extend(
            paths
                .iter()
                .filter(|p| !kept.contains(*p))
                .filter_map(|p| Some(p.file_name()?.to_string_lossy().into_owned()))
                .filter(|n| !names.contains(n))
                .collect::<Vec<_>>(),
        );
        let unreadable = (!kept.is_empty()).then_some(StoreError::ImagesUnreadable);
        if names.is_empty() {
            return unreadable.map_or(Ok(()), Err);
        }
        let mut failed = None;
        names.retain(|n| match delete_set_aside(&self.kf_dir.join(n)) {
            Ok(()) => false,
            Err(e) => {
                Log::warn_err("damaged keyframe file not deleted, tried again later", &e.to_string());
                failed.get_or_insert(e);
                true
            }
        });
        if known > 0 || !names.is_empty() {
            w.execute(
                "INSERT INTO meta(k, v) VALUES($k, $v) ON CONFLICT(k) DO UPDATE SET v=excluded.v",
                &[("$k", Value::Text(LEFT_KEY)), ("$v", Value::Text(&serde_json::to_string(&names)?))],
            )?;
        }
        failed.map(StoreError::from).or(unreadable).map_or(Ok(()), Err)
    }

    pub(crate) fn drop_finished_set_aside(&self, st: &WriteState) -> Result<(), StoreError> {
        let left = self.purge_set_aside_locked(st, &[]);
        self.drop_set_aside_without_rows(st).and(left)
    }

    // PRIVACY: called in the same write lock that deletes rows. SQLite gives the highest rid again after its row is gone, and a new capture with such a rid would keep the file.
    pub(crate) fn drop_set_aside_without_rows(&self, st: &WriteState) -> Result<(), StoreError> {
        let mut failed = None;
        for f in self.files_set_aside() {
            if !Self::has_rows(st, &f)?
                && let Err(e) = delete_set_aside(&f.path)
            {
                failed.get_or_insert(e);
            }
        }
        failed.map_or(Ok(()), |e| Err(e.into()))
    }

    fn has_rows(st: &WriteState, f: &SetAside) -> Result<bool, StoreError> {
        let row = st.w()?.query_scalar_i64(
            "SELECT 1 FROM captures WHERE kf_month=$m AND rid<=$last LIMIT 1",
            &[("$m", Value::Text(&f.month)), ("$last", Value::Int64(f.last))],
        )?;
        Ok(row.is_some())
    }
}

fn set_aside_name(name: &str) -> Option<(String, i64, i64)> {
    let month = name.strip_suffix(".db")?;
    let (month, rest) = month.split_once(DAMAGED).or_else(|| month.split_once(UNREADABLE))?;
    let (last, at_ms) = rest.split_once('-')?;
    is_month(month).then_some((month.to_string(), last.parse().ok()?, at_ms.parse().ok()?))
}

fn delete_set_aside(path: &Path) -> std::io::Result<()> {
    for p in db_trio(path).iter().rev().filter(|p| p.exists()) {
        fs::remove_file(p)?;
    }
    Log::info("damaged keyframe file deleted with its captures");
    Ok(())
}
