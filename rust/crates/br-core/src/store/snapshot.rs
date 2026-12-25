// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! A consistent view of the store and its image files for a backup, while capture goes on.

use std::fs::{self, File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use br_contracts::DataPaths;
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_SEQUENTIAL_SCAN, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
};

use crate::log::Log;
use crate::sqlite::Connection;
use crate::store::StoreError;
use crate::store::encrypted_store::{EncryptedStore, wal_path};

const STOP_WAIT: Duration = Duration::from_secs(10);
const HOLDS_CLEANUP: Duration = Duration::from_secs(2 * 60 * 60);

#[derive(Default)]
pub(crate) struct SnapshotGate {
    since: Mutex<Option<Instant>>,
    ended: Condvar,
    stop: AtomicBool,
}

pub struct PinnedFile {
    pub name: String,
    pub file: File,
    pub len: u64,
}

pub struct StoreSnapshot {
    pub files: Vec<PinnedFile>,
    pub months_left_out: Vec<String>,
    pub captures: i64,
    pub oldest_ms: Option<i64>,
    pub newest_ms: Option<i64>,
    pub schema: i32,
    pins: Vec<Connection>,
    gate: Arc<SnapshotGate>,
}

impl StoreSnapshot {
    pub fn stop_flag(&self) -> impl Fn() -> bool + use<> {
        let gate = self.gate.clone();
        move || gate.stop.load(Ordering::Acquire)
    }
}

impl Drop for StoreSnapshot {
    fn drop(&mut self) {
        self.files.clear();
        // LOCK: the log has grown while the files were held. It is written back here, on the backup thread, so that the next capture does not have to do it with the write lock held.
        for c in self.pins.drain(..) {
            let _ = c.exec_batch("COMMIT");
            if !self.gate.stop.load(Ordering::Acquire) {
                let _ = c.exec_batch("PRAGMA wal_checkpoint(PASSIVE)");
            }
        }
        *self.gate.since.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.gate.ended.notify_all();
    }
}

pub(crate) fn open_shared(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .read(true)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).0)
        .custom_flags(FILE_FLAG_SEQUENTIAL_SCAN.0)
        .open(path)
}

impl EncryptedStore {
    // LOCK: with the write lock held the log is emptied into the file, then a read transaction starts on that empty log. SQLite keeps every checkpoint out of the file while such a reader lives, so the file stays as it is and new captures go to the log.
    fn pin(&self, name: &str, path: &Path) -> Result<(PinnedFile, Connection), StoreError> {
        let conn = self.open_encrypted(path, false)?;
        if conn.query_scalar_i64("PRAGMA wal_checkpoint(TRUNCATE)", &[])? != Some(0) {
            return Err(StoreError::BackupBusy);
        }
        conn.exec_batch("BEGIN")?;
        conn.query_scalar_i64("SELECT count(*) FROM sqlite_master", &[])?;
        if fs::metadata(wal_path(path)).is_ok_and(|m| m.len() > 0) {
            return Err(StoreError::BackupBusy);
        }
        let file = open_shared(path)?;
        let len = file.metadata()?.len();
        Ok((PinnedFile { name: name.to_string(), file, len }, conn))
    }

    pub fn snapshot(&self) -> Result<StoreSnapshot, StoreError> {
        let _purge = self.purge_gate.try_lock().map_err(|_| StoreError::BackupBusy)?;
        let gate = self.snapshot_gate.clone();
        if self.snapshot_running() {
            return Err(StoreError::BackupBusy);
        }
        let took = Instant::now();
        let st = self.enter_write_priority();
        st.check_open()?;
        // LOCK: marked only once wl is held, so a thread that has wl and ends a backup never waits for this one.
        gate.stop.store(false, Ordering::Release);
        *gate.since.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        let mut snap = StoreSnapshot {
            files: Vec::new(),
            months_left_out: Vec::new(),
            captures: 0,
            oldest_ms: None,
            newest_ms: None,
            schema: 0,
            pins: Vec::new(),
            gate,
        };
        let (file, main) = self.pin("store.db", &DataPaths::store_db(&self.home))?;
        snap.captures = main.query_scalar_i64("SELECT count(*) FROM captures", &[])?.unwrap_or(0);
        snap.oldest_ms = main.query_scalar_i64("SELECT min(ts) FROM captures", &[])?;
        snap.newest_ms = main.query_scalar_i64("SELECT max(ts) FROM captures", &[])?;
        snap.schema = main
            .query_scalar_string("SELECT v FROM meta WHERE k='schema'", &[])?
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        snap.files.push(file);
        snap.pins.push(main);
        for month in self.kf_months() {
            match self.pin(&format!("keyframes/{month}.db"), &self.kf_path(&month)) {
                Ok((file, conn)) => {
                    snap.files.push(file);
                    snap.pins.push(conn);
                }
                Err(e) if e.is_corrupt() || e.is_not_a_db() => {
                    Log::warn_err(&format!("backup: the images of {month} cannot be read and are left out"), &e.to_string());
                    snap.months_left_out.push(month);
                }
                Err(e) => return Err(e),
            }
        }
        drop(st);
        Log::info(&format!("backup: {} files held in {} ms", snap.files.len(), took.elapsed().as_millis()));
        Ok(snap)
    }

    // PRIVACY: only what the store itself needs stays; signed settings, rules, their variables and the backup key come from a file from outside.
    pub(crate) fn forget_outside_state(&self) -> Result<(), StoreError> {
        let st = self.wl.lock();
        let w = st.w()?;
        w.exec_batch(
            "DELETE FROM meta WHERE k NOT IN ('schema', 'space', 'fts_split', 'fts_secure_delete', 'replay_ocr_rev', 'vecidx',
             'chat_cite_sweep', 'kf_clean', 'shorten_to', 'set_aside_left', 'thin_done', 'retention_clock')",
        )?;
        Ok(())
    }

    pub(crate) fn check_restored(&self, captures: i64) -> Result<(), StoreError> {
        let st = self.wl.lock();
        let w = st.w()?;
        let sound = w.query_scalar_string("PRAGMA quick_check(1)", &[])?.is_some_and(|r| r == "ok");
        let rows = w.query_scalar_i64("SELECT count(*) FROM captures", &[])?.unwrap_or(0);
        if !sound || (captures > 0 && rows == 0) {
            return Err(StoreError::InvalidArgument("the restored store is not sound".to_string()));
        }
        Ok(())
    }

    // PRIVACY: a delete by the user must not end up in a backup that is still being written, and its rows must leave the files at once, so the backup ends first.
    pub fn end_snapshot(&self) {
        let gate = &self.snapshot_gate;
        let mut since = gate.since.lock().unwrap_or_else(|e| e.into_inner());
        if since.is_none() {
            return;
        }
        gate.stop.store(true, Ordering::Release);
        let deadline = Instant::now() + STOP_WAIT;
        while since.is_some() {
            let now = Instant::now();
            if now >= deadline {
                Log::warn("backup: did not stop in time");
                return;
            }
            since = gate.ended.wait_timeout(since, deadline - now).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    pub fn snapshot_running(&self) -> bool {
        self.snapshot_gate.since.lock().unwrap_or_else(|e| e.into_inner()).is_some()
    }

    pub(crate) fn cleanup_waits_for_snapshot(&self) -> bool {
        let since = *self.snapshot_gate.since.lock().unwrap_or_else(|e| e.into_inner());
        match since {
            Some(t) if t.elapsed() < HOLDS_CLEANUP => true,
            Some(_) => {
                self.end_snapshot();
                false
            }
            None => false,
        }
    }
}
