// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Index version: one integer in `meta` that names the generation of our own search model that made the vectors. It only goes up. Missing = 1, unreadable = newer than this app.

use std::sync::atomic::Ordering;
use std::thread;

use br_contracts::EmbeddingInfo;
use br_contracts::embedding_models::{MODEL_ID_BETTERRECALL_1_0, is_own_model};
use chrono::Utc;

use crate::log::Log;
use crate::sqlite::{Connection, Value};
use crate::store::StoreError;
use crate::store::encrypted_store::{EncryptedStore, FTS_REBUILD_PAUSE, TRUNCATE_BATCH_ROWS, in_list};

pub const INDEX_VERSION_KEY: &str = "index_version";
pub const META_REINDEX_ACTIVE: &str = "reindex_active";
pub const REINDEX_EMBED_ONLY: &str = "embed";

pub(crate) fn parse(v: Option<&str>) -> Option<i32> {
    let Some(v) = v else {
        return Some(1);
    };
    let plain = !v.is_empty() && v.len() <= 9 && v.bytes().all(|b| b.is_ascii_digit());
    v.parse().ok().filter(|n| plain && *n >= 1)
}

pub(crate) fn read(c: &Connection) -> Result<Option<i32>, StoreError> {
    if c.query_scalar_i64("SELECT 1 FROM sqlite_master WHERE type='table' AND name='meta'", &[])?.is_none() {
        return Ok(Some(1));
    }
    let v = c.query_scalar_string("SELECT CAST(v AS TEXT) FROM meta WHERE k=$k", &[("$k", Value::Text(INDEX_VERSION_KEY))])?;
    Ok(parse(v.as_deref()))
}

pub(crate) fn write(w: &Connection, version: i32) -> Result<(), StoreError> {
    w.execute(
        "INSERT INTO meta(k, v) VALUES($k, $v) ON CONFLICT(k) DO UPDATE SET v=excluded.v WHERE v<>excluded.v",
        &[("$k", Value::Text(INDEX_VERSION_KEY)), ("$v", Value::Text(&version.to_string()))],
    )?;
    Ok(())
}

pub(crate) fn plan_reindex(w: &Connection) -> Result<(), StoreError> {
    w.execute(
        "INSERT OR IGNORE INTO meta(k, v) VALUES($k, $v)",
        &[("$k", Value::Text(META_REINDEX_ACTIVE)), ("$v", Value::Text(REINDEX_EMBED_ONLY))],
    )?;
    Ok(())
}

pub(crate) fn check(c: &Connection, app: i32) -> Result<(), StoreError> {
    match read(c)? {
        Some(v) if v <= app => Ok(()),
        history => Err(StoreError::NewerIndex { history, app }),
    }
}

impl EncryptedStore {
    pub fn index_version(&self) -> Result<i32, StoreError> {
        let st = self.wl.lock();
        let app = self.app_index;
        read(st.w()?)?.ok_or(StoreError::NewerIndex { history: None, app })
    }

    pub fn ensure_own_space(&self, info: &EmbeddingInfo, version: i32) -> Result<EmbeddingInfo, StoreError> {
        let history = self.index_version()?;
        if version > self.app_index || version < history {
            self.other_index.store(true, Ordering::Release);
            return Err(StoreError::IndexModel { model: version, history, app: self.app_index });
        }
        let label = self.own_label(info, version);
        let mut joined = 0;
        if version == 1 {
            while let n @ 1.. = self.join_own_rows(&label)? {
                joined += n;
                thread::sleep(FTS_REBUILD_PAUSE);
            }
        }
        self.enter_space(&label, Some(version))?;
        if joined > 0 {
            Log::info(&format!("{joined} vectors of other releases of the search model are used as they are"));
            let st = self.wl.lock();
            let _rl = self.rl.lock().expect("rl");
            self.load_index_locked(&st)?;
        }
        Ok(label)
    }

    fn own_label(&self, info: &EmbeddingInfo, version: i32) -> EmbeddingInfo {
        if version > 1 {
            return EmbeddingInfo {
                model_id: MODEL_ID_BETTERRECALL_1_0.to_string(),
                revision: format!("index-{version}"),
                text_revision: None,
                ..info.clone()
            };
        }
        match self.space() {
            Some(s) if is_own_model(&s.model_id) => EmbeddingInfo {
                model_id: s.model_id,
                revision: s.revision,
                text_revision: s.text_revision.or_else(|| info.text_revision.clone()),
                ..info.clone()
            },
            _ => info.clone(),
        }
    }

    // LOCK: the writer lock is free between batches. Each batch is complete in itself, so a stopped run goes on at the next start.
    fn join_own_rows(&self, label: &EmbeddingInfo) -> Result<usize, StoreError> {
        let st = self.wl.lock();
        let w = st.w()?;
        let mut others = Vec::new();
        {
            let mut stmt = w.prepare(
                "SELECT id, model_id, revision FROM vecspaces s WHERE EXISTS(SELECT 1 FROM vecidx v WHERE v.space = s.id)",
            )?;
            while stmt.step()? {
                let (id, model, revision) = (stmt.get_i64(0)?, stmt.get_string(1)?, stmt.get_string(2)?);
                if is_own_model(&model) && (model != label.model_id || revision != label.revision) {
                    others.push(id);
                }
            }
        }
        if others.is_empty() {
            return Ok(0);
        }
        let n = Self::truncate_vectors(w, label.dim)?;
        if n > 0 {
            return Ok(n);
        }
        let mut rids = Vec::new();
        {
            let mut stmt = w.prepare(&format!("SELECT rid FROM vecidx WHERE space IN ({}) LIMIT $n", in_list(&others)))?;
            stmt.bind_named("$n", Value::Int64(TRUNCATE_BATCH_ROWS))?;
            while stmt.step()? {
                rids.push(stmt.get_i64(0)?);
            }
        }
        let rows = in_list(&rids);
        let tx = Self::begin_write(w)?;
        w.execute(
            &format!("UPDATE vectors SET model_id=$m, revision=$r WHERE rid IN ({rows})"),
            &[("$m", Value::Text(&label.model_id)), ("$r", Value::Text(&label.revision))],
        )?;
        w.execute(
            &format!(
                "INSERT OR IGNORE INTO jobs(rid, created)
                 SELECT c.rid, $now FROM captures c JOIN vecidx v ON v.rid = c.rid
                 WHERE c.rid IN ({rows}) AND v.dim < $d AND c.state = 1
                   AND ((c.kind IN (0, 2) AND c.has_keyframe = 1) OR (c.kind = 1 AND c.text IS NOT NULL AND c.text <> ''))"
            ),
            &[("$now", Value::Int64(Utc::now().timestamp_millis())), ("$d", Value::Int(label.dim))],
        )?;
        tx.commit()?;
        Ok(rids.len())
    }
}
