// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Damaged keyframe month files: the proof that a file is damaged, moving it aside, and its later removal.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use chrono::Utc;
use sha2::{Digest, Sha512};
use zeroize::Zeroizing;

use crate::log::Log;
use crate::sqlite::Value;
use crate::store::StoreError;
use crate::store::encrypted_store::{EncryptedStore, WriteState, db_trio, in_list};

const PAGE: usize = 4096;
const MAC: usize = 64;
const SALT: usize = 16;
const PAGES_CHECKED: usize = 64;
const LEFT_KEY: &str = "set_aside_left";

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

    pub(crate) fn set_month_aside(&self, st: &mut WriteState, month: &str) -> Result<(), StoreError> {
        st.kf.remove(month);
        if st.rebuild.as_ref().is_some_and(|r| r.month == month) {
            Self::abort_rebuild_locked(st, Some("the month file is damaged"));
        }
        let last = st
            .w()?
            .query_scalar_i64(
                "SELECT max(rid) FROM captures WHERE kf_month=$m AND rid<>$new",
                &[("$m", Value::Text(month)), ("$new", Value::Int64(st.adding.unwrap_or(-1)))],
            )?
            .unwrap_or(0);
        let name = format!("{month}.damaged-{last}-{}.db", Utc::now().timestamp_millis());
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
            "keyframes of {month} are damaged; the file is kept as {name}, new captures go into a new file, older ones of that month have no image"
        ));
        Ok(())
    }

    // PRIVACY: a purge deletes the rows, but not the images of a month file that is damaged. Set aside before that, the file goes with them; later nothing would say that it holds purged images.
    pub(crate) fn set_damaged_months_aside(
        &self,
        st: &mut WriteState,
        rids: &[i64],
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
        for m in months {
            // PRIVACY: only a file that cannot be opened. After an error of a single statement other images may still be readable.
            if let Some(e) = self.kf_conn(st, &m, false).err()
                && self.month_is_damaged(&self.kf_path(&m), &e)
                && !(e.is_not_a_db() && self.first_page_is_good(&self.kf_path(&m)))
            {
                let _ = self.set_month_aside(st, &m);
            }
        }
        Ok(())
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
                let (month, rest) = name.strip_suffix(".db")?.split_once(".damaged-")?;
                let (last, at_ms) = rest.split_once('-')?;
                Some(SetAside {
                    month: month.to_string(),
                    last: last.parse().ok()?,
                    at_ms: at_ms.parse().ok()?,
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
        since_ms: i64,
    ) -> Result<(), StoreError> {
        let st = self.wl.lock();
        self.purge_set_aside_locked(&st, &[])?;
        for f in self.files_set_aside() {
            if (first..=last).contains(&f.month.as_str()) && f.at_ms > since_ms {
                delete_set_aside(&f.path)?;
            }
        }
        Ok(())
    }

    // PRIVACY: a file that a purge could not delete is written down, also for the next start. Until it is gone every retry reports it.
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
        let known = names.len();
        names.extend(
            paths
                .iter()
                .filter_map(|p| Some(p.file_name()?.to_string_lossy().into_owned()))
                .filter(|n| !names.contains(n))
                .collect::<Vec<_>>(),
        );
        if names.is_empty() {
            return Ok(());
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
        failed.map_or(Ok(()), |e| Err(e.into()))
    }

    pub(crate) fn drop_finished_set_aside(&self, st: &WriteState) -> Result<(), StoreError> {
        let left = self.purge_set_aside_locked(st, &[]);
        for SetAside { month, path, .. } in self.files_set_aside() {
            let row = st.w()?.query_scalar_i64(
                "SELECT 1 FROM captures WHERE kf_month=$m LIMIT 1",
                &[("$m", Value::Text(&month))],
            )?;
            if row.is_none() {
                delete_set_aside(&path)?;
            }
        }
        left
    }
}

fn delete_set_aside(path: &Path) -> std::io::Result<()> {
    for p in db_trio(path).iter().rev().filter(|p| p.exists()) {
        fs::remove_file(p)?;
    }
    Log::info("damaged keyframe file deleted with its captures");
    Ok(())
}
