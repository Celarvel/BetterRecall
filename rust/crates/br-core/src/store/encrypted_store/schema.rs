// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Tables, migrations and the word index.

use super::*;

impl EncryptedStore {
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

    pub(super) fn open_main(&self) -> Result<(), StoreError> {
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
        self.load_redo(&w)?;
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

    pub(super) fn migrate(w: &Connection, free: Option<i64>) -> Result<(), StoreError> {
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
        if !cols.contains("places") {
            w.exec_batch("ALTER TABLE captures ADD COLUMN places BLOB")?;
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
        Self::migrate_redo(w)?;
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
    pub(super) fn migrate_fts_split(w: &Connection) -> Result<(), StoreError> {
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

    pub(super) fn write_fts(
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
    pub(super) fn rebuild_fts_batch_locked(w: &Connection) -> Result<bool, StoreError> {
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

    pub(super) fn migrate_replay_ocr_rev(w: &Connection) -> Result<(), StoreError> {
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

    pub(super) fn open_month(&self, path: &Path, new: bool) -> Result<Connection, StoreError> {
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
}
