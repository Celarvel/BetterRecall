// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! A consistent view of the store and its image files for a backup, while capture goes on.

use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use br_contracts::DataPaths;
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_SEQUENTIAL_SCAN, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
};

use crate::log::Log;
use crate::sqlite::{Connection, Value};
use crate::store::StoreError;
use crate::store::schema_guard::{self, Holds};
use crate::store::encrypted_store::{EncryptedStore, wal_path};

const STOP_WAIT: Duration = Duration::from_secs(10);
const HOLDS_CLEANUP: Duration = Duration::from_secs(2 * 60 * 60);

pub const WAL_LIMIT: u64 = 512 << 20;

struct Pin {
    path: PathBuf,
    file: File,
    conn: Connection,
}

struct Held {
    since: Instant,
    pins: Vec<Pin>,
}

#[derive(Default)]
struct Holding {
    held: Option<Held>,
    tidying: bool,
}

// LOCK: the held files belong to the gate and not to the backup thread, which may hang in a write to a drive or network folder that does not answer. Whoever deletes or closes lets go of them here without waiting for that thread.
#[derive(Default)]
pub(crate) struct SnapshotGate {
    now: Mutex<Holding>,
    tidied: Condvar,
    stop: AtomicBool,
    user_deletes: AtomicU64,
}

pub struct SnapshotFile {
    pub name: String,
    pub len: u64,
}

impl SnapshotGate {
    pub(crate) fn user_deletes(&self) {
        self.user_deletes.fetch_add(1, Ordering::AcqRel);
    }

    fn now(&self) -> MutexGuard<'_, Holding> {
        self.now.lock().unwrap_or_else(|e| e.into_inner())
    }

    // LOCK: called with wl held or from a purge listener, so it waits only for a read of one block or for the log to be written back, both on the drive of the history.
    pub(crate) fn end(&self) {
        let mut now = self.now();
        self.stop.store(true, Ordering::Release);
        now.held = None;
        let deadline = Instant::now() + STOP_WAIT;
        while now.tidying {
            let at = Instant::now();
            if at >= deadline {
                Log::warn("backup: the log was not written back in time");
                return;
            }
            now = self.tidied.wait_timeout(now, deadline - at).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    // LOCK: the log has grown while the files were held. It is written back here and not by the next capture, which would do it with the write lock held. PASSIVE does the long part without a lock; TRUNCATE then only has to shorten the file.
    fn tidy(&self) {
        let Some(held) = ({
            let mut now = self.now();
            now.tidying |= now.held.is_some();
            now.held.take()
        }) else {
            return;
        };
        let bytes = wal_bytes(&held);
        for Pin { conn, .. } in held.pins {
            let _ = conn.exec_batch("COMMIT");
            if self.stop.load(Ordering::Acquire) {
                continue;
            }
            let _ = conn.exec_batch("PRAGMA wal_checkpoint(PASSIVE); PRAGMA busy_timeout=100");
            for _ in 0..10 {
                if self.stop.load(Ordering::Acquire)
                    || matches!(conn.query_scalar_i64("PRAGMA wal_checkpoint(TRUNCATE)", &[]), Ok(Some(0)))
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        Log::info(&format!("backup: {} KB of log written back", bytes >> 10));
        self.now().tidying = false;
        self.tidied.notify_all();
    }
}

fn sound_space(v: &str) -> bool {
    let parts: Vec<&str> = v.split('\n').collect();
    let plain = |s: &str| s.len() <= 256 && s.bytes().all(|c| (b' '..=b'~').contains(&c));
    (3..=4).contains(&parts.len()) && parts.iter().all(|p| plain(p)) && parts[2].parse::<i32>().is_ok_and(|d| (1..=8192).contains(&d))
}

fn wal_bytes(held: &Held) -> u64 {
    held.pins.iter().filter_map(|p| fs::metadata(wal_path(&p.path)).ok()).map(|m| m.len()).sum()
}

pub struct StoreSnapshot {
    pub files: Vec<SnapshotFile>,
    pub months_left_out: Vec<String>,
    pub captures: i64,
    pub oldest_ms: Option<i64>,
    pub newest_ms: Option<i64>,
    pub schema: i32,
    deletes_before: u64,
    gate: Arc<SnapshotGate>,
}

impl StoreSnapshot {
    pub fn stop_flag(&self) -> impl Fn() -> bool + use<> {
        let gate = self.gate.clone();
        move || gate.stop.load(Ordering::Acquire)
    }

    // PRIVACY: true from the first moment of a delete by the user, also while the finished file is checked and nothing is held any more.
    pub fn user_deleted(&self) -> impl Fn() -> bool + use<> {
        let (gate, before) = (self.gate.clone(), self.deletes_before);
        move || gate.user_deletes.load(Ordering::Acquire) != before
    }

    pub fn read(&self, file: usize, buf: &mut [u8]) -> Result<(), StoreError> {
        let mut now = self.gate.now();
        let pin = now.held.as_mut().and_then(|h| h.pins.get_mut(file)).ok_or(StoreError::BackupBusy)?;
        Ok(pin.file.read_exact(buf)?)
    }
}

impl Drop for StoreSnapshot {
    fn drop(&mut self) {
        self.gate.tidy();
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
    fn pin(&self, path: &Path) -> Result<Pin, StoreError> {
        let conn = self.open_encrypted(path, false)?;
        if conn.query_scalar_i64("PRAGMA wal_checkpoint(TRUNCATE)", &[])? != Some(0) {
            return Err(StoreError::BackupBusy);
        }
        conn.exec_batch("BEGIN")?;
        conn.query_scalar_i64("SELECT count(*) FROM sqlite_master", &[])?;
        if fs::metadata(wal_path(path)).is_ok_and(|m| m.len() > 0) {
            return Err(StoreError::BackupBusy);
        }
        Ok(Pin { path: path.to_path_buf(), file: open_shared(path)?, conn })
    }

    pub fn snapshot(&self) -> Result<StoreSnapshot, StoreError> {
        let _purge = self.purge_gate.try_lock().map_err(|_| StoreError::BackupBusy)?;
        let gate = self.snapshot_gate.clone();
        let took = Instant::now();
        let st = self.enter_write_priority();
        st.check_open()?;
        {
            let now = gate.now();
            if now.held.is_some() || now.tidying {
                return Err(StoreError::BackupBusy);
            }
            gate.stop.store(false, Ordering::Release);
        }
        let mut pins = Vec::new();
        let mut snap = StoreSnapshot {
            files: Vec::new(),
            months_left_out: Vec::new(),
            captures: 0,
            oldest_ms: None,
            newest_ms: None,
            schema: 0,
            deletes_before: gate.user_deletes.load(Ordering::Acquire),
            gate,
        };
        let pin = self.pin(&DataPaths::store_db(&self.home))?;
        let main = &pin.conn;
        schema_guard::check(main, Holds::History)?;
        snap.captures = main.query_scalar_i64("SELECT count(*) FROM captures", &[])?.unwrap_or(0);
        snap.oldest_ms = main.query_scalar_i64("SELECT min(ts) FROM captures", &[])?;
        snap.newest_ms = main.query_scalar_i64("SELECT max(ts) FROM captures", &[])?;
        snap.schema = main
            .query_scalar_string("SELECT v FROM meta WHERE k='schema'", &[])?
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        snap.files.push(SnapshotFile { name: "store.db".to_string(), len: pin.file.metadata()?.len() });
        pins.push(pin);
        for month in self.kf_months() {
            match self.pin(&self.kf_path(&month)) {
                Ok(pin) => {
                    schema_guard::check(&pin.conn, Holds::Images)?;
                    snap.files.push(SnapshotFile { name: format!("keyframes/{month}.db"), len: pin.file.metadata()?.len() });
                    pins.push(pin);
                }
                Err(e) if e.is_corrupt() || e.is_not_a_db() => {
                    Log::warn_err(&format!("backup: the images of {month} cannot be read and are left out"), &e.to_string());
                    snap.months_left_out.push(month);
                }
                Err(e) => return Err(e),
            }
        }
        {
            let mut now = snap.gate.now();
            if snap.gate.stop.load(Ordering::Acquire) {
                return Err(StoreError::BackupBusy);
            }
            now.held = Some(Held { since: Instant::now(), pins });
        }
        drop(st);
        Log::info(&format!("backup: {} files held in {} ms", snap.files.len(), took.elapsed().as_millis()));
        Ok(snap)
    }

    // PRIVACY: only these rows are taken over, and only in the form that this app writes. Signed settings, rules, their variables, the backup key and lists of files come from outside and go.
    pub(crate) fn forget_outside_state(&self) -> Result<(), StoreError> {
        let st = self.wl.lock();
        let w = st.w()?;
        let short = |v: &str| (1..=16).contains(&v.len()) && v.bytes().all(|c| c.is_ascii_alphanumeric());
        let mut kept: Vec<(&str, String)> = Vec::new();
        for key in ["schema", "fts_split", "fts_secure_delete", "replay_ocr_rev", "vecidx", "space"] {
            if let Some(v) = w.query_scalar_string("SELECT v FROM meta WHERE k=$k", &[("$k", Value::Text(key))])?
                && if key == "space" { sound_space(&v) } else { short(&v) }
            {
                kept.push((key, v));
            }
        }
        let tx = Self::begin_write(w)?;
        w.exec_batch("DELETE FROM meta; DELETE FROM ai_usage")?;
        for (k, v) in &kept {
            w.execute("INSERT INTO meta(k, v) VALUES($k, $v)", &[("$k", Value::Text(k)), ("$v", Value::Text(v))])?;
        }
        tx.commit()?;
        Ok(())
    }

    // PRIVACY: a screen that was visible in the backup had its check before; without this mark the filter of this PC would delete it when its vector is made again. Hidden and unchecked screens are not covered. The newest time is kept too, because a row number is used again after the last rows are deleted.
    pub(crate) fn keep_visible_screens(&self) -> Result<(), StoreError> {
        self.wl.lock().w()?.execute(
            "INSERT OR REPLACE INTO meta(k, v) SELECT 'kept_upto', CAST(coalesce(max(rid), 0) AS TEXT) FROM captures
             UNION ALL SELECT 'kept_newest', CAST(coalesce(max(ts), 0) AS TEXT) FROM captures",
            &[],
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
        self.snapshot_gate.end();
    }

    pub(crate) fn snapshot_ender(&self) -> impl Fn() + Send + Sync + use<> {
        let gate = self.snapshot_gate.clone();
        move || gate.end()
    }

    // LOCK: SQLite cannot empty its log while the files are held, so the log of a slow backup grows with every capture. Past a limit of size or time the files are let go and the log is emptied at once.
    pub fn end_snapshot_over_limit(&self, log_bytes: u64) -> bool {
        let over = self.snapshot_gate.now().held.as_ref().is_some_and(|h| h.since.elapsed() >= HOLDS_CLEANUP || wal_bytes(h) > log_bytes);
        if over {
            self.let_go_of_snapshot();
        }
        over
    }

    pub fn let_go_of_snapshot(&self) {
        self.snapshot_gate.tidy();
    }

    pub fn snapshot_running(&self) -> bool {
        self.snapshot_gate.now().held.is_some()
    }

    pub(crate) fn cleanup_waits_for_snapshot(&self) -> bool {
        let since = self.snapshot_gate.now().held.as_ref().map(|h| h.since);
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
