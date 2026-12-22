// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Side table `vecidx` with the sign bits and filter fields of every vector, the partial indexes that go with it, and the clean-stop mark of the keyframe files.

use br_contracts::EmbeddingInfo;
use br_contracts::ocr_models::{UNREAD_OCR_REV, WINDOWS_OCR_REV};

use crate::sqlite::{Connection, Value};
use crate::store::StoreError;
use crate::store::encrypted_store::{EncryptedStore, StaleOcrRow, in_list};

const KF_CLEAN_KEY: &str = "kf_clean";

pub(crate) const OCR_ROWS: &str =
    "captures INDEXED BY ix_captures_ocr WHERE kind IN (0, 2) AND state = 1 AND has_keyframe = 1";

// PRIVACY: vecidx holds sign bits, app and site names. The triggers live in the file, so every delete in vectors, also one by an older version, removes the row here in the same transaction.
const SIDE_SCHEMA: &str = "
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
    CREATE INDEX IF NOT EXISTS ix_captures_facets ON captures(ts, app_lc, app, site) WHERE state = 1;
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
      UPDATE vecidx SET dim = new.dim, bin = new.bin,
        space = (SELECT id FROM vecspaces WHERE model_id = new.model_id AND revision = new.revision)
        WHERE rid = new.rid;
    END;
    CREATE TRIGGER IF NOT EXISTS vectors_side_deleted AFTER DELETE ON vectors BEGIN
      DELETE FROM vecidx WHERE rid = old.rid;
    END;
    CREATE TRIGGER IF NOT EXISTS captures_kf_added AFTER INSERT ON captures BEGIN
      DELETE FROM meta WHERE k = 'kf_clean';
    END;
    CREATE TRIGGER IF NOT EXISTS captures_kf_deleted AFTER DELETE ON captures BEGIN
      DELETE FROM meta WHERE k = 'kf_clean';
    END;";

impl EncryptedStore {
    pub(crate) fn migrate_side_index(w: &Connection) -> Result<(), StoreError> {
        let tx = Self::begin_write(w)?;
        w.exec_batch(SIDE_SCHEMA)?;
        if w.query_scalar_string("SELECT v FROM meta WHERE k='vecidx'", &[])?
            .is_none()
        {
            w.exec_batch(
                "DELETE FROM vecidx;
                 INSERT OR IGNORE INTO vecspaces(model_id, revision) SELECT DISTINCT model_id, revision FROM vectors;
                 INSERT INTO vecidx(rid, space, dim, ts, kind, app_lc, site, bin)
                   SELECT v.rid, s.id, v.dim, c.ts, c.kind, c.app_lc, c.site, v.bin
                   FROM vectors v CROSS JOIN captures c ON c.rid = v.rid
                   CROSS JOIN vecspaces s ON s.model_id = v.model_id AND s.revision = v.revision;
                 INSERT OR REPLACE INTO meta(k, v) VALUES('vecidx', '1');",
            )?;
        }
        tx.commit()?;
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
        let mut last = String::new();
        loop {
            stmt.reset()?;
            stmt.bind_named("$last", Value::Text(&last))?;
            if !stmt.step()? {
                break;
            }
            let rev = stmt.get_string(0)?;
            if rev != cur && rev != UNREAD_OCR_REV && rev != WINDOWS_OCR_REV {
                out.push(Some(rev.clone()));
            }
            last = rev;
        }
        Ok(out)
    }

    pub(crate) fn count_stale_ocr_rows(r: &Connection, cur: &str) -> Result<i64, StoreError> {
        let mut n = 0;
        for rev in Self::stale_ocr_revs(r, cur)? {
            n += r
                .query_scalar_i64(
                    &format!("SELECT count(*) FROM {OCR_ROWS} AND ocr_rev IS $rev"),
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
    ) -> Result<Vec<StaleOcrRow>, StoreError> {
        let mut rids = Vec::new();
        for rev in Self::stale_ocr_revs(r, cur)? {
            let mut stmt = r.prepare(&format!(
                "SELECT rid FROM {OCR_ROWS} AND ocr_rev IS $rev ORDER BY rid LIMIT $limit"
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
            "SELECT rid, id, title, app FROM captures WHERE rid IN ({}) ORDER BY rid",
            in_list(&rids)
        ))?;
        while stmt.step()? {
            out.push(StaleOcrRow {
                rid: stmt.get_i64(0)?,
                id: stmt.get_string(1)?,
                title: stmt.get_string(2)?,
                app: stmt.get_string(3)?,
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

    // PRIVACY: the mark is taken away and synced to disk before the first write, so after a crash or power loss the next start looks for keyframes whose capture is gone.
    pub(crate) fn take_keyframes_clean(w: &Connection) -> Result<bool, StoreError> {
        if w.query_scalar_string("SELECT v FROM meta WHERE k=$k", &[("$k", Value::Text(KF_CLEAN_KEY))])?
            .is_none()
        {
            return Ok(false);
        }
        w.exec_batch("PRAGMA synchronous=FULL")?;
        let res = w.execute("DELETE FROM meta WHERE k=$k", &[("$k", Value::Text(KF_CLEAN_KEY))]);
        w.exec_batch("PRAGMA synchronous=NORMAL")?;
        res?;
        Ok(true)
    }

    pub(crate) fn mark_keyframes_clean(w: &Connection) -> Result<(), StoreError> {
        w.execute(
            "INSERT OR REPLACE INTO meta(k, v) VALUES($k, '1')",
            &[("$k", Value::Text(KF_CLEAN_KEY))],
        )?;
        Ok(())
    }
}
