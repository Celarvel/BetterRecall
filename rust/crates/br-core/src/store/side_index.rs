// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Side table `vecidx` with the sign bits and filter fields of every vector, the partial indexes that go with it, and the clean-stop mark of the keyframe files.

use br_contracts::EmbeddingInfo;
use br_contracts::ocr_models::{HELD_OCR_REV, UNREAD_OCR_REV, WINDOWS_OCR_REV, better_ocr_revs, never_read, unread_failed_rev};

use crate::log::Log;
use crate::sqlite::{Connection, Value};
use crate::store::StoreError;
use crate::store::encrypted_store::{EncryptedStore, NO_TEXT, StaleOcrRow, in_list};

const KF_CLEAN_KEY: &str = "kf_clean";
const SIDE_VERSION: &str = "2";
const SHORTEN_KEY: &str = "shorten_to";
const SQLITE_FULL: i32 = 13;
const MB: i64 = 1024 * 1024;

const FILL_SIDE_ROWS: &str = "INSERT OR IGNORE INTO vecspaces(model_id, revision) SELECT DISTINCT model_id, revision FROM vectors;
     INSERT INTO vecidx(rid, space, dim, ts, kind, app_lc, site, bin)
       SELECT v.rid, s.id, v.dim, c.ts, c.kind, c.app_lc, c.site, v.bin
       FROM vectors v CROSS JOIN captures c ON c.rid = v.rid
       CROSS JOIN vecspaces s ON s.model_id = v.model_id AND s.revision = v.revision
       WHERE NOT EXISTS(SELECT 1 FROM vecidx x WHERE x.rid = v.rid);";

pub(crate) const OCR_ROWS: &str =
    "captures INDEXED BY ix_captures_ocr WHERE kind IN (0, 2) AND state = 1 AND has_keyframe = 1";

const FACETS_INDEX: &str =
    "CREATE INDEX ix_captures_facets ON captures(ts, app_lc, app, site, kind) WHERE state = 1";

// PRIVACY: vecidx holds sign bits, app and site names. The triggers live in the file, so every delete in vectors, also one by an older version, removes the row here in the same transaction.
const SIDE_SCHEMA: &str = "
    DROP INDEX IF EXISTS ix_captures_facets;
    DROP TRIGGER IF EXISTS vectors_side_changed;
    DROP TABLE IF EXISTS purge_left;
    CREATE TABLE IF NOT EXISTS vecspaces(
      id INTEGER PRIMARY KEY, model_id TEXT NOT NULL, revision TEXT NOT NULL, UNIQUE(model_id, revision));
    CREATE TABLE IF NOT EXISTS vecidx(
      rid INTEGER PRIMARY KEY,
      space INTEGER NOT NULL,
      dim INTEGER NOT NULL,
      ts INTEGER NOT NULL,
      kind INTEGER NOT NULL,
      app_lc TEXT NOT NULL,
      site TEXT NOT NULL,
      bin BLOB NOT NULL);
    CREATE INDEX IF NOT EXISTS ix_vecidx_space ON vecidx(space);
    CREATE INDEX IF NOT EXISTS ix_captures_ocr ON captures(ocr_rev) WHERE kind IN (0, 2) AND state = 1 AND has_keyframe = 1;
    CREATE INDEX IF NOT EXISTS ix_captures_fg_app ON captures(fg_app) WHERE kind = 1 AND fg_app <> '';
    CREATE TRIGGER IF NOT EXISTS vectors_side_added AFTER INSERT ON vectors BEGIN
      INSERT INTO vecspaces(model_id, revision) SELECT new.model_id, new.revision
        WHERE NOT EXISTS(SELECT 1 FROM vecspaces WHERE model_id = new.model_id AND revision = new.revision);
      DELETE FROM vecidx WHERE rid = new.rid;
      INSERT INTO vecidx(rid, space, dim, ts, kind, app_lc, site, bin)
        SELECT new.rid, (SELECT id FROM vecspaces WHERE model_id = new.model_id AND revision = new.revision),
               new.dim, c.ts, c.kind, c.app_lc, c.site, new.bin
        FROM captures c WHERE c.rid = new.rid;
    END;
    CREATE TRIGGER IF NOT EXISTS vectors_side_changed AFTER UPDATE ON vectors BEGIN
      INSERT INTO vecspaces(model_id, revision) SELECT new.model_id, new.revision
        WHERE NOT EXISTS(SELECT 1 FROM vecspaces WHERE model_id = new.model_id AND revision = new.revision);
      DELETE FROM vecidx WHERE rid = new.rid;
      INSERT INTO vecidx(rid, space, dim, ts, kind, app_lc, site, bin)
        SELECT new.rid, (SELECT id FROM vecspaces WHERE model_id = new.model_id AND revision = new.revision),
               new.dim, c.ts, c.kind, c.app_lc, c.site, new.bin
        FROM captures c WHERE c.rid = new.rid;
    END;
    CREATE TRIGGER IF NOT EXISTS vectors_side_deleted AFTER DELETE ON vectors BEGIN
      DELETE FROM vecidx WHERE rid = old.rid;
    END;
    CREATE TABLE IF NOT EXISTS purge_left(rid INTEGER PRIMARY KEY, batch INTEGER NOT NULL);
    CREATE TRIGGER IF NOT EXISTS captures_purge_left AFTER DELETE ON captures BEGIN
      DELETE FROM purge_left WHERE rid = old.rid;
    END;
    CREATE TRIGGER IF NOT EXISTS captures_kf_added AFTER INSERT ON captures BEGIN
      DELETE FROM meta WHERE k = 'kf_clean';
    END;
    CREATE TRIGGER IF NOT EXISTS captures_kf_deleted AFTER DELETE ON captures BEGIN
      DELETE FROM meta WHERE k = 'kf_clean';
    END;";

impl EncryptedStore {
    pub(crate) fn migrate_side_index(w: &Connection, free: Option<i64>) -> Result<(), StoreError> {
        if w.query_scalar_string("SELECT v FROM meta WHERE k='vecidx'", &[])?
            .as_deref()
            == Some(SIDE_VERSION)
        {
            // PRIVACY: a full disk must not keep an updated store closed, so a failed repair is tried again at the next open.
            if let Err(e) = Self::repair_side_rows(w) {
                Log::warn_err("vector side table not repaired", &e.to_string());
            }
            if let Err(e) = Self::renew_facets_index(w) {
                Log::warn_err("index of apps and days not renewed", &e.to_string());
            }
            return Ok(());
        }
        let count = |sql: &str| w.query_scalar_i64(sql, &[]).map(|n| n.unwrap_or(0));
        let need = Self::side_index_bytes(
            count("SELECT count(*) FROM captures")?,
            count("SELECT count(*) FROM vectors")?,
        );
        Self::check_migration_space(free, need)?;
        Self::fill_side_index(w).map_err(|e| match e {
            StoreError::Sqlite(ref s) if s.code() == Some(SQLITE_FULL) => StoreError::NoSpace(need / MB),
            other => other,
        })
    }

    fn side_index_bytes(captures: i64, vectors: i64) -> i64 {
        2 * (captures * 80 + vectors * 200) + 4 * MB
    }

    pub fn check_migration_space(free: Option<i64>, need: i64) -> Result<(), StoreError> {
        match free {
            Some(free) if free < need => Err(StoreError::NoSpace(need / MB)),
            _ => Ok(()),
        }
    }

    fn fill_side_index(w: &Connection) -> Result<(), StoreError> {
        let tx = Self::begin_write(w)?;
        w.exec_batch(SIDE_SCHEMA)?;
        w.exec_batch(FACETS_INDEX)?;
        w.exec_batch("DELETE FROM vecidx")?;
        w.exec_batch(FILL_SIDE_ROWS)?;
        w.execute(
            "INSERT OR REPLACE INTO meta(k, v) VALUES('vecidx', $v)",
            &[("$v", Value::Text(SIDE_VERSION))],
        )?;
        tx.commit()?;
        Ok(())
    }

    fn renew_facets_index(w: &Connection) -> Result<(), StoreError> {
        let sql = w.query_scalar_string("SELECT sql FROM sqlite_master WHERE type = 'index' AND name = 'ix_captures_facets'", &[])?;
        if sql.is_some_and(|s| s.contains("kind")) {
            return Ok(());
        }
        let tx = Self::begin_write(w)?;
        w.exec_batch("DROP INDEX IF EXISTS ix_captures_facets")?;
        w.exec_batch(FACETS_INDEX)?;
        tx.commit()?;
        Log::info("index of apps and days renewed");
        Ok(())
    }

    fn repair_side_rows(w: &Connection) -> Result<(), StoreError> {
        let differ = w.query_scalar_i64(
            "SELECT (SELECT count(*) FROM vecidx) <> (SELECT count(*) FROM vectors)",
            &[],
        )?;
        if differ != Some(1) {
            return Ok(());
        }
        let tx = Self::begin_write(w)?;
        w.exec_batch("DELETE FROM vectors WHERE NOT EXISTS(SELECT 1 FROM captures c WHERE c.rid = vectors.rid)")?;
        w.exec_batch("DELETE FROM vecidx WHERE NOT EXISTS(SELECT 1 FROM vectors v WHERE v.rid = vecidx.rid)")?;
        w.exec_batch(FILL_SIDE_ROWS)?;
        tx.commit()?;
        Log::info("vector side table repaired");
        Ok(())
    }

    pub(crate) fn has_purge_left(w: &Connection) -> Result<bool, StoreError> {
        Ok(w.query_scalar_i64("SELECT 1 FROM purge_left LIMIT 1", &[])?.is_some())
    }

    pub(crate) fn purge_left(
        w: &Connection,
        batch: Option<i64>,
        after: i64,
        limit: usize,
    ) -> Result<Vec<i64>, StoreError> {
        Self::space_ids(
            w,
            "SELECT rid FROM purge_left WHERE rid > $a AND ($b IS NULL OR batch = $b) ORDER BY rid LIMIT $n",
            &[
                ("$a", Value::Int64(after)),
                ("$b", batch.map_or(Value::Null, Value::Int64)),
                ("$n", Value::Int64(limit as i64)),
            ],
        )
    }

    pub(crate) fn purge_left_ids(w: &Connection, batch: i64) -> Result<Vec<(String, i64)>, StoreError> {
        let mut stmt = w.prepare(
            "SELECT id, ts FROM captures WHERE rid IN (SELECT rid FROM purge_left WHERE batch = $b)",
        )?;
        stmt.bind_named("$b", Value::Int64(batch))?;
        let mut ids = Vec::new();
        while stmt.step()? {
            ids.push((stmt.get_string(0)?, stmt.get_i64(1)?));
        }
        Ok(ids)
    }

    pub(crate) fn count_purge_left(w: &Connection, batch: i64) -> Result<usize, StoreError> {
        let n = w.query_scalar_i64(
            "SELECT count(*) FROM purge_left WHERE batch = $b",
            &[("$b", Value::Int64(batch))],
        )?;
        Ok(n.unwrap_or(0) as usize)
    }

    // PRIVACY: SQLite hands a deleted rid out again; the trigger on captures takes every deleted rid out of purge_left, so a new capture with that rid stays.
    pub(crate) fn keep_purge_left(w: &Connection, rids: &[i64]) -> Result<i64, StoreError> {
        let tx = Self::begin_write(w)?;
        let batch = w
            .query_scalar_i64("SELECT coalesce(max(batch), 0) + 1 FROM purge_left", &[])?
            .unwrap_or(1);
        for chunk in rids.chunks(500) {
            w.exec_batch(&format!(
                "INSERT OR REPLACE INTO purge_left(rid, batch) SELECT rid, {batch} FROM captures WHERE rid IN ({})",
                in_list(chunk)
            ))?;
        }
        tx.commit()?;
        Ok(batch)
    }

    pub(crate) fn forget_purge_left(w: &Connection, rids: &[i64]) -> Result<(), StoreError> {
        w.exec_batch(&format!("DELETE FROM purge_left WHERE rid IN ({})", in_list(rids)))?;
        Ok(())
    }

    pub(crate) fn shorten_target(w: &Connection, space: &EmbeddingInfo) -> Result<Option<i32>, StoreError> {
        let v = w.query_scalar_string("SELECT v FROM meta WHERE k=$k", &[("$k", Value::Text(SHORTEN_KEY))])?;
        Ok(v.and_then(|v| {
            let mut parts = v.split('\n');
            let same = parts.next() == Some(space.model_id.as_str()) && parts.next() == Some(space.revision.as_str());
            if same { parts.next()?.parse().ok() } else { None }
        }))
    }

    pub(crate) fn keep_shorten_target(w: &Connection, info: &EmbeddingInfo) -> Result<(), StoreError> {
        let kept = Self::shorten_target(w, info)?;
        if kept.is_some_and(|d| d <= info.dim) {
            return Ok(());
        }
        w.execute(
            "INSERT OR REPLACE INTO meta(k, v) VALUES($k, $v)",
            &[
                ("$k", Value::Text(SHORTEN_KEY)),
                ("$v", Value::Text(&format!("{}\n{}\n{}", info.model_id, info.revision, info.dim))),
            ],
        )?;
        Ok(())
    }

    pub(crate) fn forget_shorten_target(w: &Connection) -> Result<(), StoreError> {
        w.execute("DELETE FROM meta WHERE k=$k", &[("$k", Value::Text(SHORTEN_KEY))])?;
        Ok(())
    }

    fn space_ids(w: &Connection, sql: &str, params: &[(&str, Value<'_>)]) -> Result<Vec<i64>, StoreError> {
        let mut stmt = w.prepare(sql)?;
        stmt.bind_all(params)?;
        let mut ids = Vec::new();
        while stmt.step()? {
            ids.push(stmt.get_i64(0)?);
        }
        Ok(ids)
    }

    pub(crate) fn index_rows_sql(w: &Connection, space: &EmbeddingInfo) -> Result<String, StoreError> {
        let own = Self::space_ids(
            w,
            "SELECT id FROM vecspaces WHERE model_id = $m AND revision = $r",
            &[
                ("$m", Value::Text(&space.model_id)),
                ("$r", Value::Text(&space.revision)),
            ],
        )?;
        let same_text = match space.text_revision.as_deref().filter(|s| !s.is_empty()) {
            Some(tr) => Self::space_ids(
                w,
                "SELECT id FROM vecspaces WHERE revision = $tr",
                &[("$tr", Value::Text(tr))],
            )?,
            None => Vec::new(),
        };
        Ok(format!(
            "SELECT rid, dim, bin, ts, kind, app_lc, site FROM vecidx
             WHERE +space IN ({}) OR (+space IN ({}) AND dim = {})",
            in_list(&own),
            in_list(&same_text),
            space.dim
        ))
    }

    fn stale_ocr_revs(r: &Connection, cur: &str) -> Result<Vec<Option<String>>, StoreError> {
        let mut out = vec![None, Some(String::new())];
        let mut stmt = r.prepare(&format!(
            "SELECT ocr_rev FROM {OCR_ROWS} AND ocr_rev > $last ORDER BY ocr_rev LIMIT 1"
        ))?;
        let better = better_ocr_revs(cur);
        let (failed, failed_better) = (unread_failed_rev(cur), better.map(unread_failed_rev));
        let mut last = String::new();
        let same_failure = |rev: &str| {
            rev == failed || failed_better.as_deref().is_some_and(|b| rev.starts_with(b))
        };
        loop {
            stmt.reset()?;
            stmt.bind_named("$last", Value::Text(&last))?;
            if !stmt.step()? {
                break;
            }
            let rev = stmt.get_string(0)?;
            if rev != cur
                && rev != WINDOWS_OCR_REV
                && !same_failure(&rev)
                && !rev.strip_prefix(HELD_OCR_REV).is_some_and(|r| same_failure(&format!("{UNREAD_OCR_REV}{r}")))
                && !better.is_some_and(|b| rev.starts_with(b))
            {
                out.push(Some(rev.clone()));
            }
            last = rev;
        }
        Ok(out)
    }

    // PRIVACY: a replay frame that was never read stays out; its video cannot be redacted this way.
    fn stale_ocr_where(rev: Option<&str>, not_aside: &str) -> String {
        let screens = if rev == Some(UNREAD_OCR_REV) { " AND kind = 0" } else { "" };
        format!("{OCR_ROWS} AND ocr_rev IS $rev{screens}{not_aside}")
    }

    pub(crate) fn count_stale_ocr_rows(r: &Connection, cur: &str, not_aside: &str) -> Result<i64, StoreError> {
        let mut n = 0;
        for rev in Self::stale_ocr_revs(r, cur)? {
            n += r
                .query_scalar_i64(
                    &format!("SELECT count(*) FROM {}", Self::stale_ocr_where(rev.as_deref(), not_aside)),
                    &[("$rev", rev.as_deref().into())],
                )?
                .unwrap_or(0);
        }
        Ok(n)
    }

    pub(crate) fn stale_ocr_rows(
        r: &Connection,
        cur: &str,
        limit: usize,
        not_aside: &str,
    ) -> Result<Vec<StaleOcrRow>, StoreError> {
        let mut rids = Vec::new();
        for rev in Self::stale_ocr_revs(r, cur)? {
            let mut stmt = r.prepare(&format!(
                "SELECT rid FROM {} ORDER BY rid LIMIT $limit",
                Self::stale_ocr_where(rev.as_deref(), not_aside)
            ))?;
            stmt.bind_all(&[
                ("$rev", rev.as_deref().into()),
                ("$limit", Value::Int64(limit as i64)),
            ])?;
            while stmt.step()? {
                rids.push(stmt.get_i64(0)?);
            }
        }
        rids.sort_unstable();
        rids.truncate(limit);
        let mut out = Vec::with_capacity(rids.len());
        let mut stmt = r.prepare(&format!(
            "SELECT rid, id, title, app, ocr_rev, {NO_TEXT} FROM captures WHERE rid IN ({}) ORDER BY rid",
            in_list(&rids)
        ))?;
        while stmt.step()? {
            out.push(StaleOcrRow {
                rid: stmt.get_i64(0)?,
                id: stmt.get_string(1)?,
                title: stmt.get_string(2)?,
                app: stmt.get_string(3)?,
                unread: never_read(stmt.get_opt_string(4)?.as_deref(), stmt.get_i64(5)? != 0),
            });
        }
        Ok(out)
    }

    pub(crate) fn count_rows(w: &Connection) -> Result<(i64, i64), StoreError> {
        let rows = w
            .query_scalar_i64("SELECT count(*) FROM captures WHERE state=1", &[])?
            .unwrap_or(0);
        let vectors = w
            .query_scalar_i64("SELECT count(*) FROM vectors", &[])?
            .unwrap_or(0);
        Ok((rows, vectors))
    }

    // PRIVACY: names the newest keyframe file as it was at the clean stop, so a restored store.db next to newer keyframe files does not count as clean.
    fn newest_keyframe_file(&self) -> String {
        let Some(month) = self.kf_months().pop() else {
            return "none".to_string();
        };
        let meta = std::fs::metadata(self.kf_path(&month)).ok();
        let changed = meta
            .as_ref()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_millis());
        format!("{month}|{}|{changed}", meta.map_or(0, |m| m.len()))
    }

    // PRIVACY: the mark is taken away and synced to disk before the first write, so after a crash or power loss the next start looks for keyframes whose capture is gone. If it cannot be taken away (full disk), the sweep runs, and the triggers on captures still remove it with the first change.
    pub(crate) fn take_keyframes_clean(&self, w: &Connection) -> Result<bool, StoreError> {
        let Some(mark) =
            w.query_scalar_string("SELECT v FROM meta WHERE k=$k", &[("$k", Value::Text(KF_CLEAN_KEY))])?
        else {
            return Ok(false);
        };
        w.exec_batch("PRAGMA synchronous=FULL")?;
        let res = w.execute("DELETE FROM meta WHERE k=$k", &[("$k", Value::Text(KF_CLEAN_KEY))]);
        w.exec_batch("PRAGMA synchronous=NORMAL")?;
        if let Err(e) = res {
            Log::warn_err("clean-stop mark not removed", &e.to_string());
            return Ok(false);
        }
        Ok(mark == self.newest_keyframe_file())
    }

    pub(crate) fn mark_keyframes_clean(&self, w: &Connection) -> Result<(), StoreError> {
        w.execute(
            "INSERT OR REPLACE INTO meta(k, v) VALUES($k, $v)",
            &[
                ("$k", Value::Text(KF_CLEAN_KEY)),
                ("$v", Value::Text(&self.newest_keyframe_file())),
            ],
        )?;
        Ok(())
    }
}
