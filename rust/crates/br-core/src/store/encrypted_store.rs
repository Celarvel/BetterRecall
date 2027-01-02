// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Encrypted store: `store.db` plus `keyframes\YYYY-MM.db`, SQLite3MultipleCiphers with the
//! SQLCipher scheme (`legacy=4`) and a raw 256-bit key, WAL, `secure_delete=ON`.

mod deletes;
mod find;
mod jobs;
mod reads;
pub mod redo;
mod schema;
mod space;
mod upkeep;

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::io::{Read as _, Write as _};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::thread;
use std::time::{Duration, Instant};

use br_contracts::{
    AuditEntry, CaptureDetail, CaptureInfo, CaptureKind, CaptureMeta, DataPaths, EmbeddingInfo, FacetCount,
    FacetsReply, HistoryEntry, NewAudioCapture, NewReplayFrame, NewScreenCapture, PendingJob,
    PurgeNotice, PurgeScope, PurgedWindowError, SearchHit, SearchMode, SearchRequest,
    SearchResponse, Settings, StoreStats, ThumbData,
};
use br_contracts::embedding_models::{INDEX_VERSION, is_own_model};
use chrono::{DateTime, Duration as ChronoDuration, TimeZone, Utc};
use zeroize::Zeroizing;

use crate::core_json::CoreJson;
use crate::crypto::KeyVault;
use crate::log::Log;
use crate::sqlite::{Connection, SqliteError, Statement, Transaction, Value};
use crate::store::schema_guard::is_month;
use crate::store::ids::Ids;
use crate::store::index_version;
use crate::store::set_aside::is_unreadable;
use crate::store::side_index::OCR_ROWS;
use crate::store::snapshot::SnapshotGate;
use crate::store::storage::MonthRebuild;
use crate::store::vector_index::{BinaryVectorIndex, VectorFilter, VectorIndex};
use crate::store::{StoreError, TimedMutex, TimedMutexGuard};
use crate::win32;

pub(crate) const STATE_PENDING: i32 = 0;
pub(crate) const STATE_FAILED: i32 = 2;

enum ScopeValue {
    Int(i64),
    Text(String),
}

impl ScopeValue {
    fn as_value(&self) -> Value<'_> {
        match self {
            Self::Int(v) => Value::Int64(*v),
            Self::Text(v) => Value::Text(v),
        }
    }
}

type ScopePart = (&'static str, Vec<(&'static str, ScopeValue)>);
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetAsideRow {
    pub id: String,
    pub at: (i64, i64),
}

use br_contracts::ocr_models::{HELD_OCR_REV, UNREAD_OCR_REV};

pub(crate) const NO_TEXT: &str = "(kind = 0 AND coalesce(text, '') = '')";

type JobRow = (i64, String, i32, Option<String>, Option<String>, bool, bool, bool);

pub const NEAR_DUP_MAX_CHANGE: f64 = 25.0;

pub fn is_near_duplicate(kind: i32, change_pct: Option<f64>, is_switch: Option<i32>) -> bool {
    kind == KIND_SCREEN && is_switch != Some(1) && change_pct.is_some_and(|p| p < NEAR_DUP_MAX_CHANGE)
}

const TAKE_PENDING_SQL: &str = "SELECT j.rid, c.id, c.kind, c.text, c.kf_month, c.has_keyframe, 1, c.change_pct, c.is_switch
     FROM captures c CROSS JOIN jobs j ON j.rid = c.rid
     WHERE c.state = 0 ORDER BY c.ts DESC LIMIT $n";

const TAKE_BACKLOG_SQL: &str = "SELECT j.rid, c.id, c.kind, c.text, c.kf_month, c.has_keyframe, 0, c.change_pct, c.is_switch
     FROM jobs j CROSS JOIN captures c ON c.rid = j.rid
     WHERE c.state <> 0 ORDER BY j.rid DESC LIMIT $n";

const PENDING_NEW_COUNT_SQL: &str =
    "SELECT count(*) FROM captures c CROSS JOIN jobs j ON j.rid = c.rid WHERE c.state = 0";

pub(crate) const KIND_SCREEN: i32 = 0;
pub(crate) const KIND_AUDIO: i32 = 1;
pub(crate) const KIND_REPLAY: i32 = 2;

pub(crate) const ALL_KINDS: i32 = 7;

const SWEEP_BATCH: usize = 500;
const RRF_K: usize = 60;
const TEXT_MATCH_MIN_SHARE: f64 = 0.2;
const TOKEN_WEIGHT_CHARS: usize = 8;
const UNSPACED_CHAR_WEIGHT: usize = 3;
pub const GATE_VARS_META_KEY: &str = "recall_gate_vars";
const FTS_CANDIDATES: usize = 200;
const VECTOR_SCAN_TOP: usize = 400;
const VECTOR_KEEP: usize = 200;
const SNIPPET_MAX: usize = 300;
const FTS_SPLIT_REV: &str = "3";
const FTS_REBUILD_ROWS: usize = 64;
const MARK_WORD_BASE: u32 = 0xF0000;
const FTS_REBUILD_SLICE: Duration = Duration::from_millis(25);
pub(crate) const FTS_REBUILD_PAUSE: Duration = Duration::from_millis(5);
pub(crate) const BULK_DELETE_ROWS: usize = 1000;
const BULK_SLICE_ROWS: usize = 500;
const RETENTION_SLICE_ROWS: usize = 250;
pub(crate) const TRUNCATE_BATCH_ROWS: i64 = 500;
const LONGEST_SOUND_MS: i64 = 3_600_000;

pub(crate) type KeyFn = Arc<dyn Fn() -> Result<Zeroizing<Vec<u8>>, StoreError> + Send + Sync>;
pub(crate) type PurgeListener = Arc<dyn Fn(&PurgeNotice) + Send + Sync>;
type MonoClockFn = Arc<dyn Fn() -> i64 + Send + Sync>;
pub(crate) type RebuildHook = Arc<dyn Fn() + Send + Sync>;

pub(crate) fn kind_of(k: i32) -> CaptureKind {
    match k {
        KIND_AUDIO => CaptureKind::Audio,
        KIND_REPLAY => CaptureKind::Replay,
        _ => CaptureKind::Screen,
    }
}

pub(crate) fn kind_bit(k: CaptureKind) -> i32 {
    match k {
        CaptureKind::Audio => 2,
        CaptureKind::Replay => 4,
        CaptureKind::Screen => 1,
    }
}

pub(crate) struct WriteState {
    pub(crate) w: Option<Connection>,
    pub(crate) kf: HashMap<String, Connection>,
    pub(crate) inflight: HashMap<i64, i64>,
    pub(crate) outdated_jobs: HashSet<i64>,
    pub(crate) unreadable_months: HashMap<String, i64>,
    pub(crate) adding: Option<i64>,
    pub(crate) space: Option<EmbeddingInfo>,
    pub(crate) disposed: bool,
    pub(crate) fences: Vec<(i64, i64, i64)>,
    pub(crate) scope_fences: Vec<(String, String, String, i64, i64)>,
    pub(crate) deleted: Vec<(String, i64)>,
    pub(crate) rebuild: Option<MonthRebuild>,
    pub(crate) rebuild_pauses: usize,
    pub(crate) orphans_swept: bool,
    pub(crate) sweep_open: bool,
    pub(crate) mono_ms: MonoClockFn,
    pub(crate) after_rebuild_batch: Option<RebuildHook>,
}

impl WriteState {
    pub(crate) fn w(&self) -> Result<&Connection, StoreError> {
        if self.disposed {
            return Err(StoreError::Disposed);
        }
        self.w.as_ref().ok_or(StoreError::Disposed)
    }

    pub(crate) fn check_open(&self) -> Result<(), StoreError> {
        if self.disposed {
            return Err(StoreError::Disposed);
        }
        Ok(())
    }
}

pub struct EncryptedStore {
    pub(crate) home: PathBuf,
    pub(crate) kf_dir: PathBuf,
    pub(crate) key_fn: KeyFn,
    pub(crate) index: Arc<dyn VectorIndex>,
    pub(crate) wl: TimedMutex<WriteState>,
    pub(crate) rl: Mutex<Option<Connection>>,
    pub(crate) vl: Mutex<Option<Connection>>,
    pub(crate) priority_waiters: AtomicI32,
    pub(crate) maintenance_cancelled: AtomicBool,
    pub(crate) embedding_lease_timeout_ms: AtomicI64,
    pub(crate) vacuum_ram_budget_bytes: AtomicI64,
    pub(crate) legacy_rebuild_min_free_bytes: AtomicI64,
    pub(crate) rebuild_batch_rows: AtomicUsize,
    // LOCK: taken before wl and held for a whole purge; the purge gives wl back between slices.
    pub(crate) purge_gate: Mutex<()>,
    pub(crate) snapshot_gate: Arc<SnapshotGate>,
    user_delete: Mutex<()>,
    closing_for_purge_all: AtomicBool,
    rows: AtomicI64,
    vectors: AtomicI64,
    redo_rows: AtomicI64,
    ai_times: AtomicBool,
    listeners: Mutex<Vec<(u64, PurgeListener)>>,
    next_listener_id: AtomicU64,
    pub(crate) months_set_aside: Mutex<Vec<String>>,
    pub(crate) aside_told: Mutex<HashSet<PathBuf>>,
    pub(crate) images_lost: Mutex<Vec<(String, usize)>>,
    last_timings: Mutex<Option<String>>,
    last_vector_timings: Mutex<Option<String>>,
    boot_instant: Instant,
    pub(crate) app_index: i32,
    pub(crate) other_index: AtomicBool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaleOcrRow {
    pub rid: i64,
    pub id: String,
    pub title: String,
    pub app: String,
    pub unread: bool,
}

pub struct RedactedPicture<'a> {
    pub bytes: &'a [u8],
    pub mime: &'a str,
    pub width: i32,
    pub height: i32,
}

impl EncryptedStore {
    pub const FENCE_SLACK_MS: i64 = 5 * 60 * 1000;
    pub const FENCE_LIFETIME_MS: i64 = 15 * 60 * 1000;

    pub fn open(
        home: &Path,
        key: impl Fn() -> Vec<u8> + Send + Sync + 'static,
        index: Option<Arc<dyn VectorIndex>>,
    ) -> Result<Self, StoreError> {
        let key_fn: KeyFn = Arc::new(move || Ok(Zeroizing::new(key())));
        Self::open_inner(home, key_fn, index, INDEX_VERSION)
    }

    #[doc(hidden)]
    pub fn open_as_index_version(
        home: &Path,
        key: impl Fn() -> Vec<u8> + Send + Sync + 'static,
        app_index: i32,
    ) -> Result<Self, StoreError> {
        let key_fn: KeyFn = Arc::new(move || Ok(Zeroizing::new(key())));
        Self::open_inner(home, key_fn, None, app_index)
    }

    pub fn open_with_vault(
        home: &Path,
        vault: Arc<KeyVault>,
        index: Option<Arc<dyn VectorIndex>>,
    ) -> Result<Self, StoreError> {
        if !vault.key_loaded() {
            return Err(StoreError::NotOpen);
        }
        let key_fn: KeyFn = Arc::new(move || {
            vault
                .derive(crate::crypto::key_vault::STORE_LABEL)
                .map_err(StoreError::Crypto)
        });
        Self::open_inner(home, key_fn, index, INDEX_VERSION).map_err(|e| {
            if e.is_not_a_db() {
                StoreError::KeyLost("The data key does not open this store.".to_string())
            } else {
                e
            }
        })
    }

    fn open_inner(
        home: &Path,
        key_fn: KeyFn,
        index: Option<Arc<dyn VectorIndex>>,
        app_index: i32,
    ) -> Result<Self, StoreError> {
        let kf_dir = DataPaths::keyframes_dir(home);
        fs::create_dir_all(home)?;
        fs::create_dir_all(&kf_dir)?;

        let boot_instant = Instant::now();
        let default_mono: MonoClockFn = Arc::new(move || boot_instant.elapsed().as_millis() as i64);

        let store = Self {
            home: home.to_path_buf(),
            kf_dir,
            key_fn,
            index: index.unwrap_or_else(|| Arc::new(BinaryVectorIndex::new())),
            wl: TimedMutex::new(WriteState {
                w: None,
                kf: HashMap::new(),
                inflight: HashMap::new(),
                outdated_jobs: HashSet::new(),
                unreadable_months: HashMap::new(),
                adding: None,
                space: None,
                disposed: false,
                fences: Vec::new(),
                scope_fences: Vec::new(),
                deleted: Vec::new(),
                rebuild: None,
                rebuild_pauses: 0,
                orphans_swept: false,
                sweep_open: false,
                mono_ms: default_mono,
                after_rebuild_batch: None,
            }),
            rl: Mutex::new(None),
            vl: Mutex::new(None),
            priority_waiters: AtomicI32::new(0),
            maintenance_cancelled: AtomicBool::new(false),
            embedding_lease_timeout_ms: AtomicI64::new(2 * 60 * 1000),
            vacuum_ram_budget_bytes: AtomicI64::new(128 * 1024 * 1024),
            legacy_rebuild_min_free_bytes: AtomicI64::new(64 * 1024 * 1024),
            rebuild_batch_rows: AtomicUsize::new(32),
            purge_gate: Mutex::new(()),
            snapshot_gate: Arc::default(),
            user_delete: Mutex::new(()),
            closing_for_purge_all: AtomicBool::new(false),
            rows: AtomicI64::new(0),
            vectors: AtomicI64::new(0),
            redo_rows: AtomicI64::new(0),
            ai_times: AtomicBool::new(false),
            listeners: Mutex::new(Vec::new()),
            next_listener_id: AtomicU64::new(1),
            months_set_aside: Mutex::new(Vec::new()),
            aside_told: Mutex::new(HashSet::new()),
            images_lost: Mutex::new(Vec::new()),
            last_timings: Mutex::new(None),
            last_vector_timings: Mutex::new(None),
            boot_instant,
            app_index,
            other_index: AtomicBool::new(false),
        };
        store.open_main()?;
        store.finish_stopped_purge(None);
        Ok(store)
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn index(&self) -> &Arc<dyn VectorIndex> {
        &self.index
    }

    pub fn space(&self) -> Option<EmbeddingInfo> {
        self.wl.lock().space.clone()
    }

    pub fn embedding_lease_timeout(&self) -> Duration {
        Duration::from_millis(
            self.embedding_lease_timeout_ms
                .load(Ordering::Relaxed)
                .max(0) as u64,
        )
    }

    pub fn set_embedding_lease_timeout(&self, timeout: Duration) {
        self.embedding_lease_timeout_ms
            .store(timeout.as_millis() as i64, Ordering::Relaxed);
    }

    pub fn set_vacuum_ram_budget_bytes(&self, bytes: i64) {
        self.vacuum_ram_budget_bytes.store(bytes, Ordering::Relaxed);
    }

    pub fn set_legacy_rebuild_min_free_bytes(&self, bytes: i64) {
        self.legacy_rebuild_min_free_bytes
            .store(bytes, Ordering::Relaxed);
    }

    pub fn set_rebuild_batch_rows(&self, rows: usize) {
        self.rebuild_batch_rows
            .store(rows.max(1), Ordering::Relaxed);
    }

    pub fn set_after_rebuild_batch(&self, hook: Option<RebuildHook>) {
        self.wl.lock().after_rebuild_batch = hook;
    }

    pub fn rebuild_pauses(&self) -> usize {
        self.wl.lock().rebuild_pauses
    }

    pub fn priority_waiters(&self) -> i32 {
        self.priority_waiters.load(Ordering::Acquire)
    }

    pub fn set_mono_ms_for_test(&self, clock: impl Fn() -> i64 + Send + Sync + 'static) {
        self.wl.lock().mono_ms = Arc::new(clock);
    }

    pub fn last_timings(&self) -> Option<String> {
        self.last_timings.lock().expect("timings").clone()
    }

    pub fn last_vector_timings(&self) -> Option<String> {
        self.last_vector_timings
            .lock()
            .expect("vec timings")
            .clone()
    }

    pub fn on_purged(&self, listener: impl Fn(&PurgeNotice) + Send + Sync + 'static) -> u64 {
        let id = self.next_listener_id.fetch_add(1, Ordering::Relaxed);
        self.listeners
            .lock()
            .expect("listeners")
            .push((id, Arc::new(listener)));
        id
    }

    pub fn remove_purged_listener(&self, id: u64) {
        self.listeners
            .lock()
            .expect("listeners")
            .retain(|(lid, _)| *lid != id);
    }

    fn put_keyframe(
        &self,
        st: &mut WriteState,
        month: &str,
        rid: i64,
        row: &[(&str, Value<'_>)],
    ) -> Result<(), StoreError> {
        let put = |st: &mut WriteState| {
            let kc = self.kf_conn(st, month, true)?.ok_or_else(|| {
                StoreError::InvalidArgument("keyframe db missing".to_string())
            })?;
            kc.execute(
                "INSERT OR REPLACE INTO kf(rid, mime, width, height, data) VALUES($rid, $mime, $w, $h, $data)",
                row,
            )?;
            Ok(())
        };
        let damaged = |st: &WriteState, r: &Result<(), StoreError>| {
            st.kf.contains_key(month)
                && matches!(r, Err(e) if e.is_corrupt() || e.is_not_a_db())
        };
        st.adding = Some(rid);
        let mut res = put(st);
        if damaged(st, &res) {
            st.kf.remove(month);
            res = put(st);
            if damaged(st, &res) && self.set_month_aside(st, month).is_ok() {
                res = put(st);
            }
        }
        st.adding = None;
        res
    }

    // PRIVACY: the month comes from a row, and a restored row from outside; a path or a server name in it must never be opened.
    pub(crate) fn kf_path(&self, month: &str) -> PathBuf {
        self.kf_dir.join(format!("{}.db", if is_month(month) { month } else { "0000-00" }))
    }

    pub(crate) fn month_str(ts_ms: i64) -> String {
        let dt = Utc
            .timestamp_millis_opt(ts_ms)
            .single()
            .unwrap_or_else(Utc::now);
        dt.format("%Y-%m").to_string()
    }

    pub(crate) fn kf_months(&self) -> Vec<String> {
        let Ok(entries) = fs::read_dir(&self.kf_dir) else {
            return Vec::new();
        };
        let mut months = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.len() == 10
                && name.as_bytes()[4] == b'-'
                && let Some(month) = br_contracts::strip_suffix_ci(name, ".db")
                && month.len() == 7
            {
                months.push(month.to_string());
            }
        }
        months.sort();
        months
    }

    pub(crate) fn delete_kf_file(&self, st: &mut WriteState, month: &str) {
        self.end_snapshot();
        if let Some(c) = st.kf.remove(month) {
            let _ = c.exec_batch("PRAGMA wal_checkpoint(TRUNCATE)");
            drop(c);
        }
        let path = self.kf_path(month);
        for p in db_trio(&path) {
            if p.exists()
                && let Err(e) = fs::remove_file(&p)
            {
                Log::warn_err("keyframe file delete failed", &e.to_string());
            }
        }
    }

    pub(crate) fn begin_write<'a>(w: &'a Connection) -> Result<Transaction<'a>, StoreError> {
        rollback_leftover(w);
        match w.begin_transaction() {
            Ok(tx) => Ok(tx),
            Err(e) => {
                rollback_leftover(w);
                Err(e.into())
            }
        }
    }

    pub fn warm_native_callbacks() -> Result<(), StoreError> {
        let c = Connection::open_in_memory()?;
        {
            let tx = c.begin_transaction()?;
            c.exec_batch("CREATE TEMP TABLE warm(x)")?;
            tx.rollback()?;
        }
        {
            let _tx = c.begin_transaction()?;
        }
        Ok(())
    }

    pub fn begin_raw_for_test(&self) -> Result<(), StoreError> {
        let st = self.wl.lock();
        st.w()?.exec_batch("BEGIN")?;
        Ok(())
    }

    pub(crate) fn load_index_locked(&self, st: &WriteState) -> Result<(), StoreError> {
        self.index.clear();
        let Some(ref space) = st.space else {
            return Ok(());
        };
        let w = st.w()?;
        let sw = Instant::now();
        let mut stmt = w.prepare(&Self::index_rows_sql(w, space)?)?;
        let mut n = 0usize;
        let mut words = Vec::new();
        while stmt.step()? {
            let rid = stmt.get_i64(0)?;
            let dim = stmt.get_i32(1)? as usize;
            let bin = stmt.get_blob(2)?;
            let ts = stmt.get_i64(3)?;
            let kind = stmt.get_i32(4)?;
            let app_lc = stmt.get_string(5)?;
            let site = stmt.get_string(6)?;
            words.clear();
            for chunk in bin.as_chunks::<8>().0 {
                words.push(u64::from_le_bytes(*chunk));
            }
            self.index
                .upsert_bits(rid, &words, dim, ts, kind, &app_lc, &site);
            n += 1;
        }
        Log::info(&format!(
            "vector index loaded: {n} rows in {} ms",
            sw.elapsed().as_millis()
        ));
        Ok(())
    }

    // PRIVACY: a job handed out before the picture or text changed ends without a result; the row stays queued for the new content.
    fn outdate_job(st: &mut WriteState, rid: i64) {
        if st.inflight.remove(&rid).is_some() {
            st.outdated_jobs.insert(rid);
        }
    }

    // PRIVACY: the row keeps its unread mark; only replace_capture_text takes it away, after the redacted picture is stored. UPDATE, never INSERT, so a purged picture or one in a file set aside does not come back.
    pub fn redact_unread_capture(
        &self,
        rid: i64,
        id: &str,
        title: &str,
        picture: Option<&RedactedPicture<'_>>,
    ) -> Result<bool, StoreError> {
        let mut st = self.wl.lock();
        st.check_open()?;
        let month = {
            let mut stmt = st.w()?.prepare(&format!(
                "SELECT kf_month, ocr_rev, {NO_TEXT},
                        EXISTS(SELECT 1 FROM redo_queue q WHERE q.rid = captures.rid AND (q.what & {}) <> 0)
                 FROM captures
                 WHERE rid=$rid AND id=$id AND state=1 AND has_keyframe=1 AND kf_month IS NOT NULL",
                redo::REDO_READ
            ))?;
            stmt.bind_all(&[("$rid", Value::Int64(rid)), ("$id", Value::Text(id))])?;
            if !stmt.step()?
                || !(stmt.get_i64(3)? != 0
                    || br_contracts::ocr_models::never_read(stmt.get_opt_string(1)?.as_deref(), stmt.get_i64(2)? != 0))
            {
                return Ok(false);
            }
            stmt.get_string(0)?
        };
        if picture.is_some() {
            if self.kf_conn(&mut st, &month, false)?.is_none() {
                return Ok(false);
            }
            // PRIVACY: a rebuild that already copied the old picture would bring it back.
            if st.rebuild.as_ref().is_some_and(|r| r.month == month && r.last >= rid) {
                Self::abort_rebuild_locked(&mut st, Some("a picture was redacted"));
            }
        }
        // PRIVACY: the vector of the old picture goes and a new one is queued before the picture is written; a stop in between leaves the row unread, so all of it runs again.
        let mut vectors = 0;
        {
            let w = st.w()?;
            let tx = Self::begin_write(w)?;
            w.execute(
                "UPDATE captures SET title=$title WHERE rid=$rid",
                &[("$title", Value::Text(title)), ("$rid", Value::Int64(rid))],
            )?;
            if picture.is_some() {
                vectors = w.execute("DELETE FROM vectors WHERE rid=$rid", &[("$rid", Value::Int64(rid))])?;
                w.execute(
                    "INSERT OR IGNORE INTO jobs(rid, created) VALUES($rid, $now)",
                    &[
                        ("$rid", Value::Int64(rid)),
                        ("$now", Value::Int64(Utc::now().timestamp_millis())),
                    ],
                )?;
            }
            tx.commit()?;
        }
        self.vectors.fetch_sub(vectors as i64, Ordering::Relaxed);
        let Some(p) = picture else {
            return Ok(true);
        };
        self.index.remove(rid);
        Self::outdate_job(&mut st, rid);
        let kc = st.kf.get(&month).ok_or(StoreError::Disposed)?;
        let n = kc.execute(
            "UPDATE kf SET mime=$mime, width=$w, height=$h, data=$data WHERE rid=$rid",
            &[
                ("$mime", Value::Text(p.mime)),
                ("$w", Value::Int(p.width)),
                ("$h", Value::Int(p.height)),
                ("$data", Value::Blob(p.bytes)),
                ("$rid", Value::Int64(rid)),
            ],
        )?;
        if n == 0 {
            return Ok(false);
        }
        // PRIVACY: secure_delete overwrites the old picture; the checkpoint does it in the month file now.
        if let Err(e) = kc.exec_batch("PRAGMA wal_checkpoint(TRUNCATE)") {
            Log::warn_err("keyframe checkpoint failed", &e.to_string());
        }
        Ok(true)
    }

    pub fn set_text_places(&self, rid: i64, id: &str, text: &str, places: &[u8]) -> Result<(), StoreError> {
        let packed = Self::pack_places(places);
        let text = if text.trim().is_empty() { "" } else { text };
        let st = self.wl.lock();
        st.check_open()?;
        // PRIVACY: the id check as in replace_capture_text; the text check keeps places off a text they were not made for.
        st.w()?.execute(
            "UPDATE captures SET places=$places WHERE rid=$rid AND id=$id AND COALESCE(text,'')=$text",
            &[
                ("$places", packed.as_deref().map_or(Value::Null, Value::Blob)),
                ("$rid", Value::Int64(rid)),
                ("$id", Value::Text(id)),
                ("$text", Value::Text(text)),
            ],
        )?;
        Ok(())
    }

    const MAX_PLACES: u64 = 4 << 20;

    fn pack_places(places: &[u8]) -> Option<Vec<u8>> {
        let mut z = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(places).ok()?;
        z.finish().ok()
    }

    pub(super) fn unpack_places(packed: &[u8]) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        flate2::read::DeflateDecoder::new(packed).take(Self::MAX_PLACES).read_to_end(&mut out).ok()?;
        Some(out)
    }

    pub fn replace_capture_text(
        &self,
        rid: i64,
        id: &str,
        text: &str,
        ocr_rev: &str,
        requeue_embedding: bool,
    ) -> Result<(), StoreError> {
        let mut st = self.wl.lock();
        st.check_open()?;
        let w = st.w()?;
        let now = Utc::now().timestamp_millis();
        let text_opt = (!text.trim().is_empty()).then_some(text);
        let tx = Self::begin_write(w)?;
        let row = {
            // PRIVACY: SQLite hands a deleted rid out again; the id check keeps the text of a purged screen off the capture that took its rid.
            let mut stmt =
                w.prepare("SELECT state, title, app FROM captures WHERE rid=$rid AND id=$id")?;
            stmt.bind_all(&[("$rid", Value::Int64(rid)), ("$id", Value::Text(id))])?;
            if stmt.step()? {
                Some((stmt.get_i32(0)?, stmt.get_string(1)?, stmt.get_string(2)?))
            } else {
                None
            }
        };
        if let Some((state, title, app)) = row {
            w.execute(
                "UPDATE captures SET text=$text, ocr_rev=$rev, places=NULL WHERE rid=$rid",
                &[
                    ("$text", text_opt.into()),
                    ("$rev", Value::Text(ocr_rev)),
                    ("$rid", Value::Int64(rid)),
                ],
            )?;
            if state == 1 {
                Self::write_fts(w, rid, &title, &app, text_opt)?;
            }
            self.note_ai_done(w, rid)?;
            if requeue_embedding {
                w.execute(
                    "INSERT OR IGNORE INTO jobs(rid, created) VALUES($rid, $now)",
                    &[("$rid", Value::Int64(rid)), ("$now", Value::Int64(now))],
                )?;
            }
        }
        tx.commit()?;
        if requeue_embedding {
            Self::outdate_job(&mut st, rid);
        }
        Ok(())
    }

    pub fn mark_ocr_rev(&self, rid: i64, id: &str, ocr_rev: &str) -> Result<(), StoreError> {
        let st = self.wl.lock();
        st.check_open()?;
        let w = st.w()?;
        let tx = Self::begin_write(w)?;
        w.execute(
            &format!(
                "UPDATE captures SET ocr_rev=CASE WHEN ocr_rev LIKE '{HELD_OCR_REV}%' AND $rev LIKE '{UNREAD_OCR_REV}/%'
                   THEN '{HELD_OCR_REV}' || substr($rev, length('{UNREAD_OCR_REV}') + 1) ELSE $rev END
                 WHERE rid=$rid AND id=$id"
            ),
            &[
                ("$rev", Value::Text(ocr_rev)),
                ("$rid", Value::Int64(rid)),
                ("$id", Value::Text(id)),
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn get_meta(&self, key: &str) -> Result<Option<String>, StoreError> {
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        Ok(r.query_scalar_string(
            "SELECT v FROM meta WHERE k=$k",
            &[("$k", Value::Text(key))],
        )?)
    }

    pub fn set_meta(&self, key: &str, val: Option<&str>) -> Result<(), StoreError> {
        let st = self.wl.lock();
        st.check_open()?;
        let w = st.w()?;
        let tx = Self::begin_write(w)?;
        match val {
            Some(v) => {
                w.execute(
                    "INSERT INTO meta(k, v) VALUES($k, $v) ON CONFLICT(k) DO UPDATE SET v=excluded.v",
                    &[("$k", Value::Text(key)), ("$v", Value::Text(v))],
                )?;
            }
            None => {
                w.execute("DELETE FROM meta WHERE k=$k", &[("$k", Value::Text(key))])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn truncate_vectors(w: &Connection, dim: i32) -> Result<usize, StoreError> {
        let mut rows = Vec::new();
        {
            let mut stmt = w.prepare("SELECT rid, vec FROM vectors WHERE dim > $d LIMIT $n")?;
            stmt.bind_all(&[("$d", Value::Int(dim)), ("$n", Value::Int64(TRUNCATE_BATCH_ROWS))])?;
            while stmt.step()? {
                rows.push((stmt.get_i64(0)?, stmt.get_blob(1)?));
            }
        }
        if rows.is_empty() {
            return Ok(0);
        }
        let tx = Self::begin_write(w)?;
        for (rid, vec_bytes) in &rows {
            let floats = to_floats(vec_bytes);
            let v = normalize(&floats[..(dim as usize).min(floats.len())]);
            let vb = to_bytes(&v);
            let bb = BinaryVectorIndex::sign_bits_bytes(&v);
            w.execute(
                "UPDATE vectors SET dim=$d, vec=$v, bin=$b WHERE rid=$rid",
                &[
                    ("$d", Value::Int(dim)),
                    ("$v", Value::Blob(&vb)),
                    ("$b", Value::Blob(&bb)),
                    ("$rid", Value::Int64(*rid)),
                ],
            )?;
        }
        tx.commit()?;
        Ok(rows.len())
    }

    pub fn add_screen_capture(&self, c: &NewScreenCapture) -> Result<String, StoreError> {
        let mut st = self.wl.lock();
        st.check_open()?;
        throw_if_fenced(&mut st, c.ts, 0, Some(&c.app), Some(&c.site))?;
        let id = Ids::new('s', c.ts);
        let ts = c.ts.timestamp_millis();
        let month = Self::month_str(ts);
        let site = Self::normalize_site(Some(&c.site));
        let places = c.places.as_deref().and_then(Self::pack_places);
        let text_opt = c.text.as_deref().filter(|t| !t.trim().is_empty());
        let chg = c.change.map(|v| v.clamp(0.0, 100.0));
        let sw = if c.change.is_none() && !c.switch {
            None
        } else {
            Some(i32::from(c.switch))
        };
        let app_lc = c.app.to_lowercase();
        let now = Utc::now().timestamp_millis();

        let rid = {
            let w = st.w()?;
            let tx = Self::begin_write(w)?;
            let rid = w
                .query_scalar_i64(
                    "INSERT INTO captures(id, ts, kind, app, app_lc, exe, title, text, monitor, width, height, dhash, duration_ms, state, has_keyframe, keep_keyframe, kf_month, site, change_pct, is_switch, ocr_rev, places)
                     VALUES($id, $ts, 0, $app, $applc, $exe, $title, $text, $mon, $w, $h, $dh, 0, 0, 1, $keep, $month, $site, $chg, $sw, $ocr_rev, $places) RETURNING rid",
                    &[
                        ("$site", Value::Text(&site)),
                        ("$text", text_opt.into()),
                        ("$chg", chg.into()),
                        ("$sw", sw.into()),
                        ("$ocr_rev", c.ocr_rev.as_deref().into()),
                        ("$places", places.as_deref().map_or(Value::Null, Value::Blob)),
                        ("$id", Value::Text(&id)),
                        ("$ts", Value::Int64(ts)),
                        ("$app", Value::Text(&c.app)),
                        ("$applc", Value::Text(&app_lc)),
                        ("$exe", Value::Text(&c.exe_path)),
                        ("$title", Value::Text(&c.title)),
                        ("$mon", Value::Int(c.monitor)),
                        ("$w", Value::Int(c.width)),
                        ("$h", Value::Int(c.height)),
                        ("$dh", Value::Int64(c.d_hash as i64)),
                        ("$keep", Value::Int(i32::from(c.keep_keyframe))),
                        ("$month", Value::Text(&month)),
                    ],
                )?
                .ok_or_else(|| StoreError::InvalidArgument("INSERT RETURNING rid failed".to_string()))?;
            w.execute(
                "INSERT INTO jobs(rid, created) VALUES($rid, $now)",
                &[("$rid", Value::Int64(rid)), ("$now", Value::Int64(now))],
            )?;
            tx.commit()?;
            rid
        };

        let mime = if c.image_mime.is_empty() {
            "image/webp"
        } else {
            c.image_mime.as_str()
        };
        let kf_res = self.put_keyframe(
            &mut st,
            &month,
            rid,
            &[
                ("$rid", Value::Int64(rid)),
                ("$mime", Value::Text(mime)),
                ("$w", Value::Int(c.width)),
                ("$h", Value::Int(c.height)),
                ("$data", Value::Blob(&c.image)),
            ],
        );
        if let Err(e) = kf_res {
            if let Ok(w) = st.w() {
                let _ = w.execute(
                    "DELETE FROM jobs WHERE rid=$rid",
                    &[("$rid", Value::Int64(rid))],
                );
                let _ = w.execute(
                    "DELETE FROM captures WHERE rid=$rid",
                    &[("$rid", Value::Int64(rid))],
                );
            }
            return Err(e);
        }
        Ok(id)
    }

    pub fn add_replay_frame(&self, f: &NewReplayFrame) -> Result<String, StoreError> {
        if f.replay_id.trim().is_empty() || f.replay_id.len() > 64 {
            return Err(StoreError::InvalidArgument("Bad replay id.".to_string()));
        }
        let mut st = self.wl.lock();
        st.check_open()?;
        throw_if_fenced(&mut st, f.ts, 0, Some(&f.app), Some(&f.site))?;
        if let Some(grabbed) = f.captured_at
            && grabbed < f.ts
        {
            throw_if_fenced(&mut st, grabbed, 0, Some(&f.app), Some(&f.site))?;
        }
        let id = Ids::new('r', f.ts);
        let ts = f.ts.timestamp_millis();
        let month = Self::month_str(ts);
        let site = Self::normalize_site(Some(&f.site));
        let app_lc = f.app.to_lowercase();
        let now = Utc::now().timestamp_millis();

        let rid = {
            let w = st.w()?;
            let tx = Self::begin_write(w)?;
            let rid = w
                .query_scalar_i64(
                    "INSERT INTO captures(id, ts, kind, app, app_lc, exe, title, monitor, width, height, dhash, duration_ms, state, has_keyframe, keep_keyframe, kf_month, site, ocr_rev)
                     VALUES($id, $ts, 2, $app, $applc, '', $title, $mon, $w, $h, 0, 0, 0, 1, 1, $month, $site, $rev) RETURNING rid",
                    &[
                        ("$rev", Value::Text(br_contracts::ocr_models::UNREAD_OCR_REV)),
                        ("$site", Value::Text(&site)),
                        ("$id", Value::Text(&id)),
                        ("$ts", Value::Int64(ts)),
                        ("$app", Value::Text(&f.app)),
                        ("$applc", Value::Text(&app_lc)),
                        ("$title", Value::Text(&f.title)),
                        ("$mon", Value::Int(f.monitor)),
                        ("$w", Value::Int(f.width)),
                        ("$h", Value::Int(f.height)),
                        ("$month", Value::Text(&month)),
                    ],
                )?
                .ok_or_else(|| StoreError::InvalidArgument("INSERT RETURNING rid failed".to_string()))?;
            w.execute(
                "INSERT INTO replay_frames(rid, replay_id, offset_ms) VALUES($rid, $rep, $off)",
                &[
                    ("$rid", Value::Int64(rid)),
                    ("$rep", Value::Text(&f.replay_id)),
                    ("$off", Value::Int(f.offset_ms.max(0))),
                ],
            )?;
            w.execute(
                "INSERT INTO jobs(rid, created) VALUES($rid, $now)",
                &[("$rid", Value::Int64(rid)), ("$now", Value::Int64(now))],
            )?;
            tx.commit()?;
            rid
        };

        let mime = if f.image_mime.is_empty() {
            "image/webp"
        } else {
            f.image_mime.as_str()
        };
        let kf_res = self.put_keyframe(
            &mut st,
            &month,
            rid,
            &[
                ("$rid", Value::Int64(rid)),
                ("$mime", Value::Text(mime)),
                ("$w", Value::Int(f.width)),
                ("$h", Value::Int(f.height)),
                ("$data", Value::Blob(&f.image)),
            ],
        );
        if let Err(e) = kf_res {
            let before = st.deleted.len();
            let _ = self.delete_rows_locked(&mut st, &[rid]);
            st.deleted.truncate(before);
            return Err(e);
        }
        Ok(id)
    }

    pub fn delete_replay_frames(&self, replay_id: &str) -> Result<usize, StoreError> {
        if replay_id.trim().is_empty() {
            return Ok(0);
        }
        crate::backup::restore::note_removed(&self.home, crate::backup::restore::REPLAY, Some(replay_id));
        let (n, notice) = {
            let mut st = self.wl.lock();
            st.check_open()?;
            let mut rids = Vec::new();
            {
                let mut stmt = st
                    .w()?
                    .prepare("SELECT rid FROM replay_frames WHERE replay_id=$r")?;
                stmt.bind_named("$r", Value::Text(replay_id))?;
                while stmt.step()? {
                    rids.push(stmt.get_i64(0)?);
                }
            }
            let mut n = self.delete_rows_locked(&mut st, &rids);
            if matches!(n, Ok(_) | Err(StoreError::ImagesLeft { .. }))
                && let Err(e) = Self::migrate_fts(st.w()?)
            {
                n = Err(e);
            }
            if let Ok(n) = n
                && n > 0
            {
                Log::info(&format!("replay deleted: {n} replay frames removed"));
            }
            let notice = take_notice_locked(&mut st, "replay", None, None, None);
            (n, notice)
        };
        self.raise(notice);
        n
    }

    pub fn add_audio_capture(&self, c: &NewAudioCapture) -> Result<String, StoreError> {
        let mut st = self.wl.lock();
        st.check_open()?;
        throw_if_fenced(&mut st, c.ts, c.duration_ms.max(0), Some(&c.app), None)?;
        if !c.fg_app.is_empty() && !c.fg_app.eq_ignore_ascii_case(&c.app) {
            throw_if_fenced(&mut st, c.ts, c.duration_ms.max(0), Some(&c.fg_app), None)?;
        }
        let id = Ids::new('a', c.ts);
        let ts = c.ts.timestamp_millis();
        let app_lc = c.app.to_lowercase();
        let now = Utc::now().timestamp_millis();

        let w = st.w()?;
        let tx = Self::begin_write(w)?;
        let rid = w
            .query_scalar_i64(
                "INSERT INTO captures(id, ts, kind, app, app_lc, exe, title, text, source, language, monitor, width, height, dhash, duration_ms, state, has_keyframe, keep_keyframe, kf_month, fg_app)
                 VALUES($id, $ts, 1, $app, $applc, '', '', $text, $src, $lang, -1, 0, 0, 0, $dur, 1, 0, 0, NULL, $fgapp) RETURNING rid",
                &[
                    ("$id", Value::Text(&id)),
                    ("$ts", Value::Int64(ts)),
                    ("$app", Value::Text(&c.app)),
                    ("$fgapp", Value::Text(&c.fg_app)),
                    ("$applc", Value::Text(&app_lc)),
                    ("$text", Value::Text(&c.text)),
                    ("$src", Value::Text(&c.source)),
                    ("$lang", Value::Text(&c.language)),
                    ("$dur", Value::Int(c.duration_ms)),
                ],
            )?
            .ok_or_else(|| StoreError::InvalidArgument("INSERT RETURNING rid failed".to_string()))?;
        Self::write_fts(w, rid, "", &c.app, Some(&c.text))?;
        if !c.text.trim().is_empty() {
            w.execute(
                "INSERT INTO jobs(rid, created) VALUES($rid, $now)",
                &[("$rid", Value::Int64(rid)), ("$now", Value::Int64(now))],
            )?;
        }
        tx.commit()?;
        self.rows.fetch_add(1, Ordering::Relaxed);
        Ok(id)
    }

    const BAD_IMAGE_LEASES: i64 = 30;

    pub(crate) fn raise(&self, notice: Option<PurgeNotice>) {
        let Some(notice) = notice else {
            return;
        };
        let callbacks: Vec<PurgeListener> = self
            .listeners
            .lock()
            .expect("listeners")
            .iter()
            .map(|(_, cb)| cb.clone())
            .collect();
        for cb in callbacks {
            if catch_unwind(AssertUnwindSafe(|| cb(&notice))).is_err() {
                Log::warn("purge listener failed");
            }
        }
    }

    pub fn checkpoint(&self) -> Result<(), StoreError> {
        self.end_snapshot();
        let st = self.enter_write_priority();
        st.check_open()?;
        checkpoint_locked(&st);
        Ok(())
    }

    pub fn checkpoint_timeout(&self, timeout: Duration) -> Result<bool, StoreError> {
        self.end_snapshot();
        self.priority_waiters.fetch_add(1, Ordering::AcqRel);
        let guard = self.wl.try_lock_for(timeout);
        self.priority_waiters.fetch_sub(1, Ordering::AcqRel);
        let Some(st) = guard else {
            return Ok(false);
        };
        st.check_open()?;
        checkpoint_locked(&st);
        Ok(true)
    }

    fn token_chars(tok: &str) -> usize {
        tok.chars()
            .map(|c| if is_own_word(c) { UNSPACED_CHAR_WEIGHT } else { 1 })
            .sum::<usize>()
            .min(TOKEN_WEIGHT_CHARS)
    }

    pub fn append_audit(&self, e: &AuditEntry) -> Result<(), StoreError> {
        let st = self.wl.lock();
        st.w()?.execute(
            "INSERT INTO audit(ts, pipe, pid, image, verb, count, sha) VALUES($ts, $p, $pid, $img, $v, $n, $sha)",
            &[
                ("$ts", Value::Int64(e.ts.timestamp_millis())),
                ("$p", Value::Text(&e.pipe)),
                ("$pid", Value::Int(e.client_pid)),
                ("$img", Value::Text(&e.client_image)),
                ("$v", Value::Text(&e.verb)),
                ("$n", Value::Int(e.result_count)),
                ("$sha", Value::Text(&e.query_sha256)),
            ],
        )?;
        Ok(())
    }

    pub fn read_audit(&self, limit: i32) -> Result<Vec<AuditEntry>, StoreError> {
        let limit = limit.clamp(1, 10_000);
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        let mut stmt = r.prepare(
            "SELECT ts, pipe, pid, image, verb, count, sha FROM audit ORDER BY seq DESC LIMIT $n",
        )?;
        stmt.bind_named("$n", Value::Int(limit))?;
        let mut list = Vec::new();
        while stmt.step()? {
            list.push(AuditEntry {
                ts: ms_to_utc(stmt.get_i64(0)?),
                pipe: stmt.get_string(1)?,
                client_pid: stmt.get_i32(2)?,
                client_image: stmt.get_string(3)?,
                verb: stmt.get_string(4)?,
                result_count: stmt.get_i32(5)?,
                query_sha256: stmt.get_string(6)?,
            });
        }
        Ok(list)
    }

    pub fn take_backlog_query_plan_for_test(&self) -> Result<String, StoreError> {
        self.query_plan_for_test(TAKE_BACKLOG_SQL)
    }

    pub fn take_pending_query_plan_for_test(&self) -> Result<String, StoreError> {
        self.query_plan_for_test(TAKE_PENDING_SQL)
    }

    fn query_plan_for_test(&self, sql: &str) -> Result<String, StoreError> {
        let st = self.wl.lock();
        let mut stmt = st.w()?.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
        let mut out = String::new();
        while stmt.step()? {
            out.push_str(&stmt.get_string(3)?);
            out.push('\n');
        }
        Ok(out)
    }

    pub fn keyframe_count_for_test(&self) -> Result<i64, StoreError> {
        let mut st = self.wl.lock();
        let mut n = 0i64;
        for m in self.kf_months() {
            if let Some(c) = self.kf_conn(&mut st, &m, false)? {
                n += c
                    .query_scalar_i64("SELECT count(*) FROM kf", &[])?
                    .unwrap_or(0);
            }
        }
        Ok(n)
    }

    pub fn delete_row_keep_image_for_test(&self, id: &str) -> Result<(), StoreError> {
        let mut st = self.wl.lock();
        st.orphans_swept = false;
        let w = st.w()?;
        let Some(rid) = rid_of(w, id)? else {
            return Ok(());
        };
        w.execute(
            "DELETE FROM vectors WHERE rid=$r",
            &[("$r", Value::Int64(rid))],
        )?;
        w.execute(
            "DELETE FROM jobs WHERE rid=$r",
            &[("$r", Value::Int64(rid))],
        )?;
        w.execute(
            "DELETE FROM captures WHERE rid=$r",
            &[("$r", Value::Int64(rid))],
        )?;
        let (rows, vectors) = Self::count_rows(w)?;
        self.rows.store(rows, Ordering::Relaxed);
        self.vectors.store(vectors, Ordering::Relaxed);
        self.index.remove(rid);
        Ok(())
    }

    pub fn exec_month_for_test(&self, month: &str, sql: &str) -> Result<(), StoreError> {
        let mut st = self.wl.lock();
        let kc = self
            .kf_conn(&mut st, month, false)?
            .ok_or_else(|| StoreError::InvalidArgument(format!("month {month} not found")))?;
        kc.exec_batch(sql)?;
        Ok(())
    }

    pub fn query_month_i64_for_test(
        &self,
        month: &str,
        sql: &str,
    ) -> Result<Option<i64>, StoreError> {
        let mut st = self.wl.lock();
        let kc = self
            .kf_conn(&mut st, month, false)?
            .ok_or_else(|| StoreError::InvalidArgument(format!("month {month} not found")))?;
        Ok(kc.query_scalar_i64(sql, &[])?)
    }

    pub fn release_free_pages_paused_for_test(&self, month: &str) -> Result<bool, StoreError> {
        self.priority_waiters.store(1, Ordering::Release);
        let res = {
            let mut st = self.wl.lock();
            self.release_free_pages_one_locked(&mut st, month, true)
        };
        self.priority_waiters.store(0, Ordering::Release);
        res
    }

    pub fn delete_all_files(&self) {
        self.close_for_purge_all();
        let _wl = self.wl.lock();
        let _rl = self.rl.lock().expect("rl");
        Self::delete_files(&self.home);
    }

    pub fn close_for_purge_all(&self) {
        // PRIVACY: notify all RAM caches and exporters of a full purge before closing and deleting store files.
        self.raise(Some(PurgeNotice {
            reason: "all".to_string(),
            ids: Vec::new(),
            from: Some(DateTime::<Utc>::MIN_UTC),
            to: Some(Utc::now()),
            newest: None,
            scope: None,
        }));
        // LOCK: purge_gate comes before wl; the flag makes a running bulk purge stop at its next slice and report its rows as deleted, so this wait is short.
        self.closing_for_purge_all.store(true, Ordering::Release);
        let _gate = self.purge_gate.lock().unwrap_or_else(|e| e.into_inner());
        self.end_snapshot();
        // LOCK: always acquire wl before rl; never acquire rl before wl.
        let mut st = self.wl.lock();
        let mut rl = self.rl.lock().expect("rl");
        self.close_locked(&mut st, &mut rl);
    }

    pub fn delete_files(home: &Path) {
        if let Err(e) = crate::backup::restore::discard(home) {
            Log::error_err("restore folder delete failed", &e.to_string());
        }
        let db = DataPaths::store_db(home);
        for p in db_trio(&db) {
            if p.exists()
                && let Err(e) = fs::remove_file(&p)
            {
                Log::error_err("store file delete failed", &e.to_string());
            }
        }
        let kf_dir = DataPaths::keyframes_dir(home);
        if let Ok(entries) = fs::read_dir(&kf_dir) {
            for entry in entries.flatten() {
                if let Err(e) = fs::remove_file(entry.path()) {
                    Log::error_err("keyframe file delete failed", &e.to_string());
                }
            }
        }
    }

    pub fn close(&self) {
        // LOCK: purge_gate comes before wl, so a purge that gives wl back between slices finishes before the store closes.
        let _gate = self.purge_gate.lock().unwrap_or_else(|e| e.into_inner());
        self.end_snapshot();
        // LOCK: always acquire wl before rl; never acquire rl before wl.
        let mut st = self.wl.lock();
        let mut rl = self.rl.lock().expect("rl");
        self.close_locked(&mut st, &mut rl);
    }

    fn close_locked(&self, st: &mut WriteState, rl: &mut Option<Connection>) {
        if st.disposed {
            return;
        }
        st.disposed = true;
        if let Some(ref w) = st.w {
            let _ = w.exec_batch("PRAGMA wal_checkpoint(TRUNCATE)");
        }
        Self::abort_rebuild_locked(st, None);
        let mut clean = st.orphans_swept && !st.sweep_open;
        for (_, c) in st.kf.drain() {
            clean &= c.exec_batch("PRAGMA wal_checkpoint(TRUNCATE)").is_ok();
            drop(c);
        }
        if clean
            && let Some(ref w) = st.w
            && self.mark_keyframes_clean(w).is_ok()
        {
            let _ = w.exec_batch("PRAGMA wal_checkpoint(TRUNCATE)");
        }
        {
            let mut vl = self.vl.lock().expect("vl");
            *vl = None;
        }
        *rl = None;
        st.w = None;
        self.index.clear();
        st.inflight.clear();
        st.outdated_jobs.clear();
    }
}

impl Drop for EncryptedStore {
    fn drop(&mut self) {
        self.close();
    }
}

pub(crate) fn ms_to_utc(ms: i64) -> DateTime<Utc> {
    Utc.timestamp_millis_opt(ms)
        .single()
        .unwrap_or(DateTime::<Utc>::UNIX_EPOCH)
}

pub(crate) fn key_connection(conn: &Connection, key: &[u8]) -> Result<(), StoreError> {
    let mut hex = Zeroizing::new(String::with_capacity(key.len() * 2 + 16));
    hex.push_str("PRAGMA key=\"x'");
    for &b in key {
        let _ = write!(&mut *hex, "{b:02X}");
    }
    hex.push_str("'\"");
    conn.exec_batch("PRAGMA cipher='sqlcipher'")?;
    conn.exec_batch("PRAGMA legacy=4")?;
    conn.exec_batch_sensitive(&hex)?;
    Ok(())
}

pub(crate) fn wal_path(p: &Path) -> PathBuf {
    let mut os = p.as_os_str().to_os_string();
    os.push("-wal");
    PathBuf::from(os)
}

pub(crate) fn shm_path(p: &Path) -> PathBuf {
    let mut os = p.as_os_str().to_os_string();
    os.push("-shm");
    PathBuf::from(os)
}

pub(crate) fn db_trio(p: &Path) -> [PathBuf; 3] {
    [p.to_path_buf(), wal_path(p), shm_path(p)]
}

pub(crate) fn in_list(rids: &[i64]) -> String {
    let mut out = String::with_capacity(rids.len() * 6);
    for (i, &r) in rids.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(&mut out, "{r}");
    }
    out
}

fn keep_first<T, E: Into<StoreError>>(first: &mut Option<StoreError>, res: Result<T, E>) {
    if let Err(e) = res {
        let e = e.into();
        Log::warn_err("store cleanup step", &e.to_string());
        first.get_or_insert(e);
    }
}

pub(crate) fn stops_maintenance(e: &StoreError) -> bool {
    matches!(e, StoreError::Cancelled | StoreError::Disposed)
}

pub(crate) fn checkpoint_locked(st: &WriteState) {
    if let Some(ref w) = st.w
        && let Err(e) = w.exec_batch("PRAGMA wal_checkpoint(TRUNCATE)")
    {
        Log::warn_err("checkpoint failed", &e.to_string());
    }
    for c in st.kf.values() {
        if let Err(e) = c.exec_batch("PRAGMA wal_checkpoint(TRUNCATE)") {
            Log::warn_err("keyframe checkpoint failed", &e.to_string());
        }
    }
}

pub(crate) fn take_notice_locked(
    st: &mut WriteState,
    reason: &str,
    from: Option<DateTime<Utc>>,
    to: Option<DateTime<Utc>>,
    scope: Option<String>,
) -> Option<PurgeNotice> {
    let window = matches!((from, to), (Some(f), Some(t)) if t > f);
    if st.deleted.is_empty() && !window && scope.is_none() {
        return None;
    }
    let newest = st.deleted.iter().map(|(_, ts)| *ts).max().map(ms_to_utc);
    let ids: Vec<String> = st.deleted.drain(..).map(|(id, _)| id).collect();
    Some(PurgeNotice {
        reason: reason.to_string(),
        ids,
        from: if window { from } else { None },
        to: if window { to } else { None },
        newest,
        scope,
    })
}

fn rollback_leftover(c: &Connection) {
    if !c.is_autocommit() {
        match c.exec_batch("ROLLBACK") {
            Ok(()) => Log::warn("store: rolled back a transaction left open by an earlier error"),
            Err(e) => Log::warn_err(
                "store: rollback of a leftover transaction failed",
                &e.to_string(),
            ),
        }
    }
}

pub(crate) fn read_space(w: &Connection) -> Result<Option<EmbeddingInfo>, StoreError> {
    let Some(s) = w.query_scalar_string("SELECT v FROM meta WHERE k='space'", &[])? else {
        return Ok(None);
    };
    let parts: Vec<&str> = s.split('\n').collect();
    if (parts.len() == 3 || parts.len() == 4)
        && let Ok(dim) = parts[2].parse::<i32>()
    {
        let text_revision = parts
            .get(3)
            .copied()
            .filter(|v| !v.is_empty())
            .map(str::to_string);
        return Ok(Some(EmbeddingInfo {
            model_id: parts[0].to_string(),
            revision: parts[1].to_string(),
            dim,
            text_revision,
            text_only: false,
        }));
    }
    Ok(None)
}

fn write_space(w: &Connection, info: &EmbeddingInfo) -> Result<(), StoreError> {
    let v = match info.text_revision.as_deref().filter(|s| !s.is_empty()) {
        Some(tr) => format!("{}\n{}\n{}\n{tr}", info.model_id, info.revision, info.dim),
        None => format!("{}\n{}\n{}", info.model_id, info.revision, info.dim),
    };
    w.execute(
        "INSERT INTO meta(k, v) VALUES('space', $v) ON CONFLICT(k) DO UPDATE SET v=excluded.v",
        &[("$v", Value::Text(&v))],
    )?;
    Ok(())
}

fn rid_of(w: &Connection, id: &str) -> Result<Option<i64>, StoreError> {
    Ok(w.query_scalar_i64(
        "SELECT rid FROM captures WHERE id=$id",
        &[("$id", Value::Text(id))],
    )?)
}

fn upper_bound_ms(scope: &PurgeScope, from: DateTime<Utc>, to: DateTime<Utc>) -> i64 {
    if scope.kind == "last" && (to - from) >= ChronoDuration::seconds(1) {
        i64::MAX
    } else {
        to.timestamp_millis()
    }
}

fn fence_locked(st: &mut WriteState, scope: &PurgeScope) {
    let now = Utc::now();
    let mono = (st.mono_ms)();
    let life = EncryptedStore::FENCE_LIFETIME_MS;
    st.fences.retain(|&(_, _, set_at)| mono - set_at < life);
    st.scope_fences
        .retain(|(_, _, _, _, set_at)| mono - set_at < life);

    if scope.kind == "app"
        && let Some(ref app) = scope.app
    {
        let a = app.trim().to_lowercase();
        if !a.is_empty() {
            let b = if let Some(stripped) = a.strip_suffix(".exe") {
                stripped.to_string()
            } else {
                format!("{a}.exe")
            };
            st.scope_fences
                .push(("app".to_string(), a, b, now.timestamp_millis(), mono));
            return;
        }
    }
    if scope.kind == "site" {
        let site = EncryptedStore::normalize_site(scope.site.as_deref());
        if !site.is_empty() {
            st.scope_fences.push((
                "site".to_string(),
                site.clone(),
                site,
                now.timestamp_millis(),
                mono,
            ));
            return;
        }
    }
    let Some(to) = scope.to else {
        return;
    };
    if scope.kind == "last" {
        st.fences.push((i64::MIN, to.timestamp_millis(), mono));
    } else if scope.kind == "range"
        && let Some(from) = scope.from
        && to >= now - ChronoDuration::milliseconds(EncryptedStore::FENCE_SLACK_MS)
    {
        let end = to.min(now);
        if end > from {
            st.fences
                .push((from.timestamp_millis(), end.timestamp_millis(), mono));
        }
    }
}

fn throw_if_fenced(
    st: &mut WriteState,
    ts: DateTime<Utc>,
    duration_ms: i32,
    app: Option<&str>,
    site: Option<&str>,
) -> Result<(), StoreError> {
    if st.fences.is_empty() && st.scope_fences.is_empty() {
        return Ok(());
    }
    let mono = (st.mono_ms)();
    let life = EncryptedStore::FENCE_LIFETIME_MS;
    st.fences.retain(|&(_, _, set_at)| mono - set_at < life);
    st.scope_fences
        .retain(|(_, _, _, _, set_at)| mono - set_at < life);
    let t = ts.timestamp_millis();
    let end = t.saturating_add(i64::from(duration_ms));
    for &(from, to, _) in &st.fences {
        if t <= to && end >= from {
            return Err(StoreError::PurgedWindow(PurgedWindowError(ts)));
        }
    }
    if st.scope_fences.is_empty() {
        return Ok(());
    }
    let app_lc = app.unwrap_or("").to_lowercase();
    let site_n = EncryptedStore::normalize_site(site);
    for (kind, a, b, to, _) in &st.scope_fences {
        if t > *to {
            continue;
        }
        let hit = if kind == "app" {
            !app_lc.is_empty() && (app_lc == *a || app_lc == *b)
        } else {
            !site_n.is_empty() && site_n == *a
        };
        if hit {
            return Err(StoreError::PurgedWindow(PurgedWindowError(ts)));
        }
    }
    Ok(())
}

fn delete_history_containing_locked(w: &Connection, needles: &[String]) -> Result<(), StoreError> {
    if needles.is_empty() {
        return Ok(());
    }
    let needles_lc: Vec<String> = needles.iter().map(|n| n.to_lowercase()).collect();
    let mut drop_list = Vec::new();
    {
        let mut stmt = w.prepare("SELECT q FROM search_history")?;
        while stmt.step()? {
            let q = stmt.get_string(0)?;
            let q_lc = q.to_lowercase();
            if needles_lc.iter().any(|n| q_lc.contains(n.as_str())) {
                drop_list.push(q);
            }
        }
    }
    for q in drop_list {
        w.execute(
            "DELETE FROM search_history WHERE q=$q",
            &[("$q", Value::Text(&q))],
        )?;
    }
    Ok(())
}

fn read_meta(stmt: &Statement<'_>) -> Result<CaptureMeta, SqliteError> {
    Ok(CaptureMeta {
        id: stmt.get_string(0)?,
        ts: ms_to_utc(stmt.get_i64(1)?),
        kind: kind_of(stmt.get_i32(2)?),
        app: stmt.get_string(3)?,
        title: stmt.get_string(4)?,
        monitor: stmt.get_i32(5)?,
        duration_ms: stmt.get_i32(6)?,
        has_thumb: stmt.get_i32(7)? == 1,
        embedded: !stmt.is_null(8),
        site: stmt.get_string(9)?,
        replay_id: None,
        replay_offset_ms: None,
    })
}

fn safe_reason(reason: &str) -> String {
    if reason.is_empty() {
        return "no reason".to_string();
    }
    reason
        .chars()
        .filter(|&ch| ch.is_ascii_alphanumeric() || matches!(ch, ' ' | '-' | '_'))
        .take(40)
        .collect()
}

fn to_floats(blob: &[u8]) -> Vec<f32> {
    let mut out = Vec::with_capacity(blob.len() / 4);
    for chunk in blob.as_chunks::<4>().0 {
        out.push(f32::from_le_bytes(*chunk));
    }
    out
}

fn to_bytes(v: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(v.len() * 4);
    for &x in v {
        out.extend_from_slice(&x.to_le_bytes());
    }
    out
}

fn normalize(v: &[f32]) -> Vec<f32> {
    let mut r = v.to_vec();
    let mut n = 0.0f64;
    for &x in &r {
        n += f64::from(x) * f64::from(x);
    }
    if n > 0.0 {
        let inv = (1.0 / n.sqrt()) as f32;
        for x in &mut r {
            *x *= inv;
        }
    }
    r
}

fn is_unspaced_script(c: char) -> bool {
    matches!(
        c as u32,
        0x0E00..=0x0EFF
            | 0x1780..=0x17FF
            | 0x3005..=0x3007
            | 0x3041..=0x30FF
            | 0x3131..=0x318E
            | 0x31F0..=0x31FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFF66..=0xFF9F
            | 0x20000..=0x3FFFF
    )
}

fn is_unspaced_mark(c: char) -> bool {
    matches!(
        c as u32,
        0x0E31
            | 0x0E34..=0x0E3A
            | 0x0E47..=0x0E4E
            | 0x0EB1
            | 0x0EB4..=0x0EBC
            | 0x0EC8..=0x0ECE
            | 0x17B4..=0x17D3
            | 0x17DD
            | 0x3099..=0x309A
    )
}

fn is_emoji(c: char) -> bool {
    matches!(
        c as u32,
        0x231A..=0x231B
            | 0x23E9..=0x23FA
            | 0x2600..=0x27BF
            | 0x2B05..=0x2B07
            | 0x2B1B..=0x2B1C
            | 0x2B50
            | 0x2B55
            | 0x1F000..=0x1FAFF
    )
}

fn is_emoji_joiner(c: char) -> bool {
    matches!(c, '\u{200D}' | '\u{FE0E}' | '\u{FE0F}')
}

fn is_own_word(c: char) -> bool {
    is_unspaced_script(c) || is_emoji(c)
}

fn has_width_or_jamo_form(c: char) -> bool {
    matches!(c as u32, 0x1100..=0x11FF | 0xFF01..=0xFFEE)
}

fn fold_width(s: &str) -> Cow<'_, str> {
    if !s.contains(has_width_or_jamo_form) {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find(has_width_or_jamo_form) {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let end = rest.find(|c| !has_width_or_jamo_form(c)).unwrap_or(rest.len());
        out.push_str(&crate::win32::compatibility_form(&rest[..end]));
        rest = &rest[end..];
    }
    out.push_str(rest);
    Cow::Owned(out)
}

fn fts_text(s: &str) -> Cow<'_, str> {
    let s = fold_width(s);
    if !s.chars().any(|c| {
        matches!(c, 'đ' | 'Đ') || is_own_word(c) || is_word_joiner(c) || fold_arabic(c) != c
    }) {
        return s;
    }
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    let mut prev: Option<bool> = None;
    for c in s.chars().filter(|&c| !is_word_joiner(c)) {
        let alone = is_own_word(c);
        if prev.is_some_and(|p| p || alone) {
            out.push(' ');
        }
        out.push(match c {
            'đ' | 'Đ' => 'd',
            _ if is_unspaced_mark(c) || is_emoji(c) => {
                char::from_u32(MARK_WORD_BASE + c as u32).expect("private use character")
            }
            _ => fold_arabic(c),
        });
        prev = Some(alone);
    }
    Cow::Owned(out)
}

fn is_token_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || is_unicode_mark(c) || is_unspaced_mark(c) || is_emoji(c) || is_indic_sign(c)
}

fn is_indic_sign(c: char) -> bool {
    matches!(c as u32, 0x0900..=0x0DFF) && matches!(c as u32 & 0x7F, 0x3C | 0x4D)
}

fn is_word_joiner(c: char) -> bool {
    matches!(c, '\u{200C}' | '\u{200D}')
}

fn fold_arabic(c: char) -> char {
    match c {
        '\u{0649}' | '\u{06CC}' => '\u{064A}',
        '\u{06A9}' => '\u{0643}',
        _ => c,
    }
}

fn is_unicode_mark(c: char) -> bool {
    let u = c as u32;
    matches!(
        u,
        0x0300..=0x036F
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x20D0..=0x20FF
            | 0xFE20..=0xFE2F
    )
}

fn exe_file_name(path: &str) -> String {
    path.rsplit(['\\', '/']).next().unwrap_or_default().trim().to_string()
}
