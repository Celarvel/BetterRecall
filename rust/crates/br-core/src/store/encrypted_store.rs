// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Encrypted store: `store.db` plus `keyframes\YYYY-MM.db`, SQLite3MultipleCiphers with the
//! SQLCipher scheme (`legacy=4`) and a raw 256-bit key, WAL, `secure_delete=ON`.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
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
const FTS_SPLIT_REV: &str = "2";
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

    pub(crate) fn open_encrypted(
        &self,
        path: &Path,
        incremental_vacuum: bool,
    ) -> Result<Connection, StoreError> {
        let conn = Connection::open(path)?;
        key_connection(&conn, (self.key_fn)()?.as_slice())?;

        let _ = conn.query_scalar_i64("SELECT count(*) FROM sqlite_master", &[])?;
        if incremental_vacuum {
            conn.exec_batch("PRAGMA auto_vacuum=INCREMENTAL")?;
        }
        conn.exec_batch("PRAGMA journal_mode=WAL")?;
        conn.exec_batch("PRAGMA secure_delete=ON")?;
        conn.exec_batch("PRAGMA synchronous=NORMAL")?;
        conn.busy_timeout(5000)?;
        Ok(conn)
    }

    fn open_main(&self) -> Result<(), StoreError> {
        let path = DataPaths::store_db(&self.home);
        let w = self.open_encrypted(&path, false)?;
        // PRIVACY: a history of a newer version is left exactly as it is, so the check comes before the first write.
        if let Err(e) = index_version::check(&w, self.app_index) {
            w.set_no_checkpoint_on_close()?;
            return Err(e);
        }
        Self::make_tables(&w, win32::free_disk_bytes(&self.home))?;

        let r = self.open_encrypted(&path, false)?;
        r.exec_batch("PRAGMA query_only=ON")?;
        r.exec_batch("PRAGMA cache_size=-8192")?;

        let rv = self.open_encrypted(&path, false)?;
        rv.exec_batch("PRAGMA query_only=ON")?;
        rv.exec_batch("PRAGMA cache_size=-16384")?;

        let space = read_space(&w)?;
        let (rows, vectors) = Self::count_rows(&w)?;
        self.rows.store(rows, Ordering::Relaxed);
        self.vectors.store(vectors, Ordering::Relaxed);
        let clean = self.take_keyframes_clean(&w)?;
        let mut st = self.wl.lock();
        st.space = space;
        st.orphans_swept = clean;
        st.w = Some(w);
        *self.rl.lock().expect("rl") = Some(r);
        *self.vl.lock().expect("vl") = Some(rv);
        self.load_index_locked(&st)?;
        Ok(())
    }

    pub(crate) fn make_tables(w: &Connection, free: Option<i64>) -> Result<(), StoreError> {
        w.exec_batch(
            "CREATE TABLE IF NOT EXISTS meta(k TEXT PRIMARY KEY, v TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS captures(
               rid INTEGER PRIMARY KEY,
               id TEXT NOT NULL UNIQUE,
               ts INTEGER NOT NULL,
               kind INTEGER NOT NULL,
               app TEXT NOT NULL,
               app_lc TEXT NOT NULL,
               exe TEXT NOT NULL,
               title TEXT NOT NULL,
               text TEXT,
               source TEXT,
               language TEXT,
               monitor INTEGER NOT NULL,
               width INTEGER NOT NULL,
               height INTEGER NOT NULL,
               dhash INTEGER NOT NULL,
               duration_ms INTEGER NOT NULL,
               state INTEGER NOT NULL,
               has_keyframe INTEGER NOT NULL,
               keep_keyframe INTEGER NOT NULL,
               kf_month TEXT);
             CREATE INDEX IF NOT EXISTS ix_captures_state_ts ON captures(state, ts);
             CREATE INDEX IF NOT EXISTS ix_captures_ts ON captures(ts);
             CREATE INDEX IF NOT EXISTS ix_captures_app ON captures(app_lc, ts);
             CREATE INDEX IF NOT EXISTS ix_captures_month ON captures(kf_month);
             CREATE TABLE IF NOT EXISTS vectors(
               rid INTEGER PRIMARY KEY,
               model_id TEXT NOT NULL,
               revision TEXT NOT NULL,
               dim INTEGER NOT NULL,
               vec BLOB NOT NULL,
               bin BLOB NOT NULL);
             CREATE TABLE IF NOT EXISTS jobs(rid INTEGER PRIMARY KEY, created INTEGER NOT NULL);
             CREATE VIRTUAL TABLE IF NOT EXISTS fts USING fts5(title, app, text, tokenize='unicode61 remove_diacritics 2');
             CREATE TABLE IF NOT EXISTS audit(
               seq INTEGER PRIMARY KEY,
               ts INTEGER NOT NULL,
               pipe TEXT NOT NULL,
               pid INTEGER NOT NULL,
               image TEXT NOT NULL,
               verb TEXT NOT NULL,
               count INTEGER NOT NULL,
               sha TEXT NOT NULL);
             CREATE INDEX IF NOT EXISTS ix_audit_ts ON audit(ts);",
        )?;
        w.exec_batch("INSERT OR IGNORE INTO meta(k, v) VALUES('schema', '1')")?;
        Self::migrate(w, free)
    }

    fn migrate(w: &Connection, free: Option<i64>) -> Result<(), StoreError> {
        let mut cols = HashSet::new();
        {
            let mut stmt = w.prepare("SELECT name FROM pragma_table_info('captures')")?;
            while stmt.step()? {
                cols.insert(stmt.get_string(0)?);
            }
        }
        if !cols.contains("site") {
            w.exec_batch("ALTER TABLE captures ADD COLUMN site TEXT NOT NULL DEFAULT ''")?;
        }
        if !cols.contains("ocr_rev") {
            w.exec_batch("ALTER TABLE captures ADD COLUMN ocr_rev TEXT")?;
        }
        if !cols.contains("fg_app") {
            w.exec_batch("ALTER TABLE captures ADD COLUMN fg_app TEXT NOT NULL DEFAULT ''")?;
        }
        if !cols.contains("gave_up") {
            w.exec_batch("ALTER TABLE captures ADD COLUMN gave_up INTEGER")?;
        }
        Self::migrate_storage(w, &cols)?;
        w.exec_batch(
            "CREATE INDEX IF NOT EXISTS ix_captures_site ON captures(site, ts);
             CREATE TABLE IF NOT EXISTS search_history(q TEXT PRIMARY KEY, ts INTEGER NOT NULL);
             CREATE INDEX IF NOT EXISTS ix_history_ts ON search_history(ts);
             UPDATE meta SET v='2' WHERE k='schema' AND v='1';",
        )?;
        w.exec_batch(
            "CREATE TABLE IF NOT EXISTS replay_frames(rid INTEGER PRIMARY KEY, replay_id TEXT NOT NULL, offset_ms INTEGER NOT NULL);
             CREATE INDEX IF NOT EXISTS ix_replay_frames_replay ON replay_frames(replay_id);
             CREATE INDEX IF NOT EXISTS ix_vectors_dim ON vectors(dim);",
        )?;
        Self::migrate_chats(w)?;
        Self::migrate_pause_spans(w)?;
        Self::migrate_replay_ocr_rev(w)?;
        Self::migrate_fts_split(w)?;
        Self::migrate_side_index(w, free)?;
        // PRIVACY: a full disk must not keep the store closed; the flag stays missing, so the next maintenance or delete tries again.
        if !Self::has_purge_left(w)?
            && let Err(e) = Self::migrate_fts(w)
        {
            Log::warn_err("text index: deleted words not removed yet", &e.to_string());
        }
        Ok(())
    }

    // PRIVACY: fts_queue holds row numbers only. The triggers live in the file, so rows an older version writes are queued for this index too.
    fn migrate_fts_split(w: &Connection) -> Result<(), StoreError> {
        w.exec_batch(
            "CREATE TABLE IF NOT EXISTS fts_queue(rid INTEGER PRIMARY KEY);
             CREATE TRIGGER IF NOT EXISTS captures_fts_added AFTER INSERT ON captures WHEN new.state = 1
             BEGIN INSERT OR IGNORE INTO fts_queue(rid) VALUES(new.rid); END;
             CREATE TRIGGER IF NOT EXISTS captures_fts_changed AFTER UPDATE OF state, text ON captures WHEN new.state = 1
             BEGIN INSERT OR IGNORE INTO fts_queue(rid) VALUES(new.rid); END;",
        )?;
        if w.query_scalar_string("SELECT v FROM meta WHERE k='fts_split'", &[])?
            .as_deref()
            == Some(FTS_SPLIT_REV)
        {
            return Ok(());
        }
        let tx = Self::begin_write(w)?;
        w.exec_batch("INSERT OR IGNORE INTO fts_queue(rid) SELECT rid FROM captures WHERE state = 1")?;
        w.execute(
            "INSERT OR REPLACE INTO meta(k, v) VALUES('fts_split', $v)",
            &[("$v", Value::Text(FTS_SPLIT_REV))],
        )?;
        tx.commit()?;
        Ok(())
    }

    fn write_fts(
        w: &Connection,
        rid: i64,
        title: &str,
        app: &str,
        text: Option<&str>,
    ) -> Result<(), StoreError> {
        let text = text.map(fts_text);
        w.execute("DELETE FROM fts WHERE rowid=$rid", &[("$rid", Value::Int64(rid))])?;
        w.execute(
            "INSERT INTO fts(rowid, title, app, text) VALUES($rid, $t, $a, $x)",
            &[
                ("$rid", Value::Int64(rid)),
                ("$t", Value::Text(&fts_text(title))),
                ("$a", Value::Text(&fts_text(app))),
                ("$x", text.as_deref().into()),
            ],
        )?;
        w.execute("DELETE FROM fts_queue WHERE rid=$rid", &[("$rid", Value::Int64(rid))])?;
        Ok(())
    }

    pub fn text_index_backlog(&self) -> Result<i64, StoreError> {
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        Ok(r.query_scalar_i64("SELECT count(*) FROM fts_queue", &[])?.unwrap_or(0))
    }

    pub fn rebuild_text_index(&self, budget: Duration) -> Result<bool, StoreError> {
        if self.text_index_backlog()? == 0 {
            return Ok(true);
        }
        let started = Instant::now();
        loop {
            if self.maintenance_slice(None, |st| Self::rebuild_fts_batch_locked(st.w()?))? {
                Log::info("text index: all captures use the current word splitting");
                return Ok(true);
            }
            if started.elapsed() >= budget {
                return Ok(false);
            }
            thread::sleep(FTS_REBUILD_PAUSE);
        }
    }

    // LOCK: The writer lock is held for about FTS_REBUILD_SLICE per batch so capture never waits long.
    fn rebuild_fts_batch_locked(w: &Connection) -> Result<bool, StoreError> {
        let started = Instant::now();
        let mut rows = Vec::new();
        {
            let mut stmt = w.prepare(
                "SELECT q.rid, c.title, c.app, c.text FROM fts_queue q
                 LEFT JOIN captures c ON c.rid = q.rid AND c.state = 1
                 ORDER BY q.rid DESC LIMIT $n",
            )?;
            stmt.bind_named("$n", Value::Int64(FTS_REBUILD_ROWS as i64))?;
            while stmt.step()? {
                rows.push((
                    stmt.get_i64(0)?,
                    stmt.get_opt_string(1)?,
                    stmt.get_opt_string(2)?,
                    stmt.get_opt_string(3)?,
                ));
            }
        }
        let last_batch = rows.len() < FTS_REBUILD_ROWS;
        let total = rows.len();
        let mut done = 0usize;
        let tx = Self::begin_write(w)?;
        for (rid, title, app, text) in rows {
            let title = title.unwrap_or_default();
            let app = app.unwrap_or_default();
            let changed = [Some(title.as_str()), Some(app.as_str()), text.as_deref()]
                .into_iter()
                .flatten()
                .any(|s| matches!(fts_text(s), Cow::Owned(_)));
            if changed {
                Self::write_fts(w, rid, &title, &app, text.as_deref())?;
            } else {
                w.execute("DELETE FROM fts_queue WHERE rid=$rid", &[("$rid", Value::Int64(rid))])?;
            }
            done += 1;
            if started.elapsed() >= FTS_REBUILD_SLICE {
                break;
            }
        }
        tx.commit()?;
        Ok(last_batch && done == total)
    }

    fn migrate_replay_ocr_rev(w: &Connection) -> Result<(), StoreError> {
        if w.query_scalar_string("SELECT v FROM meta WHERE k='replay_ocr_rev'", &[])?
            .is_some()
        {
            return Ok(());
        }
        let tx = Self::begin_write(w)?;
        w.execute(
            "UPDATE captures SET ocr_rev=$rev
             WHERE rid IN (SELECT rid FROM replay_frames) AND kind = 2 AND ocr_rev IS NULL",
            &[("$rev", Value::Text(br_contracts::ocr_models::UNREAD_OCR_REV))],
        )?;
        w.exec_batch("INSERT OR REPLACE INTO meta(k, v) VALUES('replay_ocr_rev', '1')")?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn migrate_fts(w: &Connection) -> Result<(), StoreError> {
        if w.query_scalar_string("SELECT v FROM meta WHERE k='fts_secure_delete'", &[])?
            .is_some()
        {
            return Ok(());
        }
        w.exec_batch("INSERT INTO fts(fts, rank) VALUES('secure-delete', 1)")?;
        w.exec_batch("INSERT INTO fts(fts) VALUES('optimize')")?;
        w.exec_batch("INSERT OR REPLACE INTO meta(k, v) VALUES('fts_secure_delete', '1')")?;
        w.exec_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
        Ok(())
    }

    pub(crate) fn kf_conn<'a>(
        &self,
        st: &'a mut WriteState,
        month: &str,
        create: bool,
    ) -> Result<Option<&'a Connection>, StoreError> {
        if !is_month(month) {
            return if create { Err(StoreError::InvalidArgument("not a month".to_string())) } else { Ok(None) };
        }
        if !st.kf.contains_key(month) {
            let path = self.kf_path(month);
            let exists = path.exists();
            if !create && !exists {
                return Ok(None);
            }
            let c = match self.open_month(&path, !exists) {
                Err(e) if exists => {
                    if !self.make_month_usable(st, month, &e, create) {
                        return Err(e);
                    }
                    self.open_month(&path, !path.exists())?
                }
                c => c?,
            };
            st.kf.insert(month.to_string(), c);
        }
        Ok(st.kf.get(month))
    }

    fn open_month(&self, path: &Path, new: bool) -> Result<Connection, StoreError> {
        let c = self.open_encrypted(path, new)?;
        Self::make_image_table(&c)?;
        Ok(c)
    }

    pub(crate) fn make_image_table(c: &Connection) -> Result<(), StoreError> {
        c.exec_batch(
            "CREATE TABLE IF NOT EXISTS kf(rid INTEGER PRIMARY KEY, mime TEXT NOT NULL, width INTEGER NOT NULL, height INTEGER NOT NULL, data BLOB NOT NULL)",
        )?;
        Ok(())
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

    fn in_space(space: &Option<EmbeddingInfo>, model: &str, revision: &str) -> bool {
        space
            .as_ref()
            .is_some_and(|s| s.model_id == model && s.revision == revision)
    }

    pub fn ensure_embedding_space(&self, info: &EmbeddingInfo) -> Result<(), StoreError> {
        self.enter_space(info, None)
    }

    pub(crate) fn enter_space(&self, info: &EmbeddingInfo, version: Option<i32>) -> Result<(), StoreError> {
        self.change_space(info, version)?;
        self.other_index.store(false, Ordering::Release);
        Ok(())
    }

    fn change_space(&self, info: &EmbeddingInfo, version: Option<i32>) -> Result<(), StoreError> {
        if info.dim <= 0 || info.dim > 8192 {
            return Err(StoreError::InvalidArgument("Bad dim.".to_string()));
        }
        while self.shorten_vectors_ahead(info)? {
            thread::sleep(FTS_REBUILD_PAUSE);
        }
        let mut st = self.wl.lock();
        st.check_open()?;
        let old = st.space.clone();
        let raised = match version {
            Some(v) => index_version::read(st.w()?)?.is_some_and(|h| v > h),
            None => false,
        };
        if let Some(ref old_space) = old
            && old_space.model_id == info.model_id
            && old_space.revision == info.revision
        {
            if let Some(v) = version {
                index_version::write(st.w()?, v)?;
            }
            if info.dim < old_space.dim {
                while Self::truncate_vectors(st.w()?, info.dim)? > 0 {}
                Log::info(&format!("vectors shortened to {}-d", info.dim));
            }
            let stopped_at = Self::shorten_target(st.w()?, info)?;
            if info.dim > old_space.dim || stopped_at.is_some_and(|d| d < info.dim) {
                Self::queue_short_vectors(st.w()?, info)?;
            }
            if info.dim != old_space.dim || info.text_revision != old_space.text_revision {
                write_space(st.w()?, info)?;
                st.space = Some(info.clone());
                if info.dim != old_space.dim {
                    Log::info(&format!("embedding dim {} -> {}", old_space.dim, info.dim));
                }
            }
            if stopped_at.is_some() {
                Self::forget_shorten_target(st.w()?)?;
            }
            if info.dim < old_space.dim {
                let _rl = self.rl.lock().expect("rl");
                self.load_index_locked(&st)?;
            }
            return Ok(());
        }

        if old.is_none() {
            let other = st
                .w()?
                .query_scalar_i64(
                    "SELECT count(*) FROM vecidx WHERE space IN (SELECT id FROM vecspaces WHERE model_id<>$m OR revision<>$r)",
                    &[
                        ("$m", Value::Text(&info.model_id)),
                        ("$r", Value::Text(&info.revision)),
                    ],
                )?
                .unwrap_or(0);
            if other == 0 {
                let w = st.w()?;
                let tx = Self::begin_write(w)?;
                write_space(w, info)?;
                if let Some(v) = version {
                    index_version::write(w, v)?;
                }
                tx.commit()?;
                st.space = Some(info.clone());
                self.load_index_locked(&st)?;
                return Ok(());
            }
        }

        let text_compat = old.as_ref().is_some_and(|o| info.shares_text_tower(o));
        let now = Utc::now().timestamp_millis();
        let stopped_at = match old {
            Some(ref o) => Self::shorten_target(st.w()?, o)?,
            None => None,
        };
        {
            let w = st.w()?;
            let tx = Self::begin_write(w)?;
            write_space(w, info)?;
            if let Some(v) = version {
                index_version::write(w, v)?;
                if raised && old.as_ref().is_none_or(|o| is_own_model(&o.model_id)) {
                    index_version::plan_reindex(w)?;
                }
            }
            if text_compat
                && let Some(ref old_space) = old
            {
                let tr = info.text_revision.as_deref().unwrap_or("");
                if info.text_only {
                    w.execute(
                        "UPDATE vectors SET model_id=$m, revision=$r
                         WHERE (model_id=$om AND revision=$or) OR revision=$tr",
                        &[
                            ("$m", Value::Text(&info.model_id)),
                            ("$r", Value::Text(&info.revision)),
                            ("$om", Value::Text(&old_space.model_id)),
                            ("$or", Value::Text(&old_space.revision)),
                            ("$tr", Value::Text(tr)),
                        ],
                    )?;
                } else {
                    w.execute(
                        "UPDATE vectors SET model_id=$m, revision=$r
                         WHERE ((model_id=$om AND revision=$or) OR revision=$tr)
                           AND rid IN (SELECT rid FROM captures WHERE kind = 1 OR has_keyframe = 0)",
                        &[
                            ("$m", Value::Text(&info.model_id)),
                            ("$r", Value::Text(&info.revision)),
                            ("$om", Value::Text(&old_space.model_id)),
                            ("$or", Value::Text(&old_space.revision)),
                            ("$tr", Value::Text(tr)),
                        ],
                    )?;
                }
            }
            w.execute(
                "INSERT OR IGNORE INTO jobs(rid, created)
                 SELECT c.rid, $now FROM captures c LEFT JOIN vecidx v ON v.rid = c.rid
                 WHERE c.state = 1
                   AND v.rid IS NULL
                   AND ((c.kind IN (0, 2) AND c.has_keyframe = 1) OR (c.kind = 1 AND c.text IS NOT NULL AND c.text <> ''))",
                &[("$now", Value::Int64(now))],
            )?;
            tx.commit()?;
        }
        if stopped_at.is_some() {
            if text_compat {
                Self::queue_short_vectors(st.w()?, info)?;
            }
            Self::forget_shorten_target(st.w()?)?;
        }
        st.space = Some(info.clone());
        if text_compat {
            if info.text_only {
                Log::info("embedding model changed with identical text tower (Lite); existing vectors kept");
            } else {
                Log::info("embedding model changed with identical text tower; text vectors kept, image vectors await reindex");
            }
        } else {
            Log::info("embedding model changed, space updated; old-space rows await reindex");
        }
        let _rl = self.rl.lock().expect("rl");
        self.load_index_locked(&st)?;
        Ok(())
    }

    pub fn count_stale_vectors(&self) -> Result<i64, StoreError> {
        let space = {
            let st = self.wl.lock();
            st.check_open()?;
            st.space.clone()
        };
        let Some(info) = space else {
            return Ok(0);
        };
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        Ok(r.query_scalar_i64(
            &format!(
                "SELECT count(*) FROM vecidx v INDEXED BY ix_vecidx_space CROSS JOIN captures c ON c.rid = v.rid
             WHERE v.space IN (SELECT id FROM vecspaces WHERE model_id <> $m OR revision <> $r)
               AND +c.state = 1
               AND ((c.kind IN (0, 2) AND c.has_keyframe = 1) OR (c.kind = 1 AND c.text IS NOT NULL AND c.text <> '')){}",
                self.not_aside_sql(r, "c.")?
            ),
            &[
                ("$m", Value::Text(&info.model_id)),
                ("$r", Value::Text(&info.revision)),
            ],
        )?
        .unwrap_or(0))
    }

    pub fn count_switch_captures(&self, to_siglip: bool) -> Result<(i64, i64), StoreError> {
        {
            let st = self.wl.lock();
            st.check_open()?;
        }
        let cond = if to_siglip {
            "v.rid IS NULL OR lower(s.model_id) NOT LIKE '%siglip2%'"
        } else {
            "v.rid IS NULL OR lower(s.model_id) LIKE '%siglip2%'"
        };
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        let img_sql = format!(
            "SELECT count(*) FROM captures c INDEXED BY ix_captures_ocr
             LEFT JOIN vecidx v ON v.rid = c.rid LEFT JOIN vecspaces s ON s.id = v.space
             WHERE c.state = 1 AND c.kind IN (0, 2) AND c.has_keyframe = 1 AND ({cond})"
        );
        let txt_sql = format!(
            "SELECT count(*) FROM captures c
             LEFT JOIN vecidx v ON v.rid = c.rid LEFT JOIN vecspaces s ON s.id = v.space
             WHERE c.state = 1 AND c.kind = 1 AND c.text IS NOT NULL AND c.text <> '' AND ({cond})"
        );
        let images = r.query_scalar_i64(&img_sql, &[])?.unwrap_or(0);
        let text = r.query_scalar_i64(&txt_sql, &[])?.unwrap_or(0);
        Ok((images, text))
    }

    pub fn queue_stale_vectors(&self) -> Result<usize, StoreError> {
        let st = self.wl.lock();
        st.check_open()?;
        let Some(ref info) = st.space else {
            return Ok(0);
        };
        let now = Utc::now().timestamp_millis();
        let w = st.w()?;
        let tx = Self::begin_write(w)?;
        let n = w.execute(
            "INSERT OR IGNORE INTO jobs(rid, created)
             SELECT c.rid, $now FROM captures c LEFT JOIN vecidx v ON v.rid = c.rid
             WHERE c.state = 1
               AND (v.rid IS NULL OR v.space IN (SELECT id FROM vecspaces WHERE model_id <> $m OR revision <> $r))
               AND ((c.kind IN (0, 2) AND c.has_keyframe = 1) OR (c.kind = 1 AND c.text IS NOT NULL AND c.text <> ''))",
            &[
                ("$now", Value::Int64(now)),
                ("$m", Value::Text(&info.model_id)),
                ("$r", Value::Text(&info.revision)),
            ],
        )?;
        tx.commit()?;
        Ok(n)
    }

    pub fn count_stale_ocr(&self, cur: &str) -> Result<i64, StoreError> {
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        Self::count_stale_ocr_rows(r, cur, &self.not_aside_sql(r, "")?)
    }

    pub fn stale_ocr_batch(&self, cur: &str, limit: usize) -> Result<Vec<StaleOcrRow>, StoreError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        Self::stale_ocr_rows(r, cur, limit, &self.not_aside_sql(r, "")?)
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
                "SELECT kf_month, ocr_rev, {NO_TEXT} FROM captures
                 WHERE rid=$rid AND id=$id AND state=1 AND has_keyframe=1 AND kf_month IS NOT NULL"
            ))?;
            stmt.bind_all(&[("$rid", Value::Int64(rid)), ("$id", Value::Text(id))])?;
            if !stmt.step()? || !br_contracts::ocr_models::never_read(stmt.get_opt_string(1)?.as_deref(), stmt.get_i64(2)? != 0) {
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
                "UPDATE captures SET text=$text, ocr_rev=$rev WHERE rid=$rid",
                &[
                    ("$text", text_opt.into()),
                    ("$rev", Value::Text(ocr_rev)),
                    ("$rid", Value::Int64(rid)),
                ],
            )?;
            if state == 1 {
                Self::write_fts(w, rid, &title, &app, text_opt)?;
            }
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

    pub fn pending_embedding_count(&self) -> Result<i64, StoreError> {
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        Ok(r.query_scalar_i64("SELECT count(*) FROM jobs", &[])?
            .unwrap_or(0))
    }

    pub fn readable_embedding_count(&self) -> Result<i64, StoreError> {
        let now = self.boot_instant.elapsed().as_millis() as i64;
        let (skip, bad): (Vec<String>, Vec<i64>) = {
            let st = self.wl.lock();
            st.check_open()?;
            (
                st.unreadable_months.keys().cloned().collect(),
                st.inflight.iter().filter(|&(_, &at)| at > now).map(|(&rid, _)| rid).collect(),
            )
        };
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        let not_aside = self.not_aside_sql(r, "c.")?;
        if skip.is_empty() && bad.is_empty() && not_aside.is_empty() {
            drop(rl);
            return self.pending_embedding_count();
        }
        Ok(r.query_scalar_i64(
            &format!(
                "SELECT count(*) FROM jobs j JOIN captures c ON c.rid = j.rid
             WHERE (c.kf_month IS NULL OR c.kf_month NOT IN (SELECT value FROM json_each($skip)))
               AND j.rid NOT IN (SELECT value FROM json_each($bad)){not_aside}"
            ),
            &[
                ("$skip", Value::Text(&serde_json::to_string(&skip)?)),
                ("$bad", Value::Text(&serde_json::to_string(&bad)?)),
            ],
        )?
        .unwrap_or(0))
    }

    pub fn queue_vectorless_screens(&self) -> Result<usize, StoreError> {
        let mut rids = Vec::new();
        {
            let rl = self.rl.lock().expect("rl");
            let r = rl.as_ref().ok_or(StoreError::Disposed)?;
            let mut stmt = r.prepare(&format!(
                "SELECT rid FROM {OCR_ROWS}
                   AND NOT EXISTS(SELECT 1 FROM vecidx v WHERE v.rid = captures.rid)
                   AND NOT EXISTS(SELECT 1 FROM jobs j WHERE j.rid = captures.rid)"
            ))?;
            while stmt.step()? {
                rids.push(stmt.get_i64(0)?);
            }
        }
        let now = Utc::now().timestamp_millis();
        let mut n = 0;
        for chunk in rids.chunks(500) {
            let st = self.wl.lock();
            let w = st.w()?;
            let tx = Self::begin_write(w)?;
            n += w.execute(
                &format!(
                    "INSERT OR IGNORE INTO jobs(rid, created)
                     SELECT c.rid, $now FROM captures c
                     WHERE c.rid IN ({}) AND +c.state = 1 AND c.kind IN (0, 2) AND c.has_keyframe = 1 AND c.gave_up IS NULL
                       AND NOT EXISTS(SELECT 1 FROM vecidx v WHERE v.rid = c.rid)",
                    in_list(chunk)
                ),
                &[("$now", Value::Int64(now))],
            )?;
            tx.commit()?;
        }
        Ok(n)
    }

    fn queue_short_vectors(w: &Connection, info: &EmbeddingInfo) -> Result<(), StoreError> {
        let now = Utc::now().timestamp_millis();
        let tx = Self::begin_write(w)?;
        let n = w.execute(
            "INSERT OR IGNORE INTO jobs(rid, created)
             SELECT c.rid, $now FROM vecidx v CROSS JOIN captures c ON c.rid = v.rid
             WHERE +c.state = 1 AND v.dim < $d
               AND v.space = (SELECT id FROM vecspaces WHERE model_id = $m AND revision = $r)
               AND ((c.kind IN (0, 2) AND c.has_keyframe = 1) OR (c.kind = 1 AND c.text IS NOT NULL AND c.text <> ''))",
            &[
                ("$now", Value::Int64(now)),
                ("$m", Value::Text(&info.model_id)),
                ("$r", Value::Text(&info.revision)),
                ("$d", Value::Int(info.dim)),
            ],
        )?;
        tx.commit()?;
        Log::info(&format!(
            "{n} rows with shorter vectors queued for re-embedding at {}-d",
            info.dim
        ));
        Ok(())
    }

    // LOCK: rows are shortened in batches with wl free in between; the rest, written meanwhile, is done under the lock when the new size is saved. A stopped run goes on at the next start, since the saved size is still the old one.
    fn shorten_vectors_ahead(&self, info: &EmbeddingInfo) -> Result<bool, StoreError> {
        let st = self.wl.lock();
        st.check_open()?;
        let shorter = st.space.as_ref().is_some_and(|s| {
            s.model_id == info.model_id && s.revision == info.revision && info.dim < s.dim
        });
        if !shorter {
            return Ok(false);
        }
        Self::keep_shorten_target(st.w()?, info)?;
        Ok(Self::truncate_vectors(st.w()?, info.dim)? as i64 == TRUNCATE_BATCH_ROWS)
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
                    "INSERT INTO captures(id, ts, kind, app, app_lc, exe, title, text, monitor, width, height, dhash, duration_ms, state, has_keyframe, keep_keyframe, kf_month, site, change_pct, is_switch, ocr_rev)
                     VALUES($id, $ts, 0, $app, $applc, $exe, $title, $text, $mon, $w, $h, $dh, 0, 0, 1, $keep, $month, $site, $chg, $sw, $ocr_rev) RETURNING rid",
                    &[
                        ("$site", Value::Text(&site)),
                        ("$text", text_opt.into()),
                        ("$chg", chg.into()),
                        ("$sw", sw.into()),
                        ("$ocr_rev", c.ocr_rev.as_deref().into()),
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

    fn is_leased(&self, st: &WriteState, rid: i64, now: i64) -> bool {
        let timeout = self.embedding_lease_timeout_ms.load(Ordering::Relaxed);
        st.inflight.get(&rid).is_some_and(|&at| now - at < timeout)
    }

    pub fn take_pending_embeddings(&self, max: usize) -> Result<Vec<PendingJob>, StoreError> {
        self.take_embeddings(max, false)
    }

    pub fn take_new_embeddings(&self, max: usize) -> Result<Vec<PendingJob>, StoreError> {
        self.take_embeddings(max, true)
    }

    fn take_embeddings(&self, max: usize, new_only: bool) -> Result<Vec<PendingJob>, StoreError> {
        if max == 0 {
            return Ok(Vec::new());
        }
        let mut st = self.wl.lock();
        st.check_open()?;
        let lease_now = self.boot_instant.elapsed().as_millis() as i64;
        let timeout = self.embedding_lease_timeout_ms.load(Ordering::Relaxed);
        st.inflight.retain(|_, &mut at| lease_now - at < timeout);

        let mut skip: Vec<String> = st
            .unreadable_months
            .iter()
            .filter(|&(_, &at)| lease_now - at < timeout / 2)
            .map(|(m, _)| m.clone())
            .collect();
        let mut seen = HashSet::new();
        let mut jobs = Vec::new();
        // PRIVACY: a job whose image is in a file set aside waits for the file. Ended here, the capture would be marked as one without an image, and the file would be deleted with it.
        let not_aside = self.not_aside_sql(st.w()?, "c.")?;
        while let Some(month) =
            self.take_readable(&mut st, max, new_only, lease_now, &skip, &not_aside, &mut seen, &mut jobs)?
        {
            skip.push(month);
        }
        Ok(jobs)
    }

    #[allow(clippy::too_many_arguments)]
    fn take_readable(
        &self,
        st: &mut WriteState,
        max: usize,
        new_only: bool,
        lease_now: i64,
        skip: &[String],
        not_aside: &str,
        seen: &mut HashSet<i64>,
        jobs: &mut Vec<PendingJob>,
    ) -> Result<Option<String>, StoreError> {
        let timeout = self.embedding_lease_timeout_ms.load(Ordering::Relaxed);
        let mut last_bad: Option<String> = None;
        let limit = (max + st.inflight.len()) as i64;
        let mut rows: Vec<JobRow> = Vec::new();
        Self::read_job_rows(st.w()?, &TAKE_PENDING_SQL.replace(" ORDER BY", &format!("{not_aside} ORDER BY")), limit, skip, &mut rows)?;
        let usable = rows
            .iter()
            .filter(|r| !self.is_leased(st, r.0, lease_now))
            .count();
        if usable < max && !new_only {
            Self::read_job_rows(st.w()?, &TAKE_BACKLOG_SQL.replace(" ORDER BY", &format!("{not_aside} ORDER BY")), limit, skip, &mut rows)?;
        }

        for (rid, id, kind, text, month, has_kf, fresh, near_dup) in rows {
            if jobs.len() >= max {
                break;
            }
            if self.is_leased(st, rid, lease_now) || !seen.insert(rid) {
                continue;
            }
            if kind == KIND_AUDIO {
                jobs.push(PendingJob {
                    id,
                    kind: CaptureKind::Audio,
                    image: None,
                    image_mime: None,
                    text: Some(text.unwrap_or_default()),
                    fresh,
                    near_dup: false,
                });
                st.inflight.insert(rid, lease_now);
                continue;
            }
            let mut whole_file = false;
            let img = match month.as_deref().filter(|_| has_kf) {
                Some(m) => {
                    whole_file = self.kf_conn(st, m, false).is_err();
                    self.read_job_image(st, m, rid)
                }
                None => Ok(None),
            };
            let (data, mime) = match img {
                Ok(Some(i)) => i,
                Ok(None) => {
                    if let Err(e) = self.fail_locked(st, rid, "keyframe missing", false) {
                        Log::warn_err("embedding job without its keyframe", &e.to_string());
                        st.inflight.insert(rid, lease_now);
                    } else {
                        st.w()?.execute(
                            "UPDATE captures SET has_keyframe=0 WHERE rid=$rid",
                            &[("$rid", Value::Int64(rid))],
                        )?;
                    }
                    continue;
                }
                Err(e) => {
                    let month = month.unwrap_or_default();
                    if !whole_file && !e.is_busy() {
                        st.inflight.insert(rid, lease_now + (Self::BAD_IMAGE_LEASES - 1) * timeout);
                        if last_bad.as_ref() != Some(&month) {
                            Log::warn_err("an image cannot be read, its embedding waits", &e.to_string());
                            last_bad = Some(month);
                            continue;
                        }
                    } else {
                        st.inflight.insert(rid, lease_now);
                    }
                    if st.unreadable_months.insert(month.clone(), lease_now).is_none() {
                        Log::warn_err(
                            &format!("keyframes of {month} cannot be read, their embeddings wait"),
                            &e.to_string(),
                        );
                    }
                    return Ok(Some(month));
                }
            };
            if let Some(ref m) = month {
                st.unreadable_months.remove(m);
                if last_bad.as_ref() == Some(m) {
                    last_bad = None;
                }
            }
            jobs.push(PendingJob {
                id,
                kind: kind_of(kind),
                image: Some(data),
                image_mime: Some(mime),
                text,
                fresh,
                near_dup,
            });
            st.inflight.insert(rid, lease_now);
        }
        Ok(None)
    }

    fn read_job_image(
        &self,
        st: &mut WriteState,
        month: &str,
        rid: i64,
    ) -> Result<Option<(Vec<u8>, String)>, StoreError> {
        let Some(kc) = self.kf_conn(st, month, false)? else {
            return Ok(None);
        };
        let mut stmt = kc.prepare("SELECT data, mime FROM kf WHERE rid=$rid")?;
        stmt.bind_named("$rid", Value::Int64(rid))?;
        if !stmt.step()? {
            return Ok(None);
        }
        Ok(Some((stmt.get_blob(0)?, stmt.get_string(1)?)))
    }

    // PRIVACY: an image that could not be deleted is left to the next maintenance sweep, which removes every image no row owns.
    pub(crate) fn delete_images_locked(
        &self,
        st: &mut WriteState,
        month: &str,
        rids: &[i64],
    ) -> Result<(), StoreError> {
        let res = self.kf_conn(st, month, false).and_then(|kc| {
            if let Some(kc) = kc {
                kc.exec_batch(&format!("DELETE FROM kf WHERE rid IN ({})", in_list(rids)))?;
            }
            Ok(())
        });
        if res.is_err() {
            st.orphans_swept = false;
        }
        res
    }

    fn read_job_rows(
        w: &Connection,
        sql: &str,
        limit: i64,
        skip: &[String],
        rows: &mut Vec<JobRow>,
    ) -> Result<(), StoreError> {
        let mut stmt = if skip.is_empty() {
            w.prepare(sql)?
        } else {
            let mut stmt = w.prepare(&sql.replace(
                "WHERE c.state",
                "WHERE (c.kf_month IS NULL OR c.kf_month NOT IN (SELECT value FROM json_each($skip))) AND c.state",
            ))?;
            stmt.bind_named("$skip", Value::Text(&serde_json::to_string(skip)?))?;
            stmt
        };
        stmt.bind_named("$n", Value::Int64(limit))?;
        while stmt.step()? {
            rows.push((
                stmt.get_i64(0)?,
                stmt.get_string(1)?,
                stmt.get_i32(2)?,
                stmt.get_opt_string(3)?,
                stmt.get_opt_string(4)?,
                stmt.get_i32(5)? == 1,
                stmt.get_i32(6)? == 1,
                is_near_duplicate(stmt.get_i32(2)?, stmt.get_opt_f64(7)?, stmt.get_opt_i32(8)?),
            ));
        }
        Ok(())
    }

    pub fn pending_new_count(&self) -> Result<i64, StoreError> {
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        Ok(r.query_scalar_i64(&format!("{PENDING_NEW_COUNT_SQL}{}", self.not_aside_sql(r, "c.")?), &[])?.unwrap_or(0))
    }

    #[doc(hidden)]
    pub fn seed_backlog_for_selftest(
        &self,
        count: usize,
        expected_home: &Path,
        image: &[u8],
        image_mime: &str,
    ) -> Result<usize, StoreError> {
        if self.home != expected_home {
            return Err(StoreError::InvalidArgument(
                "seed_backlog_for_selftest: store dir mismatch".to_string(),
            ));
        }
        if count == 0 {
            return Ok(0);
        }
        let mut st = self.wl.lock();
        st.check_open()?;
        let base_ts = Utc::now() - chrono::Duration::days(1);
        let ts_ms = base_ts.timestamp_millis();
        let month = Self::month_str(ts_ms);
        let now = Utc::now().timestamp_millis();
        let mut rids = Vec::with_capacity(count);
        {
            let w = st.w()?;
            let tx = Self::begin_write(w)?;
            let mut ins_cap = w.prepare(
                "INSERT INTO captures(id, ts, kind, app, app_lc, exe, title, text, monitor, width, height, dhash, duration_ms, state, has_keyframe, keep_keyframe, kf_month, site)
                 VALUES($id, $ts, 0, 'seed', 'seed', '', 'seed', 'backlog seed', 0, 16, 16, 0, 0, 1, 1, 1, $month, '') RETURNING rid",
            )?;
            let mut ins_job =
                w.prepare("INSERT INTO jobs(rid, created) VALUES($rid, $now)")?;
            for i in 0..count {
                let row_ts = ts_ms - i as i64;
                let id = format!("s_seed_{ts_ms}_{i:06}");
                ins_cap.reset()?;
                ins_cap.bind_all(&[
                    ("$id", Value::Text(&id)),
                    ("$ts", Value::Int64(row_ts)),
                    ("$month", Value::Text(&month)),
                ])?;
                if !ins_cap.step()? {
                    return Err(StoreError::InvalidArgument(
                        "seed INSERT RETURNING rid failed".to_string(),
                    ));
                }
                let rid = ins_cap.get_i64(0)?;
                ins_job.reset()?;
                ins_job.bind_all(&[("$rid", Value::Int64(rid)), ("$now", Value::Int64(now))])?;
                ins_job.step()?;
                rids.push(rid);
            }
            drop(ins_job);
            drop(ins_cap);
            tx.commit()?;
            self.rows.fetch_add(count as i64, Ordering::Relaxed);
        }
        let mime = if image_mime.is_empty() {
            "image/webp"
        } else {
            image_mime
        };
        let kc = self
            .kf_conn(&mut st, &month, true)?
            .ok_or_else(|| StoreError::InvalidArgument("keyframe db missing".to_string()))?;
        let tx_kf = Self::begin_write(kc)?;
        {
            let mut ins_kf = kc.prepare(
                "INSERT OR REPLACE INTO kf(rid, mime, width, height, data) VALUES($rid, $mime, 16, 16, $data)",
            )?;
            for rid in rids {
                ins_kf.reset()?;
                ins_kf.bind_all(&[
                    ("$rid", Value::Int64(rid)),
                    ("$mime", Value::Text(mime)),
                    ("$data", Value::Blob(image)),
                ])?;
                ins_kf.step()?;
            }
        }
        tx_kf.commit()?;
        Ok(count)
    }

    #[doc(hidden)]
    pub fn count_screens_without_text_since_for_selftest(
        &self,
        since: DateTime<Utc>,
    ) -> Result<i64, StoreError> {
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        Ok(r.query_scalar_i64(
            "SELECT count(*) FROM captures WHERE kind=0 AND state=1 AND ts >= $ts AND text IS NULL",
            &[("$ts", Value::Int64(since.timestamp_millis()))],
        )?
        .unwrap_or(0))
    }

    pub fn set_embedding(
        &self,
        id: &str,
        vector: &[f32],
        info: &EmbeddingInfo,
    ) -> Result<(), StoreError> {
        if vector.len() != info.dim as usize || vector.is_empty() {
            return Err(StoreError::InvalidArgument(
                "Vector length must equal info.Dim.".to_string(),
            ));
        }
        let v = normalize(vector);
        let mut st = self.wl.lock();
        st.check_open()?;
        let row = {
            let mut stmt = st.w()?.prepare(
                "SELECT rid, state, kind, title, app, text, keep_keyframe, kf_month, ts, app_lc, site
                 FROM captures WHERE id=$id",
            )?;
            stmt.bind_named("$id", Value::Text(id))?;
            if !stmt.step()? {
                Log::debug("SetEmbedding for a row that no longer exists");
                return Ok(());
            }
            (
                stmt.get_i64(0)?,
                stmt.get_i32(1)?,
                stmt.get_i32(2)?,
                stmt.get_string(3)?,
                stmt.get_string(4)?,
                stmt.get_opt_string(5)?,
                stmt.get_i32(6)? == 1,
                stmt.get_opt_string(7)?,
                stmt.get_i64(8)?,
                stmt.get_string(9)?,
                stmt.get_string(10)?,
            )
        };
        let (rid, state, kind, title, app, text, keep, month, ts, app_lc, site) = row;
        if st.outdated_jobs.remove(&rid) {
            st.inflight.remove(&rid);
            return Ok(());
        }
        if state == STATE_FAILED {
            st.w()?.execute(
                "DELETE FROM jobs WHERE rid=$rid",
                &[("$rid", Value::Int64(rid))],
            )?;
            st.inflight.remove(&rid);
            return Ok(());
        }
        if st.space.is_none() {
            write_space(st.w()?, info)?;
            st.space = Some(info.clone());
        }
        let vb = to_bytes(&v);
        let bb = BinaryVectorIndex::sign_bits_bytes(&v);
        {
            let w = st.w()?;
            let tx = Self::begin_write(w)?;
            let had_vector = w
                .query_scalar_i64("SELECT 1 FROM vecidx WHERE rid=$rid", &[("$rid", Value::Int64(rid))])?
                .is_some();
            w.execute(
                "INSERT INTO vectors(rid, model_id, revision, dim, vec, bin) VALUES($rid, $m, $r, $d, $v, $b)
                 ON CONFLICT(rid) DO UPDATE SET model_id=excluded.model_id, revision=excluded.revision, dim=excluded.dim, vec=excluded.vec, bin=excluded.bin",
                &[
                    ("$rid", Value::Int64(rid)),
                    ("$m", Value::Text(&info.model_id)),
                    ("$r", Value::Text(&info.revision)),
                    ("$d", Value::Int(info.dim)),
                    ("$v", Value::Blob(&vb)),
                    ("$b", Value::Blob(&bb)),
                ],
            )?;
            w.execute(
                "DELETE FROM jobs WHERE rid=$rid",
                &[("$rid", Value::Int64(rid))],
            )?;
            if state == STATE_PENDING {
                w.execute(
                    "UPDATE captures SET state=1 WHERE rid=$rid",
                    &[("$rid", Value::Int64(rid))],
                )?;
                Self::write_fts(w, rid, &title, &app, text.as_deref())?;
            }
            if kind == KIND_SCREEN && !keep {
                w.execute(
                    "UPDATE captures SET has_keyframe=0 WHERE rid=$rid",
                    &[("$rid", Value::Int64(rid))],
                )?;
            }
            tx.commit()?;
            self.rows.fetch_add(i64::from(state == STATE_PENDING), Ordering::Relaxed);
            self.vectors.fetch_add(i64::from(!had_vector), Ordering::Relaxed);
        }
        st.inflight.remove(&rid);
        if kind == KIND_SCREEN
            && !keep
            && let Some(ref m) = month
            && let Err(e) = self.delete_images_locked(&mut st, m, &[rid])
        {
            Log::warn_err("keyframe delete after embedding", &e.to_string());
        }
        if Self::in_space(&st.space, &info.model_id, &info.revision) {
            self.index.upsert(rid, &v, ts, kind, &app_lc, &site);
        } else {
            self.index.remove(rid);
        }
        Ok(())
    }

    pub fn settle_without_vector(&self, id: &str) -> Result<(), StoreError> {
        self.settle(id, false)
    }

    pub fn settle_given_up(&self, id: &str) -> Result<(), StoreError> {
        self.settle(id, true)
    }

    fn settle(&self, id: &str, gave_up: bool) -> Result<(), StoreError> {
        let mut st = self.wl.lock();
        st.check_open()?;
        let row = {
            let mut stmt = st.w()?.prepare(
                "SELECT rid, state, title, app, text, kind, keep_keyframe, kf_month FROM captures WHERE id=$id",
            )?;
            stmt.bind_named("$id", Value::Text(id))?;
            if !stmt.step()? {
                return Ok(());
            }
            (
                stmt.get_i64(0)?,
                stmt.get_i32(1)?,
                stmt.get_string(2)?,
                stmt.get_string(3)?,
                stmt.get_opt_string(4)?,
                stmt.get_i32(5)? == KIND_SCREEN && stmt.get_i32(6)? == 0,
                stmt.get_opt_string(7)?,
            )
        };
        let (rid, state, title, app, text, drop_image, month) = row;
        if st.outdated_jobs.remove(&rid) {
            st.inflight.remove(&rid);
            return Ok(());
        }
        {
            let w = st.w()?;
            let tx = Self::begin_write(w)?;
            w.execute(
                "DELETE FROM jobs WHERE rid=$rid",
                &[("$rid", Value::Int64(rid))],
            )?;
            if state == STATE_PENDING {
                w.execute(
                    "UPDATE captures SET state=1 WHERE rid=$rid",
                    &[("$rid", Value::Int64(rid))],
                )?;
                Self::write_fts(w, rid, &title, &app, text.as_deref())?;
            }
            if drop_image {
                w.execute(
                    "UPDATE captures SET has_keyframe=0 WHERE rid=$rid",
                    &[("$rid", Value::Int64(rid))],
                )?;
            }
            if gave_up {
                w.execute(
                    "UPDATE captures SET gave_up=1 WHERE rid=$rid",
                    &[("$rid", Value::Int64(rid))],
                )?;
            }
            tx.commit()?;
            self.rows.fetch_add(i64::from(state == STATE_PENDING), Ordering::Relaxed);
        }
        st.inflight.remove(&rid);
        // PRIVACY: with "keep images" off the image goes once the screen is indexed, also when it has no text to embed.
        if drop_image
            && let Some(ref m) = month
            && let Err(e) = self.delete_images_locked(&mut st, m, &[rid])
        {
            Log::warn_err("keyframe delete without a vector", &e.to_string());
        }
        Ok(())
    }

    pub fn fail_embedding(&self, id: &str, reason: &str) -> Result<(), StoreError> {
        let mut st = self.wl.lock();
        st.check_open()?;
        let Some(rid) = rid_of(st.w()?, id)? else {
            return Ok(());
        };
        self.fail_locked(&mut st, rid, reason, false)
    }

    // PRIVACY: the sensitive-image check never finished for this screen, so it stays hidden (state 2); its image stays for the next check, also with "keep images" off.
    pub fn set_aside_unchecked(&self, id: &str, reason: &str) -> Result<(), StoreError> {
        let mut st = self.wl.lock();
        st.check_open()?;
        let Some(rid) = rid_of(st.w()?, id)? else {
            return Ok(());
        };
        self.fail_locked(&mut st, rid, reason, true)
    }

    pub fn requeue_set_aside(
        &self,
        before: Option<(i64, i64)>,
        max: usize,
    ) -> Result<Vec<SetAsideRow>, StoreError> {
        let st = self.wl.lock();
        st.check_open()?;
        let w = st.w()?;
        let (ts, rid) = before.unwrap_or((i64::MAX, i64::MAX));
        let mut rows = Vec::new();
        {
            let mut stmt = w.prepare(
                "SELECT rid, id, ts FROM captures INDEXED BY ix_captures_state_ts
                 WHERE state = 2 AND has_keyframe = 1 AND ts <= $ts AND (ts < $ts OR rid < $rid)
                 ORDER BY ts DESC, rid DESC LIMIT $n",
            )?;
            stmt.bind_all(&[
                ("$ts", Value::Int64(ts)),
                ("$rid", Value::Int64(rid)),
                ("$n", Value::Int64(max as i64)),
            ])?;
            while stmt.step()? {
                rows.push(SetAsideRow {
                    id: stmt.get_string(1)?,
                    at: (stmt.get_i64(2)?, stmt.get_i64(0)?),
                });
            }
        }
        if rows.is_empty() {
            return Ok(rows);
        }
        let list = in_list(&rows.iter().map(|r| r.at.1).collect::<Vec<_>>());
        let tx = Self::begin_write(w)?;
        w.execute(
            &format!("UPDATE captures SET state=0 WHERE state=2 AND rid IN ({list})"),
            &[],
        )?;
        w.execute(
            &format!("INSERT OR IGNORE INTO jobs(rid, created) SELECT rid, $now FROM captures WHERE rid IN ({list})"),
            &[("$now", Value::Int64(Utc::now().timestamp_millis()))],
        )?;
        tx.commit()?;
        Ok(rows)
    }

    fn fail_locked(
        &self,
        st: &mut WriteState,
        rid: i64,
        reason: &str,
        keep_image: bool,
    ) -> Result<(), StoreError> {
        let row = {
            let mut stmt = st.w()?.prepare(
                "SELECT state, kind, keep_keyframe, kf_month FROM captures WHERE rid=$rid",
            )?;
            stmt.bind_named("$rid", Value::Int64(rid))?;
            if !stmt.step()? {
                return Ok(());
            }
            (
                stmt.get_i32(0)?,
                stmt.get_i32(1)?,
                stmt.get_i32(2)? == 1,
                stmt.get_opt_string(3)?,
            )
        };
        let (state, kind, keep, month) = row;
        if st.outdated_jobs.remove(&rid) {
            st.inflight.remove(&rid);
            return Ok(());
        }
        let drop_image = state == STATE_PENDING && kind == KIND_SCREEN && !keep && !keep_image;
        {
            let w = st.w()?;
            let tx = Self::begin_write(w)?;
            w.execute(
                "DELETE FROM jobs WHERE rid=$rid",
                &[("$rid", Value::Int64(rid))],
            )?;
            if state == STATE_PENDING {
                w.execute(
                    "UPDATE captures SET state=2 WHERE rid=$rid",
                    &[("$rid", Value::Int64(rid))],
                )?;
            }
            if drop_image {
                w.execute(
                    "UPDATE captures SET has_keyframe=0 WHERE rid=$rid",
                    &[("$rid", Value::Int64(rid))],
                )?;
            }
            tx.commit()?;
        }
        st.inflight.remove(&rid);
        if drop_image
            && let Some(ref m) = month
            && let Err(e) = self.delete_images_locked(st, m, &[rid])
        {
            Log::warn_err("keyframe delete after a failed embedding", &e.to_string());
        }
        Log::info(&format!(
            "embedding failed for a row ({})",
            safe_reason(reason)
        ));
        Ok(())
    }

    pub fn drop_capture(&self, id: &str, reason: &str) -> Result<(), StoreError> {
        let (res, notice) = {
            let mut st = self.wl.lock();
            st.check_open()?;
            let Some(rid) = rid_of(st.w()?, id)? else {
                return Ok(());
            };
            let mut res = match self.delete_rows_locked(&mut st, &[rid]) {
                Err(e @ StoreError::ImagesLeft { .. }) => {
                    Log::warn_err("keyframe delete of a dropped capture", &e.to_string());
                    Ok(())
                }
                r => r.map(|_| ()),
            };
            if res.is_ok() {
                Log::info(&format!("capture dropped ({})", safe_reason(reason)));
                res = Self::migrate_fts(st.w()?);
            }
            let notice = take_notice_locked(&mut st, "drop", None, None, None);
            (res, notice)
        };
        self.raise(notice);
        res
    }

    pub(crate) fn delete_rows_locked(
        &self,
        st: &mut WriteState,
        rids: &[i64],
    ) -> Result<usize, StoreError> {
        self.delete_rows_skipping_locked(st, rids, &mut HashSet::new())
    }

    // LOCK: `stuck` holds the months whose image file failed once, and damaged files that could not be deleted; a delete in slices waits only once for each.
    fn delete_rows_skipping_locked(
        &self,
        st: &mut WriteState,
        rids: &[i64],
        stuck: &mut HashSet<String>,
    ) -> Result<usize, StoreError> {
        let mut total = 0usize;
        // PRIVACY: stays false when a step below fails, so the sweep looks for keyframes that were left behind.
        let swept = std::mem::replace(&mut st.orphans_swept, false);
        let mut images = 0usize;
        let mut reason = None;
        for chunk in rids.chunks(500) {
            let list = in_list(chunk);
            Self::delete_chats_citing_locked(st.w()?, chunk)?;
            let mut chunk_deleted = Vec::new();
            let mut visible = 0i64;
            {
                let mut stmt = st.w()?.prepare(&format!(
                    "SELECT id, ts, state FROM captures WHERE rid IN ({list})"
                ))?;
                while stmt.step()? {
                    chunk_deleted.push((stmt.get_string(0)?, stmt.get_i64(1)?));
                    visible += i64::from(stmt.get_i32(2)? == 1);
                }
            }
            let mut months: HashMap<String, Vec<i64>> = HashMap::new();
            {
                let mut stmt = st.w()?.prepare(&format!(
                    "SELECT rid, kf_month FROM captures WHERE rid IN ({list}) AND +kf_month IS NOT NULL"
                ))?;
                while stmt.step()? {
                    let rid = stmt.get_i64(0)?;
                    let m = stmt.get_string(1)?;
                    months.entry(m).or_default().push(rid);
                }
            }
            {
                let w = st.w()?;
                let tx = Self::begin_write(w)?;
                w.exec_batch(&format!("DELETE FROM fts WHERE rowid IN ({list})"))?;
                let vectors = w.execute(&format!("DELETE FROM vectors WHERE rid IN ({list})"), &[])?;
                w.exec_batch(&format!("DELETE FROM jobs WHERE rid IN ({list})"))?;
                w.exec_batch(&format!("DELETE FROM replay_frames WHERE rid IN ({list})"))?;
                total += w.execute(&format!("DELETE FROM captures WHERE rid IN ({list})"), &[])?;
                tx.commit()?;
                self.rows.fetch_sub(visible, Ordering::Relaxed);
                self.vectors.fetch_sub(vectors as i64, Ordering::Relaxed);
            }
            st.deleted.extend(chunk_deleted);
            for &rid in chunk {
                self.index.remove(rid);
                st.inflight.remove(&rid);
                st.outdated_jobs.remove(&rid);
            }
            for (m, l) in months {
                if stuck.contains(&m) {
                    images += l.len();
                    reason.get_or_insert_with(|| "image file in use".to_string());
                } else if let Err(e) = self.delete_images_locked(st, &m, &l) {
                    images += l.len();
                    reason.get_or_insert(e.to_string());
                    stuck.insert(m);
                }
            }
        }
        st.orphans_swept = swept && reason.is_none();
        if let Err(e) = self.drop_set_aside_without_rows(st) {
            Log::warn_err("damaged keyframe file not deleted, tried again later", &e.to_string());
        }
        match reason {
            Some(reason) => Err(StoreError::ImagesLeft {
                rows: total,
                images,
                unreadable: false,
                reason,
            }),
            None => Ok(total),
        }
    }

    // PRIVACY: for rows the store deletes on its own; images left behind are logged and go with the next orphan sweep.
    pub(crate) fn delete_expired_locked(
        &self,
        st: &mut WriteState,
        rids: &[i64],
        stuck: &mut HashSet<String>,
    ) -> Result<usize, StoreError> {
        match self.delete_rows_skipping_locked(st, rids, stuck) {
            Err(e @ StoreError::ImagesLeft { rows, .. }) => {
                Log::warn_err("deleted rows", &e.to_string());
                Ok(rows)
            }
            r => r,
        }
    }

    // PRIVACY: with secure-delete off, deleted words stay in the text index until migrate_fts has run optimize. The missing flag makes every purge, the next maintenance and the next open do that before anything reports success.
    pub(crate) fn fts_bulk_delete_on(&self, w: &Connection) -> Result<(), StoreError> {
        if w.query_scalar_string("SELECT v FROM meta WHERE k='fts_secure_delete'", &[])?
            .is_none()
        {
            return Ok(());
        }
        let need = Self::file_size(&DataPaths::store_db(&self.home));
        if win32::free_disk_bytes(&self.home).is_none_or(|free| free < need) {
            return Ok(());
        }
        let tx = Self::begin_write(w)?;
        w.exec_batch("DELETE FROM meta WHERE k='fts_secure_delete'")?;
        w.exec_batch("INSERT INTO fts(fts, rank) VALUES('secure-delete', 0)")?;
        tx.commit()?;
        Ok(())
    }

    // PRIVACY: the ids go into `gone`, not into st.deleted: while the write lock is free another delete would put them in its own notice, and a running export that holds them would not see a purge.
    fn delete_bulk(
        &self,
        batch: i64,
        gone: &mut Vec<(String, i64)>,
        mut stuck: HashSet<String>,
    ) -> Result<usize, StoreError> {
        let mut total = 0;
        let mut left = (0usize, None);
        loop {
            {
                let mut st = self.enter_write_priority();
                st.check_open()?;
                // PRIVACY: Delete all removes the files next, and purge_left still holds these rows should it fail.
                if self.closing_for_purge_all.load(Ordering::Acquire) {
                    return Ok(total + Self::count_purge_left(st.w()?, batch)?);
                }
                let slice = Self::purge_left(st.w()?, Some(batch), i64::MIN, BULK_SLICE_ROWS)?;
                if slice.is_empty() {
                    let kept: Vec<PathBuf> = stuck.iter().map(PathBuf::from).filter(|p| is_unreadable(p)).collect();
                    let mut unreadable = false;
                    if !kept.is_empty()
                        && let Err(e) = self.purge_set_aside_locked(&st, &kept)
                    {
                        unreadable = matches!(e, StoreError::ImagesUnreadable);
                        left.0 += usize::from(!unreadable);
                        left.1.get_or_insert(e.to_string());
                    }
                    return match left {
                        (images, Some(reason)) => Err(StoreError::ImagesLeft { rows: total, images, unreadable, reason }),
                        _ => Ok(total),
                    };
                }
                self.fts_bulk_delete_on(st.w()?)?;
                if let Some(e) = self.purge_set_aside_of_slice_locked(&mut st, &slice, &mut stuck)? {
                    left.0 += 1;
                    left.1.get_or_insert(e.to_string());
                }
                let before = st.deleted.len();
                let res = self.delete_rows_skipping_locked(&mut st, &slice, &mut stuck);
                gone.extend(st.deleted.drain(before..));
                match res {
                    Ok(n) => total += n,
                    Err(StoreError::ImagesLeft { rows, images, reason, .. }) => {
                        total += rows;
                        left.0 += images;
                        left.1.get_or_insert(reason);
                    }
                    Err(e) => return Err(e),
                }
                Self::forget_purge_left(st.w()?, &slice)?;
            }
            thread::sleep(FTS_REBUILD_PAUSE);
        }
    }

    // PRIVACY: runs before the rows of a slice go, because they are the only link to a damaged file set aside since the purge began. An error means that this file is neither deleted nor written down, so the rows must stay. An unreadable file is only noted in `stuck`: whether it can go is known after the last slice.
    fn purge_set_aside_of_slice_locked(
        &self,
        st: &mut WriteState,
        slice: &[i64],
        stuck: &mut HashSet<String>,
    ) -> Result<Option<StoreError>, StoreError> {
        self.set_damaged_months_aside(st, slice, stuck)?;
        let mut files = self.set_aside_with(st, slice)?;
        files.retain(|f| !stuck.contains(&*f.to_string_lossy()));
        stuck.extend(files.extract_if(.., |f| is_unreadable(f)).map(|f| f.to_string_lossy().into_owned()));
        if files.is_empty() {
            return Ok(None);
        }
        match self.purge_set_aside_locked(st, &files) {
            Err(e @ StoreError::Io(_)) => {
                stuck.extend(files.iter().map(|f| f.to_string_lossy().into_owned()));
                Ok(Some(e))
            }
            r => r.map(|()| None),
        }
    }

    // PRIVACY: a purge stopped by a crash or an error goes on at the next open and in every maintenance run. A slice that fails does not hold up the others. True means that the text index could not be cleaned.
    fn finish_stopped_purge(&self, cancel: Option<&AtomicBool>) -> bool {
        let mut after = i64::MIN;
        let mut total = 0;
        let mut words_failed = false;
        let mut failed = None;
        let mut gone = Vec::new();
        let mut stuck = HashSet::new();
        loop {
            // LOCK: purge_gate comes before wl; a running purge is not waited for, since the next maintenance run comes back here.
            let gate = match self.purge_gate.try_lock() {
                Ok(g) => g,
                Err(TryLockError::Poisoned(e)) => e.into_inner(),
                Err(TryLockError::WouldBlock) => break,
            };
            let mut slice = Vec::new();
            let res = self.maintenance_slice(cancel, |st| {
                slice = Self::purge_left(st.w()?, None, after, BULK_SLICE_ROWS)?;
                if !slice.is_empty() {
                    self.fts_bulk_delete_on(st.w()?)?;
                    self.purge_set_aside_of_slice_locked(st, &slice, &mut stuck)?;
                    let before = st.deleted.len();
                    let res = self.delete_expired_locked(st, &slice, &mut stuck);
                    gone.extend(st.deleted.drain(before..));
                    total += res?;
                    Self::forget_purge_left(st.w()?, &slice)?;
                }
                Ok(())
            });
            if let Err(e) = res {
                failed = Some(e);
            }
            let Some(&last) = slice.last() else {
                break;
            };
            after = last;
            drop(gate);
            thread::sleep(FTS_REBUILD_PAUSE);
        }
        if total > 0 {
            Log::info(&format!("stopped purge: {total} more rows removed"));
            let words = self.maintenance_slice(cancel, |st| {
                Self::migrate_fts(st.w()?)?;
                checkpoint_locked(st);
                Ok(())
            });
            words_failed = words.is_err();
            failed = words.err().or(failed);
        }
        if let Some(e) = failed.filter(|e| !matches!(e, StoreError::Cancelled)) {
            Log::error_err("stopped purge not finished", &e.to_string());
        }
        // PRIVACY: these rows belong to a purge of the user, so a running export that holds them is cancelled. While the store opens nobody listens yet; the ids then go with the next notice.
        let notice = {
            let mut st = self.wl.lock();
            if self.listeners.lock().expect("listeners").is_empty() {
                st.deleted.append(&mut gone);
                None
            } else {
                let others = std::mem::replace(&mut st.deleted, gone);
                let notice = take_notice_locked(&mut st, "purge", None, None, None);
                st.deleted = others;
                notice
            }
        };
        self.raise(notice);
        words_failed
    }

    fn scope_parts(c: &Connection, scope: &PurgeScope) -> Result<Vec<ScopePart>, StoreError> {
        let one = |sql: &'static str, params: Vec<(&'static str, ScopeValue)>| Ok(vec![(sql, params)]);
        match scope.kind.to_lowercase().as_str() {
            "last" | "range" => {
                let (Some(from), Some(to)) = (scope.from, scope.to) else {
                    return Err(StoreError::InvalidArgument(
                        "Range needs from and to.".to_string(),
                    ));
                };
                // PRIVACY: sound that began before the window and runs into it holds words spoken inside it.
                let from_ms = from.timestamp_millis();
                one(
                    "ts >= $near AND ts <= $to AND (ts >= $from OR (kind = 1 AND ts + duration_ms > $from))",
                    vec![
                        ("$near", ScopeValue::Int(from_ms.saturating_sub(LONGEST_SOUND_MS))),
                        ("$from", ScopeValue::Int(from_ms)),
                        ("$to", ScopeValue::Int(upper_bound_ms(scope, from, to))),
                    ],
                )
            }
            "app" => {
                let app_lc = scope.app.as_deref().unwrap_or("").trim().to_lowercase();
                if app_lc.is_empty() {
                    return Err(StoreError::InvalidArgument("App needed.".to_string()));
                }
                let app2 = if let Some(stripped) = app_lc.strip_suffix(".exe") {
                    stripped.to_string()
                } else {
                    format!("{app_lc}.exe")
                };
                let mut parts = vec![(
                    "app_lc IN ($app, $app2)",
                    vec![
                        ("$app", ScopeValue::Text(app_lc.clone())),
                        ("$app2", ScopeValue::Text(app2.clone())),
                    ],
                )];
                // PRIVACY: SQLite lower() changes ASCII letters only, so the front app of audio is compared in Rust.
                let mut stmt = c.prepare(
                    "SELECT DISTINCT fg_app FROM captures INDEXED BY ix_captures_fg_app WHERE kind = 1 AND fg_app <> ''",
                )?;
                while stmt.step()? {
                    let fg = stmt.get_string(0)?;
                    let fg_lc = fg.to_lowercase();
                    if fg_lc == app_lc || fg_lc == app2 {
                        parts.push((
                            "kind = 1 AND fg_app <> '' AND fg_app = $fg AND app_lc NOT IN ($app, $app2)",
                            vec![
                                ("$fg", ScopeValue::Text(fg)),
                                ("$app", ScopeValue::Text(app_lc.clone())),
                                ("$app2", ScopeValue::Text(app2.clone())),
                            ],
                        ));
                    }
                }
                Ok(parts)
            }
            "site" => {
                let site = scope.site.as_deref().unwrap_or("");
                if site.trim().is_empty() {
                    return Err(StoreError::InvalidArgument("Site needed.".to_string()));
                }
                one(
                    "site = $site",
                    vec![("$site", ScopeValue::Text(Self::normalize_site(Some(site))))],
                )
            }
            "id" => {
                let id = scope.id.as_deref().unwrap_or("").trim();
                if id.is_empty() {
                    return Err(StoreError::InvalidArgument("Id needed.".to_string()));
                }
                one("id = $id", vec![("$id", ScopeValue::Text(id.to_string()))])
            }
            "all" => one("1=1", Vec::new()),
            _ => Err(StoreError::InvalidArgument(
                "Unknown purge scope.".to_string(),
            )),
        }
    }

    fn select_scope(w: &Connection, scope: &PurgeScope) -> Result<Vec<i64>, StoreError> {
        let mut rids = Vec::new();
        for (cond, params) in Self::scope_parts(w, scope)? {
            let mut stmt = w.prepare(&format!("SELECT rid FROM captures WHERE {cond}"))?;
            for (name, v) in &params {
                stmt.bind_named(name, v.as_value())?;
            }
            while stmt.step()? {
                rids.push(stmt.get_i64(0)?);
            }
        }
        Ok(rids)
    }

    pub fn count_purge(&self, scope: &PurgeScope) -> Result<usize, StoreError> {
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        let mut n = 0;
        for (cond, params) in Self::scope_parts(r, scope)? {
            let params: Vec<(&str, Value<'_>)> =
                params.iter().map(|(name, v)| (*name, v.as_value())).collect();
            n += r
                .query_scalar_i64(&format!("SELECT count(*) FROM captures WHERE {cond}"), &params)?
                .unwrap_or(0);
        }
        Ok(n as usize)
    }

    // PRIVACY: install a purge fence and wipe matching search history, audit hashes, chats, and pause spans; a step that fails does not stop the next one. A purge in slices calls this before it gives the write lock back.
    fn fence_and_wipe_traces_locked(
        st: &mut WriteState,
        scope: &PurgeScope,
        wipe: bool,
        rows_gone: bool,
    ) -> Result<(), StoreError> {
        fence_locked(st, scope);
        if !wipe {
            return Ok(());
        }
        let mut failed = None;
        let w = st.w()?;
        if matches!(scope.kind.as_str(), "last" | "range")
            && let (Some(from), Some(to)) = (scope.from, scope.to)
        {
            let upper = upper_bound_ms(scope, from, to);
            let from_ms = from.timestamp_millis();
            let window = [("$from", Value::Int64(from_ms)), ("$to", Value::Int64(upper))];
            keep_first(
                &mut failed,
                w.execute("DELETE FROM search_history WHERE ts >= $from AND ts <= $to", &window),
            );
            keep_first(
                &mut failed,
                w.execute(
                    "UPDATE audit SET sha = '' WHERE verb = 'search' AND ts >= $from AND ts <= $to",
                    &window,
                ),
            );
            keep_first(&mut failed, Self::delete_chats_in_window_locked(w, from_ms, upper));
            keep_first(&mut failed, Self::delete_pause_spans_locked(w, from_ms, upper));
        }
        if matches!(scope.kind.as_str(), "app" | "site") {
            keep_first(
                &mut failed,
                delete_history_containing_locked(w, &Self::history_needles(scope)),
            );
        }
        // PRIVACY: rule variables can hold captured text and nothing says which capture it came from, so every delete by the user clears them all.
        if rows_gone || matches!(scope.kind.as_str(), "last" | "range" | "app" | "site") {
            keep_first(
                &mut failed,
                w.execute("DELETE FROM meta WHERE k = $k", &[("$k", Value::Text(GATE_VARS_META_KEY))]),
            );
        }
        failed.map_or(Ok(()), Err)
    }

    // LOCK: user_delete comes before purge_gate and wl. While it is held no delete by the user is between its first row and its notice.
    pub(crate) fn try_between_user_deletes(&self) -> Option<MutexGuard<'_, ()>> {
        match self.user_delete.try_lock() {
            Ok(g) => Some(g),
            Err(TryLockError::Poisoned(e)) => Some(e.into_inner()),
            Err(TryLockError::WouldBlock) => None,
        }
    }

    pub(crate) fn between_user_deletes(&self) -> MutexGuard<'_, ()> {
        self.user_delete.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn purge(&self, scope: &PurgeScope) -> Result<usize, StoreError> {
        crate::backup::restore::note_delete(&self.home, scope);
        let _user_delete = self.between_user_deletes();
        let gate = self.purge_gate.lock().unwrap_or_else(|e| e.into_inner());
        self.snapshot_gate.user_deletes();
        self.end_snapshot();
        let mut st = self.enter_write_priority();
        st.check_open()?;
        let rids = Self::select_scope(st.w()?, scope)?;
        self.set_damaged_months_aside(&mut st, &rids, &HashSet::new())?;
        let set_aside = self.set_aside_with(&st, &rids)?;
        let (mut failed, mut pending, mut images_left) = (None, None, None);
        let mut rows_done = true;
        let n;
        if rids.len() > BULK_DELETE_ROWS {
            keep_first(&mut failed, Self::fence_and_wipe_traces_locked(&mut st, scope, true, true));
            let batch = match Self::keep_purge_left(st.w()?, &rids) {
                Ok(b) => b,
                Err(e) => return Err(failed.unwrap_or(e)),
            };
            // PRIVACY: from here on the rows are written down to go, so a damaged file that holds their images goes now. A file that is set aside later is found by the slice that holds its rows.
            let (unreadable, damaged): (Vec<PathBuf>, Vec<PathBuf>) =
                set_aside.iter().cloned().partition(|f| is_unreadable(f));
            let mut stuck: HashSet<String> = unreadable.iter().map(|f| f.to_string_lossy().into_owned()).collect();
            if let Err(e) = self.purge_set_aside_locked(&st, &damaged) {
                if matches!(e, StoreError::Io(_)) {
                    stuck.extend(damaged.iter().map(|f| f.to_string_lossy().into_owned()));
                }
                images_left = Some(StoreError::ImagesLeft { rows: 0, images: 1, unreadable: false, reason: e.to_string() });
            }
            drop(st);
            let mut gone = Vec::new();
            let res = self.delete_bulk(batch, &mut gone, stuck);
            st = self.enter_write_priority();
            st.deleted.append(&mut gone);
            n = match res {
                Ok(n) => n,
                Err(StoreError::ImagesLeft { rows, images, unreadable, reason }) => {
                    let before = usize::from(images_left.is_some());
                    images_left = Some(StoreError::ImagesLeft { rows, images: images + before, unreadable, reason });
                    rows
                }
                Err(e) => {
                    Log::error_err("purge stopped, goes on in the next maintenance", &e.to_string());
                    rows_done = false;
                    pending = Some(StoreError::PurgePending);
                    // PRIVACY: the rows that are left go up to an hour later. Thumbnails, the replay ring and a running export must drop them now.
                    match st.w().and_then(|w| Self::purge_left_ids(w, batch)) {
                        Ok(ids) => st.deleted.extend(ids),
                        Err(e) => Log::warn_err("rows left of a stopped purge not read", &e.to_string()),
                    }
                    0
                }
            };
            if let Some(StoreError::ImagesLeft { rows, .. }) = &mut images_left {
                *rows = n;
            }
        } else {
            let before = st.deleted.len();
            n = match self.delete_rows_locked(&mut st, &rids) {
                Ok(n) => n,
                Err(e @ StoreError::ImagesLeft { rows, .. }) => {
                    images_left = Some(e);
                    rows
                }
                Err(e) => {
                    rows_done = false;
                    failed = Some(e);
                    st.deleted.len().saturating_sub(before)
                }
            };
            if (rows_done || n > 0)
                && let Err(e) = self.purge_set_aside_locked(&st, &set_aside)
            {
                let file = matches!(e, StoreError::ImagesUnreadable);
                if let Some(StoreError::ImagesLeft { images, unreadable, .. }) = &mut images_left {
                    *images += usize::from(!file);
                    *unreadable |= file;
                } else {
                    images_left = Some(StoreError::ImagesLeft {
                        rows: n,
                        images: usize::from(!file),
                        unreadable: file,
                        reason: e.to_string(),
                    });
                }
            }
            let wipe = !failed.as_ref().is_some_and(StoreError::is_busy);
            keep_first(&mut failed, Self::fence_and_wipe_traces_locked(&mut st, scope, wipe, n > 0));
        }
        if !self.closing_for_purge_all.load(Ordering::Acquire)
            && pending.is_none()
            && !failed.as_ref().is_some_and(StoreError::is_busy)
        {
            keep_first(&mut failed, st.w().and_then(Self::migrate_fts));
            checkpoint_locked(&st);
        }
        Log::info(&format!("purge ({}) removed {n} rows", scope.kind));
        let pending_rows = pending.is_some();
        let res = match failed.or(pending).or(images_left) {
            Some(e) => Err(e),
            None => Ok(n),
        };
        let notice = if rows_done || pending_rows || !st.deleted.is_empty() {
            let window = matches!(scope.kind.as_str(), "last" | "range");
            let notice_scope = if matches!(scope.kind.as_str(), "app" | "site") {
                Some(scope.kind.clone())
            } else {
                None
            };
            take_notice_locked(
                &mut st,
                "purge",
                if window { scope.from } else { None },
                if window { scope.to } else { None },
                notice_scope,
            )
        } else {
            None
        };
        // LOCK: drop write lock before calling self.raise(notice) so purge listeners cannot deadlock on wl.
        drop(st);
        drop(gate);
        self.raise(notice);
        res
    }

    pub fn clear_audit_query_hashes(&self, hashes: &[String]) -> Result<usize, StoreError> {
        if hashes.is_empty() {
            return Ok(0);
        }
        let st = self.wl.lock();
        st.check_open()?;
        let w = st.w()?;
        let mut n = 0usize;
        for h in hashes {
            n += w.execute(
                "UPDATE audit SET sha = '' WHERE verb = 'search' AND sha = $sha",
                &[("$sha", Value::Text(h))],
            )?;
        }
        if n > 0 {
            checkpoint_locked(&st);
        }
        Ok(n)
    }

    pub fn fence_up_to(&self, instant: DateTime<Utc>) -> Result<(), StoreError> {
        let mut st = self.wl.lock();
        st.check_open()?;
        let mono = (st.mono_ms)();
        st.fences.push((i64::MIN, instant.timestamp_millis(), mono));
        Ok(())
    }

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

    pub fn timeline(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        limit: i32,
    ) -> Result<Vec<CaptureMeta>, StoreError> {
        let limit = limit.clamp(1, 100_000);
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        let mut stmt = r.prepare(
            "SELECT c.id, c.ts, c.kind, c.app, c.title, c.monitor, c.duration_ms, c.has_keyframe, v.rid, c.site
             FROM captures c LEFT JOIN vecidx v ON v.rid = c.rid
             WHERE c.state = 1 AND c.ts >= $from AND c.ts < $to AND c.kind <> 2 ORDER BY c.ts DESC LIMIT $n",
        )?;
        stmt.bind_all(&[
            ("$from", Value::Int64(from.timestamp_millis())),
            ("$to", Value::Int64(to.timestamp_millis())),
            ("$n", Value::Int(limit)),
        ])?;
        let mut list = Vec::new();
        while stmt.step()? {
            list.push(read_meta(&stmt)?);
        }
        Ok(list)
    }

    pub fn timeline_counts(&self, starts: &[DateTime<Utc>]) -> Result<Vec<i64>, StoreError> {
        const BUCKET_MS: i64 = 15 * 60 * 1000;
        let starts: Vec<i64> = starts.iter().map(DateTime::timestamp_millis).collect();
        let mut counts = vec![0i64; starts.len().saturating_sub(1)];
        let (Some(&from), Some(&to)) = (starts.first(), starts.last()) else {
            return Ok(counts);
        };
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        let mut stmt = r.prepare(
            "SELECT MIN(ts), COUNT(*) FROM captures INDEXED BY ix_captures_facets
             WHERE state = 1 AND ts >= $from AND ts < $to AND kind <> 2 GROUP BY ts / $bucket",
        )?;
        stmt.bind_all(&[
            ("$from", Value::Int64(from)),
            ("$to", Value::Int64(to)),
            ("$bucket", Value::Int64(BUCKET_MS)),
        ])?;
        while stmt.step()? {
            let ts = stmt.get_i64(0)?;
            let day = starts.partition_point(|s| *s <= ts).saturating_sub(1);
            if let Some(n) = counts.get_mut(day) {
                *n += stmt.get_i64(1)?;
            }
        }
        Ok(counts)
    }

    pub fn latest(
        &self,
        limit: i32,
        max_response_bytes: usize,
    ) -> Result<SearchResponse, StoreError> {
        let sw = Instant::now();
        let limit = limit.clamp(1, 20);
        let mut hits = Vec::with_capacity(limit as usize);
        {
            let rl = self.rl.lock().expect("rl");
            let r = rl.as_ref().ok_or(StoreError::Disposed)?;
            let mut stmt = r.prepare(
                "SELECT c.id, c.ts, c.kind, c.app, c.title, c.text, c.has_keyframe, c.duration_ms, c.site, r.replay_id, r.offset_ms
                 FROM captures c LEFT JOIN replay_frames r ON r.rid = c.rid
                 WHERE c.state = 1 AND c.kind <> 2
                 ORDER BY c.ts DESC, c.rid DESC
                 LIMIT $n",
            )?;
            stmt.bind_named("$n", Value::Int(limit))?;
            while stmt.step()? {
                let id = stmt.get_string(0)?;
                let ts = stmt.get_i64(1)?;
                let kind_i = stmt.get_i32(2)?;
                let app = stmt.get_string(3)?;
                let title = stmt.get_string(4)?;
                let text = stmt.get_opt_string(5)?;
                let kf = stmt.get_i32(6)? == 1;
                let dur = stmt.get_i32(7)?;
                let site = stmt.get_string(8)?;
                let replay_id = stmt.get_opt_string(9)?;
                let replay_offset_ms = stmt.get_opt_i32(10)?;
                let audio = kind_i == KIND_AUDIO;
                let snippet = if audio {
                    Self::snippet(text.as_deref().unwrap_or(""), &[])
                } else {
                    Self::screen_snippet(&title, text.as_deref(), &[])
                };
                hits.push(SearchHit {
                    id,
                    ts: ms_to_utc(ts),
                    kind: kind_of(kind_i),
                    app,
                    title,
                    score: 0.0,
                    snippet,
                    has_thumb: kf && !audio,
                    duration_s: if audio {
                        Some((dur + 500) / 1000)
                    } else {
                        None
                    },
                    cosine: None,
                    text_match: false,
                    weak: false,
                    site,
                    replay_id,
                    replay_offset_ms,
                });
            }
        }
        let truncated = Self::trim_search_hits(
            &mut hits,
            sw.elapsed().as_millis() as i64,
            max_response_bytes,
        )?;
        hits.reverse();
        Ok(SearchResponse {
            count: hits.len() as i32,
            truncated,
            took_ms: sw.elapsed().as_millis() as i64,
            results: hits,
            degraded: None,
            has_more: truncated,
        })
    }

    pub(crate) fn trim_search_hits(
        hits: &mut Vec<SearchHit>,
        took_ms: i64,
        max_response_bytes: usize,
    ) -> Result<bool, StoreError> {
        if max_response_bytes == 0 {
            return Ok(false);
        }
        let empty = SearchResponse {
            count: 0,
            truncated: true,
            took_ms,
            results: Vec::new(),
            degraded: None,
            has_more: true,
        };
        let empty_len = CoreJson::to_string(&empty)?.len();
        let budget = (max_response_bytes as i64) - (empty_len as i64) - 64;
        let mut used = 0i64;
        let mut keep = 0usize;
        for h in hits.iter() {
            let size = CoreJson::to_string(h)?.len() as i64 + 1;
            if used + size > budget {
                break;
            }
            used += size;
            keep += 1;
        }
        if keep < hits.len() {
            hits.truncate(keep);
            return Ok(true);
        }
        Ok(false)
    }

    pub fn transcript(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        limit: i32,
    ) -> Result<Vec<br_contracts::mcp_tools::TranscriptLine>, StoreError> {
        let limit = limit.clamp(1, 100_000);
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        let mut stmt = r.prepare(
            "SELECT id, ts, source, duration_ms, text, language FROM captures
             WHERE state = 1 AND kind = $k AND ts >= $from AND ts < $to ORDER BY ts ASC LIMIT $n",
        )?;
        stmt.bind_all(&[
            ("$k", Value::Int(KIND_AUDIO)),
            ("$from", Value::Int64(from.timestamp_millis())),
            ("$to", Value::Int64(to.timestamp_millis())),
            ("$n", Value::Int(limit)),
        ])?;
        let mut list = Vec::new();
        while stmt.step()? {
            list.push(br_contracts::mcp_tools::TranscriptLine {
                id: stmt.get_string(0)?,
                ts: ms_to_utc(stmt.get_i64(1)?),
                source: stmt.get_opt_string(2)?.unwrap_or_default(),
                duration_ms: stmt.get_i32(3)?,
                text: stmt.get_opt_string(4)?.unwrap_or_default(),
                language: stmt.get_opt_string(5)?.unwrap_or_default(),
            });
        }
        Ok(list)
    }

    #[allow(clippy::type_complexity)]
    pub fn neighbors(
        &self,
        id: &str,
        n: i32,
    ) -> Result<Option<(Vec<CaptureMeta>, Vec<CaptureMeta>)>, StoreError> {
        let n = n.clamp(1, 100);
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        let mut stmt = r.prepare("SELECT ts, rid FROM captures WHERE id=$id AND state=1")?;
        stmt.bind_named("$id", Value::Text(id))?;
        if !stmt.step()? {
            return Ok(None);
        }
        let (ts, rid) = (stmt.get_i64(0)?, stmt.get_i64(1)?);
        drop(stmt);
        let side = |sql: &str| -> Result<Vec<CaptureMeta>, StoreError> {
            let mut stmt = r.prepare(sql)?;
            stmt.bind_all(&[
                ("$ts", Value::Int64(ts)),
                ("$rid", Value::Int64(rid)),
                ("$n", Value::Int(n)),
            ])?;
            let mut list = Vec::new();
            while stmt.step()? {
                list.push(read_meta(&stmt)?);
            }
            Ok(list)
        };
        let before = side(
            "SELECT c.id, c.ts, c.kind, c.app, c.title, c.monitor, c.duration_ms, c.has_keyframe, v.rid, c.site
             FROM captures c LEFT JOIN vecidx v ON v.rid = c.rid
             WHERE c.state = 1 AND c.kind <> 2 AND c.ts <= $ts AND (c.ts < $ts OR c.rid < $rid) ORDER BY c.ts DESC, c.rid DESC LIMIT $n",
        )?;
        let after = side(
            "SELECT c.id, c.ts, c.kind, c.app, c.title, c.monitor, c.duration_ms, c.has_keyframe, v.rid, c.site
             FROM captures c LEFT JOIN vecidx v ON v.rid = c.rid
             WHERE c.state = 1 AND c.kind <> 2 AND c.ts >= $ts AND (c.ts > $ts OR c.rid > $rid) ORDER BY c.ts ASC, c.rid ASC LIMIT $n",
        )?;
        Ok(Some((before, after)))
    }

    pub fn replay_frame_ids(&self, replay_id: &str) -> Result<Vec<(String, i32)>, StoreError> {
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        let mut stmt = r.prepare(
            "SELECT c.id, r.offset_ms FROM replay_frames r JOIN captures c ON c.rid = r.rid
             WHERE r.replay_id = $rep AND c.state = 1 AND c.has_keyframe = 1 ORDER BY r.offset_ms ASC",
        )?;
        stmt.bind_named("$rep", Value::Text(replay_id))?;
        let mut list = Vec::new();
        while stmt.step()? {
            list.push((stmt.get_string(0)?, stmt.get_i32(1)?));
        }
        Ok(list)
    }

    pub fn get(&self, id: &str) -> Result<Option<CaptureDetail>, StoreError> {
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        let mut stmt = r.prepare(
            "SELECT c.id, c.ts, c.kind, c.app, c.title, c.text, c.has_keyframe, c.duration_ms, c.site, r.replay_id, r.offset_ms, c.fg_app
             FROM captures c LEFT JOIN replay_frames r ON r.rid = c.rid WHERE c.id=$id AND c.state=1",
        )?;
        stmt.bind_named("$id", Value::Text(id))?;
        if !stmt.step()? {
            return Ok(None);
        }
        let kind_i = stmt.get_i32(2)?;
        let audio = kind_i == KIND_AUDIO;
        let title = stmt.get_string(4)?;
        let raw_text = stmt.get_opt_string(5)?;
        let text = if audio {
            raw_text.unwrap_or_default()
        } else {
            match raw_text {
                Some(t) if !t.is_empty() => t,
                _ => title.clone(),
            }
        };
        let dur_ms = stmt.get_i32(7)?;
        Ok(Some(CaptureDetail {
            id: stmt.get_string(0)?,
            ts: ms_to_utc(stmt.get_i64(1)?),
            kind: kind_of(kind_i),
            app: stmt.get_string(3)?,
            title,
            text,
            has_thumb: stmt.get_i32(6)? == 1,
            duration_s: if audio {
                Some((dur_ms + 500) / 1000)
            } else {
                None
            },
            site: stmt.get_string(8)?,
            replay_id: stmt.get_opt_string(9)?,
            replay_offset_ms: stmt.get_opt_i32(10)?,
            fg_app: {
                let fg = stmt.get_string(11)?;
                if audio && !fg.eq_ignore_ascii_case(&stmt.get_string(3)?) {
                    fg
                } else {
                    String::new()
                }
            },
        }))
    }

    // PRIVACY: None = gone, Some(None) = hidden until the sensitive-image check and indexing are done, Some(Some(false)) = set aside unchecked, Some(Some(true)) = visible.
    pub fn capture_visible(&self, id: &str) -> Result<Option<Option<bool>>, StoreError> {
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        let mut stmt = r.prepare("SELECT state FROM captures WHERE id=$id")?;
        stmt.bind_named("$id", Value::Text(id))?;
        if !stmt.step()? {
            return Ok(None);
        }
        Ok(Some(match stmt.get_i32(0)? {
            STATE_PENDING => None,
            STATE_FAILED => Some(false),
            _ => Some(true),
        }))
    }

    pub fn get_stored_text(&self, id: &str) -> Result<Option<String>, StoreError> {
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        let mut stmt = r.prepare("SELECT text FROM captures WHERE id=$id")?;
        stmt.bind_named("$id", Value::Text(id))?;
        if !stmt.step()? {
            return Ok(None);
        }
        Ok(Some(stmt.get_opt_string(0)?.unwrap_or_default()))
    }

    pub fn get_info(&self, id: &str) -> Result<Option<CaptureInfo>, StoreError> {
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        let mut stmt = r.prepare(
            "SELECT c.id, c.exe, c.monitor, c.width, c.height, c.change_pct, c.is_switch, c.ocr_rev
             FROM captures c WHERE c.id=$id AND c.state=1",
        )?;
        stmt.bind_named("$id", Value::Text(id))?;
        if !stmt.step()? {
            return Ok(None);
        }
        let exe = stmt.get_string(1)?;
        Ok(Some(CaptureInfo {
            id: stmt.get_string(0)?,
            exe: exe_file_name(&exe),
            monitor: stmt.get_i32(2)?,
            width: stmt.get_i32(3)?,
            height: stmt.get_i32(4)?,
            change_pct: stmt.get_opt_f64(5)?,
            is_switch: stmt.get_opt_i32(6)? == Some(1),
            ocr_rev: stmt.get_opt_string(7)?.filter(|r| !r.is_empty()),
            image_mime: String::new(),
            image_bytes: 0,
        }))
    }

    pub fn get_keyframe(&self, id: &str) -> Result<Option<ThumbData>, StoreError> {
        self.keyframe(id, false)
    }

    // PRIVACY: for text recognition only: it also gives a picture that nobody may see before it is read and redacted. An image in a file set aside is an error that passes, never "no image".
    pub fn get_keyframe_to_read(&self, id: &str) -> Result<Option<ThumbData>, StoreError> {
        let found = self.keyframe(id, true)?;
        if found.is_none() {
            let rl = self.rl.lock().expect("rl");
            let r = rl.as_ref().ok_or(StoreError::Disposed)?;
            let not_aside = self.not_aside_sql(r, "")?;
            let there = r.query_scalar_i64(&format!("SELECT count(*) FROM captures WHERE id=$id{not_aside}"), &[("$id", Value::Text(id))])?;
            let known = r.query_scalar_i64("SELECT count(*) FROM captures WHERE id=$id", &[("$id", Value::Text(id))])?;
            if there != known {
                return Err(StoreError::ImagesUnreadable);
            }
        }
        Ok(found)
    }

    fn keyframe(&self, id: &str, to_read: bool) -> Result<Option<ThumbData>, StoreError> {
        let (rid, month) = {
            let rl = self.rl.lock().expect("rl");
            let r = rl.as_ref().ok_or(StoreError::Disposed)?;
            let mut stmt = r.prepare(&format!(
                "SELECT rid, kf_month FROM captures WHERE id=$id AND state=1 AND has_keyframe=1 AND kf_month IS NOT NULL
                   AND ({} OR coalesce(ocr_rev, '') NOT LIKE '{HELD_OCR_REV}%')",
                i32::from(to_read)
            ))?;
            stmt.bind_named("$id", Value::Text(id))?;
            if !stmt.step()? {
                return Ok(None);
            }
            (stmt.get_i64(0)?, stmt.get_string(1)?)
        };
        let mut st = self.enter_write_priority();
        st.check_open()?;
        let Some(kc) = self.kf_conn(&mut st, &month, false)? else {
            return Ok(None);
        };
        let mut stmt = kc.prepare("SELECT mime, width, height, data FROM kf WHERE rid=$rid")?;
        stmt.bind_named("$rid", Value::Int64(rid))?;
        if !stmt.step()? {
            return Ok(None);
        }
        Ok(Some(ThumbData {
            id: id.to_string(),
            mime: stmt.get_string(0)?,
            width: stmt.get_i32(1)?,
            height: stmt.get_i32(2)?,
            bytes: stmt.get_blob(3)?,
        }))
    }

    pub fn tokens(q: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut cur = String::new();
        for ch in q.chars() {
            if is_token_char(ch) {
                cur.push(ch);
            } else if (is_emoji_joiner(ch) && cur.ends_with(is_emoji)) || (is_word_joiner(ch) && !cur.is_empty()) {
                continue;
            } else if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
                if out.len() >= 32 {
                    return out;
                }
            }
        }
        if !cur.is_empty() && out.len() < 32 {
            out.push(cur);
        }
        out
    }

    pub fn fts_query(q: &str) -> Option<String> {
        let tokens = Self::tokens(q);
        if tokens.is_empty() {
            return None;
        }
        let mut sb = String::new();
        for (i, tok) in tokens.iter().enumerate() {
            if i > 0 {
                sb.push_str(" OR ");
            }
            let star = if i == tokens.len() - 1 && tok.chars().count() >= 2 { "*" } else { "" };
            sb.push_str(&Self::token_query(tok, star));
        }
        Some(sb)
    }

    fn token_query(tok: &str, star: &str) -> String {
        let Cow::Owned(s) = fts_text(tok) else {
            return format!("\"{tok}\"{star}");
        };
        if tok.chars().all(is_emoji) {
            return format!("\"{s}\"{star}");
        }
        if tok.contains(is_unspaced_mark)
            && tok.split(is_unspaced_mark).all(|part| part.chars().nth(1).is_none())
        {
            return format!("\"{s}\"{star}");
        }
        format!("\"{s}\"{star} OR \"{tok}\"{star}")
    }

    fn token_chars(tok: &str) -> usize {
        tok.chars()
            .map(|c| if is_own_word(c) { UNSPACED_CHAR_WEIGHT } else { 1 })
            .sum::<usize>()
            .min(TOKEN_WEIGHT_CHARS)
    }

    fn text_matches(&self, q: &str, ranked: &[i64]) -> Result<HashSet<i64>, StoreError> {
        let all = || ranked.iter().copied().collect::<HashSet<i64>>();
        let tokens = Self::tokens(q);
        let mut parts: Vec<(String, usize)> = Vec::new();
        let mut seen = HashSet::new();
        for (i, tok) in tokens.iter().enumerate() {
            if seen.insert(tok.to_lowercase()) {
                let last = i == tokens.len() - 1 && tok.chars().count() >= 2;
                parts.push((Self::token_query(tok, if last { "*" } else { "" }), Self::token_chars(tok)));
            }
        }
        if parts.len() < 2 || ranked.is_empty() {
            return Ok(all());
        }
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        let rows = r
            .query_scalar_i64("SELECT (SELECT max(rid) FROM captures) - (SELECT min(rid) FROM captures) + 1", &[])?
            .unwrap_or(0);
        let mut stmt = r.prepare(&format!(
            "SELECT count(*), group_concat(CASE WHEN rowid IN ({}) THEN rowid END) FROM fts WHERE fts MATCH $q",
            in_list(ranked)
        ))?;
        let mut total = 0.0;
        let mut found: HashMap<i64, f64> = HashMap::new();
        for (part, chars) in &parts {
            stmt.reset()?;
            stmt.bind_named("$q", Value::Text(part))?;
            if !stmt.step()? {
                continue;
            }
            let with = stmt.get_i64(0)?;
            let rarity = (1.0 + ((rows - with).max(0) as f64 + 0.5) / (with as f64 + 0.5)).ln();
            let weight = rarity * *chars as f64;
            total += weight;
            for rid in stmt.get_opt_string(1)?.unwrap_or_default().split(',').filter_map(|s| s.parse().ok()) {
                *found.entry(rid).or_insert(0.0) += weight;
            }
        }
        let strong: HashSet<i64> =
            found.into_iter().filter(|(_, w)| *w >= total * TEXT_MATCH_MIN_SHARE).map(|(rid, _)| rid).collect();
        Ok(strong)
    }

    pub fn search(
        &self,
        request: &SearchRequest,
        query_vector: &[f32],
        max_results: i32,
        max_response_bytes: usize,
    ) -> Result<SearchResponse, StoreError> {
        let sw = Instant::now();
        let max_results = max_results.max(1);
        let limit = request.limit.unwrap_or(max_results).clamp(1, max_results) as usize;
        let offset = request.offset.unwrap_or(0).max(0) as usize;
        let max_results_usize = max_results as usize;
        let from = request.from.map_or(i64::MIN, |d| d.timestamp_millis());
        let to = request.to.map_or(i64::MAX, |d| d.timestamp_millis());
        let kind_mask = match request.kind.as_deref() {
            None | Some([]) => ALL_KINDS,
            Some(ks) => ks.iter().fold(0, |acc, &k| acc | kind_bit(k)),
        };
        let app_lc = request
            .app
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);
        let site = request
            .site
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(|s| Self::normalize_site(Some(s)));
        let use_text = request.mode != SearchMode::Vector;
        let use_vec =
            request.mode != SearchMode::Text && !query_vector.is_empty() && !self.other_index.load(Ordering::Acquire);

        let (text_res, vec_res, t_vec_ms, t_text_ms) = thread::scope(|scope| {
            let text_handle = if use_text {
                let q = request.q.as_str();
                let app_ref = app_lc.as_deref();
                let site_ref = site.as_deref();
                Some(
                    scope.spawn(move || self.fts_search(q, from, to, kind_mask, app_ref, site_ref)),
                )
            } else {
                None
            };
            let vec_res = if use_vec {
                self.vector_search(
                    query_vector,
                    from,
                    to,
                    kind_mask,
                    app_lc.as_deref(),
                    site.as_deref(),
                )
            } else {
                Ok(Vec::new())
            };
            let t_vec_ms = sw.elapsed().as_secs_f64() * 1000.0;
            let text_res = match text_handle {
                Some(h) => h.join().unwrap_or_else(|_| Ok(Vec::new())),
                None => Ok(Vec::new()),
            };
            let t_text_ms = sw.elapsed().as_secs_f64() * 1000.0;
            (text_res, vec_res, t_vec_ms, t_text_ms)
        });
        let mut text_ranked = text_res?;
        let vec_scored = vec_res?;
        let mut faint = Vec::new();
        if use_text && !vec_scored.is_empty() {
            let strong = self.text_matches(&request.q, &text_ranked)?;
            (text_ranked, faint) = text_ranked.into_iter().partition(|rid| strong.contains(rid));
        }

        let mut cos_by_id = HashMap::with_capacity(vec_scored.len());
        for &(vr, vc) in &vec_scored {
            cos_by_id.insert(vr, vc);
        }
        let text_set: HashSet<i64> = text_ranked.iter().copied().collect();

        let lists = usize::from(use_text) + usize::from(use_vec);
        let mut fused: HashMap<i64, f64> = HashMap::new();
        for (i, &rid) in text_ranked.iter().enumerate() {
            *fused.entry(rid).or_insert(0.0) += 1.0 / ((RRF_K + i + 1) as f64);
        }
        for (i, &(rid, _)) in vec_scored.iter().enumerate() {
            *fused.entry(rid).or_insert(0.0) += 1.0 / ((RRF_K + i + 1) as f64);
        }
        let mut norm = if lists == 0 {
            1.0
        } else {
            (lists as f64) * (1.0 / ((RRF_K + 1) as f64))
        };
        if use_vec && (lists == 1 || text_ranked.is_empty()) {
            fused.clear();
            for &(rid, cos) in &vec_scored {
                fused.insert(rid, f64::from(cos.max(0.0)));
            }
            norm = 1.0;
        }
        for rid in faint {
            fused.entry(rid).or_insert(0.0);
        }
        let mut top: Vec<(i64, f64)> = fused.into_iter().collect();
        top.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| b.0.cmp(&a.0)));
        let total_capped = top.len().min(max_results_usize);
        let start = offset.min(total_capped);
        let end = offset.saturating_add(limit).min(total_capped);
        let had_more_after_slice = end < total_capped;
        let page_top = &top[start..end];

        let mut hits = Vec::with_capacity(page_top.len());
        if !page_top.is_empty() {
            let rids: Vec<i64> = page_top.iter().map(|&(rid, _)| rid).collect();
            let mut meta = HashMap::with_capacity(rids.len());
            {
                let rl = self.rl.lock().expect("rl");
                let r = rl.as_ref().ok_or(StoreError::Disposed)?;
                let mut stmt = r.prepare(&format!(
                    "SELECT c.rid, c.id, c.ts, c.kind, c.app, c.title, c.text, c.has_keyframe, c.duration_ms, c.site, r.replay_id, r.offset_ms
                     FROM captures c LEFT JOIN replay_frames r ON r.rid = c.rid WHERE c.rid IN ({}) AND +c.state=1",
                    in_list(&rids)
                ))?;
                while stmt.step()? {
                    meta.insert(
                        stmt.get_i64(0)?,
                        (
                            stmt.get_string(1)?,
                            stmt.get_i64(2)?,
                            stmt.get_i32(3)?,
                            stmt.get_string(4)?,
                            stmt.get_string(5)?,
                            stmt.get_opt_string(6)?,
                            stmt.get_i32(7)? == 1,
                            stmt.get_i32(8)?,
                            stmt.get_string(9)?,
                            stmt.get_opt_string(10)?,
                            stmt.get_opt_i32(11)?,
                        ),
                    );
                }
            }
            let tokens = Self::tokens(&request.q);
            for &(rid, score) in page_top {
                let Some((id, ts, kind_i, app, title, text, kf, dur, site, replay, offset)) =
                    meta.remove(&rid)
                else {
                    continue;
                };
                let audio = kind_i == KIND_AUDIO;
                let snippet = if audio {
                    Self::snippet(text.as_deref().unwrap_or(""), &tokens)
                } else {
                    Self::screen_snippet(&title, text.as_deref(), &tokens)
                };
                let norm_score = ((score / norm).min(1.0) * 10_000.0).round() / 10_000.0;
                let cosine = cos_by_id
                    .get(&rid)
                    .map(|&c| ((f64::from(c) * 10_000.0).round() / 10_000.0) as f32);
                hits.push(SearchHit {
                    id,
                    ts: ms_to_utc(ts),
                    kind: kind_of(kind_i),
                    app,
                    title,
                    score: norm_score as f32,
                    snippet,
                    has_thumb: kf && !audio,
                    duration_s: if audio {
                        Some((dur + 500) / 1000)
                    } else {
                        None
                    },
                    cosine,
                    text_match: text_set.contains(&rid),
                    weak: false,
                    site,
                    replay_id: replay,
                    replay_offset_ms: offset,
                });
            }
        }

        let t_meta_ms = sw.elapsed().as_secs_f64() * 1000.0;
        let truncated = Self::trim_search_hits(
            &mut hits,
            sw.elapsed().as_millis() as i64,
            max_response_bytes,
        )?;
        let has_more = had_more_after_slice || truncated;
        let total_ms = sw.elapsed().as_secs_f64() * 1000.0;
        *self.last_timings.lock().expect("timings") = Some(format!(
            "vec {t_vec_ms:.1} text {t_text_ms:.1} meta {t_meta_ms:.1} total {total_ms:.1}"
        ));
        Ok(SearchResponse {
            count: hits.len() as i32,
            truncated,
            took_ms: sw.elapsed().as_millis() as i64,
            results: hits,
            degraded: None,
            has_more,
        })
    }

    fn fts_search(
        &self,
        q: &str,
        from: i64,
        to: i64,
        kind_mask: i32,
        app_lc: Option<&str>,
        site: Option<&str>,
    ) -> Result<Vec<i64>, StoreError> {
        let Some(match_q) = Self::fts_query(q) else {
            return Ok(Vec::new());
        };
        let mut cond = String::new();
        let mut params: Vec<(&str, Value<'_>)> = vec![("$q", Value::Text(&match_q))];
        let mut time = String::new();
        if from != i64::MIN {
            time.push_str(" AND ts >= $from");
            params.push(("$from", Value::Int64(from)));
        }
        if to != i64::MAX {
            time.push_str(" AND ts < $to");
            params.push(("$to", Value::Int64(to)));
        }
        if let Some(a) = app_lc {
            cond.push_str(&format!(" AND +rowid IN (SELECT rid FROM captures INDEXED BY ix_captures_app WHERE app_lc = $app{time})"));
            params.push(("$app", Value::Text(a)));
        }
        if let Some(s) = site {
            cond.push_str(&format!(" AND +rowid IN (SELECT rid FROM captures INDEXED BY ix_captures_site WHERE site = $site{time})"));
            params.push(("$site", Value::Text(s)));
        }
        if app_lc.is_none() && site.is_none() && !time.is_empty() {
            cond.push_str(&format!(" AND +rowid IN (SELECT rid FROM captures INDEXED BY ix_captures_ts WHERE 1{time})"));
        }
        if kind_mask != ALL_KINDS {
            let screens = kind_mask & 1 != 0;
            let ids: Vec<&str> = [(2, "id >= 'a' AND id < 'b'"), (4, "id >= 'r' AND id < 's'")]
                .into_iter()
                .filter(|(bit, _)| (kind_mask & bit != 0) != screens)
                .map(|(_, range)| range)
                .collect();
            let ids = if ids.is_empty() { "0".to_string() } else { ids.join(" OR ") };
            let not = if screens { "NOT " } else { "" };
            cond.push_str(&format!(" AND +rowid {not}IN (SELECT rid FROM captures WHERE {ids})"));
        }
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        let mut ranked = Vec::new();
        let mut stmt = r.prepare(&format!(
            "SELECT rid FROM (SELECT rowid AS rid, rank AS score FROM fts
               WHERE fts MATCH $q AND rank MATCH 'bm25(4.0, 2.0, 1.0)'{cond} ORDER BY rowid DESC LIMIT -1)
             ORDER BY score, rid DESC LIMIT {FTS_CANDIDATES}"
        ))?;
        stmt.bind_all(&params)?;
        while stmt.step()? {
            ranked.push(stmt.get_i64(0)?);
        }
        Ok(ranked)
    }

    fn vector_search(
        &self,
        q: &[f32],
        from: i64,
        to: i64,
        kind_mask: i32,
        app_lc: Option<&str>,
        site: Option<&str>,
    ) -> Result<Vec<(i64, f32)>, StoreError> {
        let app_id = app_lc.map_or(-1, |a| self.index.app_id(a));
        let site_id = site.map_or(-1, |s| self.index.site_id(s));
        let vsw = Instant::now();
        let cands = self.index.scan(
            q,
            VectorFilter::new(from, to, kind_mask, app_id, site_id),
            VECTOR_SCAN_TOP,
        );
        let scan_ms = vsw.elapsed().as_secs_f64() * 1000.0;
        if cands.is_empty() {
            *self.last_vector_timings.lock().expect("vec timings") =
                Some(format!("scan {scan_ms:.1}"));
            return Ok(Vec::new());
        }
        let mut by_rid: HashMap<i64, usize> = HashMap::with_capacity(cands.len());
        let mut sorted_rids: Vec<i64> = Vec::with_capacity(cands.len());
        for c in &cands {
            by_rid.insert(c.rid, c.dim as usize);
            sorted_rids.push(c.rid);
        }
        sorted_rids.sort_unstable();
        let mut scored = Vec::with_capacity(cands.len());
        {
            let vl = self.vl.lock().expect("vl");
            let rv = vl.as_ref().ok_or(StoreError::Disposed)?;
            let mut stmt = rv.prepare(&format!(
                "SELECT rid, vec FROM vectors WHERE rid IN ({})",
                in_list(&sorted_rids)
            ))?;
            while stmt.step()? {
                let rid = stmt.get_i64(0)?;
                let blob = stmt.get_blob(1)?;
                let row = to_floats(&blob);
                let dim = by_rid[&rid].min(row.len()).min(q.len());
                scored.push((rid, BinaryVectorIndex::prefix_cosine(q, &row, dim)));
            }
        }
        let rerank_ms = vsw.elapsed().as_secs_f64() * 1000.0;
        *self.last_vector_timings.lock().expect("vec timings") =
            Some(format!("scan {scan_ms:.1} rerank-done {rerank_ms:.1}"));
        scored.sort_by(|a, b| b.1.total_cmp(&a.1));
        scored.truncate(VECTOR_KEEP);
        Ok(scored)
    }

    pub fn normalize_site(site: Option<&str>) -> String {
        let Some(site) = site else {
            return String::new();
        };
        let trimmed = site.trim();
        if trimmed.is_empty() {
            return String::new();
        }
        let mut s = trimmed.to_lowercase();
        if let Some(rest) = s.strip_prefix("www.") {
            s = rest.to_string();
        }
        let char_len = s.chars().count();
        if (1..=253).contains(&char_len)
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || (c as u32) > 127)
        {
            s
        } else {
            String::new()
        }
    }

    pub fn facets(
        &self,
        from: Option<DateTime<Utc>>,
        to: Option<DateTime<Utc>>,
        limit: i32,
    ) -> Result<FacetsReply, StoreError> {
        let limit = limit.clamp(1, 200);
        let f = from.map_or(i64::MIN, |d| d.timestamp_millis());
        let t = to.map_or(i64::MAX, |d| d.timestamp_millis());
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        let read_facets = |sql: &str| -> Result<Vec<FacetCount>, StoreError> {
            let mut list = Vec::new();
            let mut stmt = r.prepare(sql)?;
            stmt.bind_all(&[
                ("$from", Value::Int64(f)),
                ("$to", Value::Int64(t)),
                ("$n", Value::Int(limit)),
            ])?;
            while stmt.step()? {
                list.push(FacetCount {
                    name: stmt.get_string(0)?,
                    count: stmt.get_i32(1)?,
                });
            }
            Ok(list)
        };
        let apps = read_facets(
            "SELECT max(app), count(*) AS n FROM captures INDEXED BY ix_captures_facets WHERE state = 1 AND ts >= $from AND ts < $to AND app <> ''
             GROUP BY app_lc ORDER BY n DESC, 1 LIMIT $n",
        )?;
        let sites = read_facets(
            "SELECT site, count(*) AS n FROM captures INDEXED BY ix_captures_facets WHERE state = 1 AND ts >= $from AND ts < $to AND site <> ''
             GROUP BY site ORDER BY n DESC, 1 LIMIT $n",
        )?;
        Ok(FacetsReply { apps, sites })
    }

    pub fn history(&self, limit: i32) -> Result<Vec<HistoryEntry>, StoreError> {
        let limit = limit.clamp(1, 1000);
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        let mut stmt = r.prepare("SELECT q, ts FROM search_history ORDER BY ts DESC LIMIT $n")?;
        stmt.bind_named("$n", Value::Int(limit))?;
        let mut list = Vec::new();
        while stmt.step()? {
            list.push(HistoryEntry {
                q: stmt.get_string(0)?,
                ts: ms_to_utc(stmt.get_i64(1)?),
            });
        }
        Ok(list)
    }

    pub fn add_history(&self, q: &str, ts: DateTime<Utc>, max: i32) -> Result<(), StoreError> {
        let q = q.trim();
        let len = q.chars().count();
        if len == 0 || len > 1024 {
            return Ok(());
        }
        let st = self.wl.lock();
        let w = st.w()?;
        w.execute(
            "INSERT INTO search_history(q, ts) VALUES($q, $ts) ON CONFLICT(q) DO UPDATE SET ts=excluded.ts",
            &[("$q", Value::Text(q)), ("$ts", Value::Int64(ts.timestamp_millis()))],
        )?;
        w.execute(
            "DELETE FROM search_history WHERE q NOT IN (SELECT q FROM search_history ORDER BY ts DESC LIMIT $n)",
            &[("$n", Value::Int(max.max(1)))],
        )?;
        Ok(())
    }

    pub fn delete_history(&self, q: Option<&str>) -> Result<usize, StoreError> {
        let st = self.wl.lock();
        let w = st.w()?;
        let n = match q {
            None => {
                let n = w.execute("DELETE FROM search_history", &[])?;
                checkpoint_locked(&st);
                n
            }
            Some(term) => w.execute(
                "DELETE FROM search_history WHERE q=$q",
                &[("$q", Value::Text(term.trim()))],
            )?,
        };
        Ok(n)
    }

    pub fn history_needles(scope: &PurgeScope) -> Vec<String> {
        let mut needles: Vec<String> = Vec::new();
        let mut add = |w: &str| {
            let w = w.trim();
            if w.chars().count() >= 3 && !needles.iter().any(|x| x.eq_ignore_ascii_case(w)) {
                needles.push(w.to_string());
            }
        };
        if scope.kind == "app"
            && let Some(ref app) = scope.app
            && !app.trim().is_empty()
        {
            let a = app.trim();
            add(a);
            if let Some(stem) = br_contracts::strip_suffix_ci(a, ".exe")
                && !stem.is_empty()
            {
                add(stem);
            }
        } else if scope.kind == "site" {
            let host = Self::normalize_site(scope.site.as_deref());
            if !host.is_empty() {
                let host = host.strip_prefix("www.").unwrap_or(&host);
                add(host);
                let labels: Vec<&str> = host.split('.').filter(|s| !s.is_empty()).collect();
                if labels.len() >= 2 {
                    let mut i = labels.len() - 2;
                    if labels.len() >= 3
                        && matches!(
                            labels[labels.len() - 2],
                            "co" | "com" | "net" | "org" | "gov" | "edu" | "ac"
                        )
                    {
                        i = i.saturating_sub(1);
                    }
                    add(labels[i]);
                }
            }
        }
        needles
    }

    pub(crate) fn cut(s: &str, max: usize) -> String {
        let chars: Vec<char> = s.chars().collect();
        if chars.len() <= max {
            s.to_string()
        } else {
            let mut out: String = chars[..max.saturating_sub(1)].iter().collect();
            out.push('…');
            out
        }
    }

    fn fold_snippet_char(c: char) -> impl Iterator<Item = char> {
        let c = match c {
            '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
            _ => c,
        };
        c.to_lowercase()
            .filter(|lc| !is_unicode_mark(*lc))
            .filter(|lc| !is_word_joiner(*lc))
            .map(|lc| match fold_arabic(lc) {
                'ς' => 'σ',
                'đ' => 'd',
                _ if lc.is_ascii() || is_unspaced_script(lc) => lc,
                _ => match crate::win32::decompose(lc).as_slice() {
                    [base, marks @ ..] if marks.iter().all(|m| is_unicode_mark(*m)) => *base,
                    _ => fold_arabic(lc),
                },
            })
    }

    pub fn screen_snippet(title: &str, text: Option<&str>, tokens: &[String]) -> String {
        let Some(text) = text else {
            return Self::cut(title, SNIPPET_MAX);
        };
        if text.is_empty() || tokens.is_empty() {
            return Self::cut(title, SNIPPET_MAX);
        }
        let title_lc: String = title.chars().flat_map(Self::fold_snippet_char).collect();
        let text_lc: String = text.chars().flat_map(Self::fold_snippet_char).collect();
        let tokens_lc: Vec<String> = tokens
            .iter()
            .map(|t| t.chars().flat_map(Self::fold_snippet_char).collect())
            .collect();
        let in_title = tokens_lc.iter().any(|t| title_lc.contains(t.as_str()));
        let in_text = tokens_lc.iter().any(|t| text_lc.contains(t.as_str()));
        if in_text && !in_title {
            Self::snippet(text, tokens)
        } else {
            Self::cut(title, SNIPPET_MAX)
        }
    }

    pub fn snippet(text: &str, tokens: &[String]) -> String {
        let chars: Vec<char> = text.chars().collect();
        if chars.len() <= SNIPPET_MAX {
            return text.to_string();
        }

        let mut lc_chars = Vec::new();
        let mut lc_to_orig = Vec::new();
        for (orig_idx, &c) in chars.iter().enumerate() {
            for lc_c in Self::fold_snippet_char(c) {
                lc_chars.push(lc_c);
                lc_to_orig.push(orig_idx);
            }
        }
        let text_lc: String = lc_chars.into_iter().collect();

        let mut at_char: Option<usize> = None;
        for t in tokens {
            let t_lc: String = t.chars().flat_map(Self::fold_snippet_char).collect();
            if let Some(byte_pos) = text_lc.find(&t_lc) {
                let lc_idx = text_lc[..byte_pos].chars().count();
                at_char = Some(lc_to_orig.get(lc_idx).copied().unwrap_or(chars.len()));
                break;
            }
        }
        let Some(at) = at_char else {
            return Self::cut(text, SNIPPET_MAX);
        };

        let at = at.min(chars.len());
        let start = at.saturating_sub(100).min(chars.len());
        let available = chars.len().saturating_sub(start);
        let len = (SNIPPET_MAX.saturating_sub(2)).min(available);
        let end = start.saturating_add(len).min(chars.len());

        let mut s = String::new();
        if start > 0 {
            s.push('…');
        }
        for &c in &chars[start..end] {
            s.push(c);
        }
        if end < chars.len() {
            s.push('…');
        }
        let s_chars: Vec<char> = s.chars().collect();
        if s_chars.len() <= SNIPPET_MAX {
            s
        } else {
            s_chars[..SNIPPET_MAX.min(s_chars.len())].iter().collect()
        }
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

    pub(crate) fn file_size(p: &Path) -> i64 {
        fs::metadata(p).map(|m| m.len() as i64).unwrap_or(0)
    }

    fn keyframe_bytes(&self, c: &Connection) -> i64 {
        let mut t = 0i64;
        for m in self.kf_months() {
            let p = self.kf_path(&m);
            t += Self::file_size(&p) + Self::file_size(&wal_path(&p));
        }
        t + self.set_aside_bytes(c)
    }

    pub fn stats(&self) -> Result<StoreStats, StoreError> {
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        let rows = self.rows.load(Ordering::Relaxed);
        let vectors = self.vectors.load(Ordering::Relaxed);
        let oldest = r.query_scalar_i64("SELECT min(ts) FROM captures WHERE state=1", &[])?;
        let newest = r.query_scalar_i64("SELECT max(ts) FROM captures WHERE state=1", &[])?;
        let not_aside = self.not_aside_sql(r, "c.")?;
        let all_jobs = if not_aside.is_empty() {
            "SELECT count(*) FROM jobs".to_string()
        } else {
            format!("SELECT count(*) FROM jobs j JOIN captures c ON c.rid = j.rid WHERE 1{not_aside}")
        };
        let pending = r
            .query_scalar_i64(&all_jobs, &[])?
            .unwrap_or(0);
        let pending_new = r
            .query_scalar_i64(&format!("{PENDING_NEW_COUNT_SQL}{not_aside}"), &[])?
            .unwrap_or(0);
        let db = DataPaths::store_db(&self.home);
        let kf_bytes = self.keyframe_bytes(r);
        Ok(StoreStats {
            rows,
            bytes: Self::file_size(&db) + Self::file_size(&wal_path(&db)) + kf_bytes,
            thumb_bytes: kf_bytes,
            oldest: oldest.map(ms_to_utc),
            newest: newest.map(ms_to_utc),
            pending_embeddings: pending as i32,
            pending_new,
            vectors,
        })
    }

    pub fn cancel_maintenance(&self) {
        self.maintenance_cancelled.store(true, Ordering::Release);
    }

    pub fn run_maintenance(&self, settings: &Settings, retention: bool) -> Result<(), StoreError> {
        self.run_maintenance_cancellable(settings, retention, None)
    }

    pub fn run_maintenance_cancellable(
        &self,
        settings: &Settings,
        retention: bool,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), StoreError> {
        // LOCK: cleanup changes and replaces image files, so it waits up to two hours for a backup that is being written.
        if self.cleanup_waits_for_snapshot() {
            Log::info("maintenance: put off, a backup is being written");
            return Ok(());
        }
        let mut res = self.run_maintenance_steps(settings, retention, cancel);
        let notice = {
            let mut st = self.wl.lock();
            // PRIVACY: also after a failed step, deleted words leave the text index in this run. A cancelled run leaves that to the next run, delete or open.
            if !st.disposed && !matches!(res, Err(StoreError::Cancelled)) {
                let words = st.w().and_then(Self::migrate_fts);
                res = res.and(words);
            }
            if !st.disposed {
                take_notice_locked(&mut st, "retention", None, None, None)
            } else {
                None
            }
        };
        self.raise(notice);
        match res {
            Err(StoreError::Cancelled)
                if self.maintenance_cancelled.load(Ordering::Acquire)
                    || cancel.is_some_and(|c| c.load(Ordering::Acquire)) =>
            {
                Ok(())
            }
            other => other,
        }
    }

    fn run_maintenance_steps(
        &self,
        settings: &Settings,
        retention: bool,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), StoreError> {
        // LOCK: cleaning the text index reads all of it with the write lock held; after a failure only the end of the run tries it again.
        let mut words_failed = self.finish_stopped_purge(cancel);
        let sw = Instant::now();
        let now = Utc::now();
        let cutoff =
            (now - ChronoDuration::days(i64::from(settings.retention.days))).timestamp_millis();
        let cutoff_month = Self::month_str(cutoff);

        // PRIVACY: a step that fails does not keep the later ones from removing what is due; the first error is returned at the end.
        let mut failed: Option<StoreError> = None;
        let bulk = retention
            && self.maintenance_slice(cancel, |st| {
                Ok(st.w()?.query_scalar_i64(
                    "SELECT count(*) FROM (SELECT 1 FROM captures WHERE ts < $c LIMIT $n)",
                    &[
                        ("$c", Value::Int64(cutoff)),
                        ("$n", Value::Int64(BULK_DELETE_ROWS as i64 + 1)),
                    ],
                )? > Some(BULK_DELETE_ROWS as i64))
            })?;
        let mut expired = 0usize;
        let mut stuck = HashSet::new();
        while retention
            && match self.maintenance_slice(cancel, |st| {
                let mut rids = Vec::new();
                {
                    let mut stmt = st
                        .w()?
                        .prepare("SELECT rid FROM captures WHERE ts < $c LIMIT $n")?;
                    stmt.bind_all(&[
                        ("$c", Value::Int64(cutoff)),
                        ("$n", Value::Int64(RETENTION_SLICE_ROWS as i64)),
                    ])?;
                    while stmt.step()? {
                        rids.push(stmt.get_i64(0)?);
                    }
                }
                if rids.is_empty() {
                    return Ok(false);
                }
                if bulk {
                    self.fts_bulk_delete_on(st.w()?)?;
                }
                expired += self.delete_expired_locked(st, &rids, &mut stuck)?;
                Ok(true)
            }) {
                Err(e) if stops_maintenance(&e) => return Err(e),
                Err(e) => {
                    keep_first::<(), _>(&mut failed, Err(e));
                    false
                }
                Ok(more) => more,
            }
        {
            thread::sleep(FTS_REBUILD_PAUSE);
        }
        if bulk && !words_failed {
            self.maintenance_slice(cancel, |st| {
                let words = st.w().and_then(Self::migrate_fts);
                words_failed = words.is_err();
                keep_first(&mut failed, words);
                Ok(())
            })?;
        }
        if retention {
            self.maintenance_slice(cancel, |st| {
                let w = st.w()?;
                let c = [("$c", Value::Int64(cutoff))];
                keep_first(&mut failed, w.execute("DELETE FROM audit WHERE ts < $c", &c));
                keep_first(
                    &mut failed,
                    w.execute("DELETE FROM search_history WHERE ts < $c", &c),
                );
                keep_first(&mut failed, Self::delete_chats_older_locked(w, cutoff));
                keep_first(
                    &mut failed,
                    w.execute("DELETE FROM pause_spans WHERE end < $c", &c),
                );
                Ok(())
            })?;
        }

        let months = self.maintenance_slice(cancel, |_| Ok(self.kf_months()))?;
        for m in months.into_iter().filter(|m| m < &cutoff_month) {
            self.maintenance_slice(cancel, |st| {
                let left = st
                    .w()?
                    .query_scalar_i64(
                        "SELECT count(*) FROM captures WHERE kf_month=$m AND has_keyframe=1",
                        &[("$m", Value::Text(&m))],
                    )?
                    .unwrap_or(0);
                if left == 0 {
                    self.delete_kf_file(st, &m);
                }
                Ok(())
            })?;
        }

        let this_month = Self::month_str(now.timestamp_millis());
        let months = self.maintenance_slice(cancel, |_| Ok(self.kf_months()))?;
        for m in months.into_iter().filter(|m| *m < this_month) {
            self.maintenance_slice(cancel, |st| {
                if let Some(e) = self.kf_conn(st, &m, false).err() {
                    self.set_damaged_month_aside(st, &m, &e);
                }
                Ok(())
            })?;
        }

        self.maintenance_slice(cancel, |st| {
            keep_first(&mut failed, self.drop_finished_set_aside(st));
            Ok(())
        })?;
        match self.bring_months_back(cancel, settings) {
            Err(e) if stops_maintenance(&e) => return Err(e),
            r => keep_first(&mut failed, r),
        }

        // PRIVACY: orphans_swept is set before the first month, so an image delete that fails during the sweep asks for another one. While sweep_open is set, a stop does not count as clean; see take_keyframes_clean.
        let need_orphans = self.maintenance_slice(cancel, |st| {
            let need = !std::mem::replace(&mut st.orphans_swept, true);
            st.sweep_open |= need;
            Ok(need)
        })?;
        if need_orphans {
            let swept = self
                .maintenance_slice(cancel, |_| Ok(self.kf_months()))
                .and_then(|months| self.sweep_orphan_keyframes(cancel, months));
            {
                let mut st = self.wl.lock();
                st.sweep_open = false;
                st.orphans_swept &= swept.is_ok();
            }
            let orphans = match swept {
                Ok(n) => n,
                Err(e) => {
                    if stops_maintenance(&e) {
                        return Err(e);
                    }
                    keep_first::<(), _>(&mut failed, Err(e));
                    0
                }
            };
            if orphans > 0 {
                Log::info(&format!("maintenance: {orphans} orphan keyframes deleted"));
            }
        }

        let mut thinned = 0usize;
        let r = &settings.retention;
        let thin_rule = format!("{}|{}|{}", r.days, r.progressive_after_days, r.progressive_over_days);
        if retention
            && self.maintenance_slice(cancel, |st| {
                Self::thinning_due_locked(st.w()?, &thin_rule, now.timestamp_millis())
            })?
            && let Some((first_day, last_day)) = self.maintenance_slice(cancel, |st| {
                Self::thin_days_locked(st.w()?, &settings.retention, now, cutoff)
            })?
        {
            let mut complete = true;
            for d in first_day..=last_day {
                match self.maintenance_slice(cancel, |st| {
                    self.thin_day_locked(st, &settings.retention, now, cutoff, d, &mut stuck)
                }) {
                    Ok(n) => thinned += n,
                    Err(e) if stops_maintenance(&e) => return Err(e),
                    Err(e) => {
                        keep_first::<(), _>(&mut failed, Err(e));
                        complete = false;
                        break;
                    }
                }
            }
            if complete {
                self.maintenance_slice(cancel, |st| {
                    let w = st.w()?;
                    keep_first(&mut failed, Self::thinning_done_locked(w, &thin_rule, now.timestamp_millis()));
                    Ok(())
                })?;
            }
        }
        if !words_failed {
            self.maintenance_slice(cancel, |st| {
                keep_first(&mut failed, st.w().and_then(Self::migrate_fts));
                Ok(())
            })?;
        }
        if thinned > 0 {
            Log::info(&format!("maintenance: {thinned} rows thinned"));
        }

        let months = self.maintenance_slice(cancel, |_| Ok(self.kf_months()))?;
        for m in months {
            loop {
                match self.maintenance_slice(cancel, |st| {
                    self.release_free_pages_one_locked(st, &m, true)
                }) {
                    Ok(true) => {}
                    Ok(false) => break,
                    Err(e) if stops_maintenance(&e) => return Err(e),
                    Err(e) => {
                        keep_first::<(), _>(&mut failed, Err(e));
                        break;
                    }
                }
            }
        }

        self.maintenance_slice(cancel, |st| {
            checkpoint_locked(st);
            let _rl = self.rl.lock().expect("rl");
            let w = st.w()?;
            let free = w
                .query_scalar_i64("PRAGMA freelist_count", &[])?
                .unwrap_or(0);
            let pages = w.query_scalar_i64("PRAGMA page_count", &[])?.unwrap_or(0);
            let page_size = w.query_scalar_i64("PRAGMA page_size", &[])?.unwrap_or(4096);
            if pages > 0 && free * 4 > pages && free * page_size > 16 * 1024 * 1024 {
                let live = (pages - free) * page_size;
                let budget = self.vacuum_ram_budget_bytes.load(Ordering::Relaxed);
                if live <= budget {
                    w.exec_batch("VACUUM")?;
                    Log::info("store.db vacuumed");
                } else {
                    Log::info(&format!(
                        "store.db not vacuumed: {} MiB live is over the RAM budget",
                        live / (1024 * 1024)
                    ));
                }
            }
            let _ = w.exec_batch("PRAGMA optimize");
            Ok(())
        })?;
        Log::info(&format!(
            "maintenance: {expired} rows expired in {} ms",
            sw.elapsed().as_millis()
        ));
        failed.map_or(Ok(()), Err)
    }

    pub(crate) fn maintenance_slice<T>(
        &self,
        cancel: Option<&AtomicBool>,
        step: impl FnOnce(&mut WriteState) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let wait = Instant::now();
        while self.priority_waiters.load(Ordering::Acquire) > 0
            && !self.maintenance_cancelled.load(Ordering::Acquire)
            && !cancel.is_some_and(|c| c.load(Ordering::Acquire))
            && wait.elapsed() < Duration::from_secs(30)
        {
            thread::sleep(Duration::from_millis(2));
        }
        if self.maintenance_cancelled.load(Ordering::Acquire)
            || cancel.is_some_and(|c| c.load(Ordering::Acquire))
        {
            return Err(StoreError::Cancelled);
        }
        let mut st = self.wl.lock();
        st.check_open()?;
        if self.maintenance_cancelled.load(Ordering::Acquire)
            || cancel.is_some_and(|c| c.load(Ordering::Acquire))
        {
            return Err(StoreError::Cancelled);
        }
        step(&mut st)
    }

    pub(crate) fn enter_write_priority(&self) -> TimedMutexGuard<'_, WriteState> {
        self.priority_waiters.fetch_add(1, Ordering::AcqRel);
        let guard = self.wl.lock();
        self.priority_waiters.fetch_sub(1, Ordering::AcqRel);
        guard
    }

    pub fn delete_images_left_in(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<usize, StoreError> {
        let first = Self::month_str(from.timestamp_millis());
        let last = Self::month_str(to.timestamp_millis());
        self.end_snapshot();
        // PRIVACY: called while images of a purge are left; a damaged file set aside since then may hold them.
        self.delete_set_aside_since(&first, &last, from.timestamp_millis(), to.timestamp_millis())?;
        let months = self.kf_months().into_iter().filter(|m| (&first..=&last).contains(&m));
        self.sweep_orphan_keyframes(None, months.collect())
    }

    fn sweep_orphan_keyframes(
        &self,
        cancel: Option<&AtomicBool>,
        months: Vec<String>,
    ) -> Result<usize, StoreError> {
        let mut orphans = 0usize;
        let mut failed = None;
        for m in months {
            let mut after = i64::MIN;
            loop {
                match self
                    .maintenance_slice(cancel, |st| self.delete_orphan_keyframes_locked(st, &m, after))
                {
                    Ok(Some((last, n))) => {
                        orphans += n;
                        after = last;
                    }
                    Ok(None) => break,
                    Err(e) if stops_maintenance(&e) => return Err(e),
                    Err(e) => {
                        keep_first::<(), _>(&mut failed, Err(e));
                        break;
                    }
                }
            }
        }
        failed.map_or(Ok(orphans), Err)
    }

    fn delete_orphan_keyframes_locked(
        &self,
        st: &mut WriteState,
        month: &str,
        after: i64,
    ) -> Result<Option<(i64, usize)>, StoreError> {
        let mut rids = Vec::with_capacity(SWEEP_BATCH);
        {
            let Some(kc) = self.kf_conn(st, month, false)? else {
                return Ok(None);
            };
            let mut stmt = kc.prepare("SELECT rid FROM kf WHERE rid>$a ORDER BY rid LIMIT $n")?;
            stmt.bind_all(&[
                ("$a", Value::Int64(after)),
                ("$n", Value::Int64(SWEEP_BATCH as i64)),
            ])?;
            while stmt.step()? {
                rids.push(stmt.get_i64(0)?);
            }
        }
        let Some(&last) = rids.last() else {
            return Ok(None);
        };
        let mut owned = HashSet::new();
        let mut left_behind = Vec::new();
        {
            let mut stmt = st.w()?.prepare(&format!(
                "SELECT c.rid, c.kind=0 AND c.state=1 AND c.keep_keyframe=0
                        AND NOT EXISTS(SELECT 1 FROM jobs j WHERE j.rid=c.rid)
                 FROM captures c WHERE c.rid IN ({}) AND +c.kf_month=$m AND c.has_keyframe=1",
                in_list(&rids)
            ))?;
            stmt.bind_named("$m", Value::Text(month))?;
            while stmt.step()? {
                let rid = stmt.get_i64(0)?;
                if stmt.get_i32(1)? == 1 {
                    left_behind.push(rid);
                } else {
                    owned.insert(rid);
                }
            }
        }
        // PRIVACY: an unkept screen that is indexed and has no job left must not keep its image; one set aside unchecked keeps it for the check.
        if !left_behind.is_empty() {
            st.w()?.execute(
                &format!(
                    "UPDATE captures SET has_keyframe=0 WHERE rid IN ({})",
                    in_list(&left_behind)
                ),
                &[],
            )?;
        }
        rids.retain(|r| !owned.contains(r));
        if !rids.is_empty() {
            self.delete_images_locked(st, month, &rids)?;
        }
        Ok(Some((last, rids.len())))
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
