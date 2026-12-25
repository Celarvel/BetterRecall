// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Index version: one integer in `meta` that names the generation of our own search model that made the vectors. It only goes up. A label `index-N` on the space or on a row is a lower limit for it; a missing or unreadable number counts as that limit, or as 1.

use std::sync::atomic::Ordering;
use std::thread;

use br_contracts::EmbeddingInfo;
use br_contracts::embedding_models::{MODEL_ID_BETTERRECALL_1_0, is_own_model};
use chrono::Utc;

use crate::log::Log;
use crate::sqlite::{Connection, Value};
use crate::store::StoreError;
use crate::store::encrypted_store::{EncryptedStore, FTS_REBUILD_PAUSE, TRUNCATE_BATCH_ROWS, in_list, read_space};

pub const INDEX_VERSION_KEY: &str = "index_version";
pub const META_REINDEX_ACTIVE: &str = "reindex_active";
pub const REINDEX_EMBED_ONLY: &str = "embed";
const LABEL: &str = "index-";

fn parse(v: &str) -> Option<i32> {
    let plain = !v.is_empty() && v.len() <= 9 && v.bytes().all(|b| b.is_ascii_digit());
    v.parse().ok().filter(|n| plain && *n >= 1)
}

fn has_table(c: &Connection, name: &str) -> Result<bool, StoreError> {
    Ok(c.query_scalar_i64("SELECT 1 FROM sqlite_master WHERE type='table' AND name=$n", &[("$n", Value::Text(name))])?.is_some())
}

fn from_labels(c: &Connection) -> Result<Option<i32>, StoreError> {
    let mut labels: Vec<(String, String)> = read_space(c)?.into_iter().map(|s| (s.model_id, s.revision)).collect();
    if has_table(c, "vecspaces")? {
        let mut stmt = c.prepare("SELECT model_id, revision FROM vecspaces")?;
        while stmt.step()? {
            labels.push((stmt.get_string(0)?, stmt.get_string(1)?));
        }
    }
    let mut least = 1;
    for (_, revision) in labels.iter().filter(|(model, _)| is_own_model(model)) {
        if let Some(n) = revision.strip_prefix(LABEL) {
            let Some(n) = parse(n) else {
                return Ok(None);
            };
            least = least.max(n);
        }
    }
    Ok(Some(least))
}

// PRIVACY: None = neither the number nor the labels say which generation made the vectors; such a history is not touched.
pub(crate) fn read(c: &Connection) -> Result<Option<i32>, StoreError> {
    if !has_table(c, "meta")? {
        return Ok(Some(1));
    }
    let v = c.query_scalar_string("SELECT CAST(v AS TEXT) FROM meta WHERE k=$k", &[("$k", Value::Text(INDEX_VERSION_KEY))])?;
    let least = from_labels(c)?;
    Ok(match v.as_deref().and_then(parse) {
        Some(n) => Some(n.max(least.unwrap_or(1))),
        None => least,
    })
}

pub(crate) fn write(w: &Connection, version: i32) -> Result<(), StoreError> {
    w.execute(
        "INSERT INTO meta(k, v) VALUES($k, $v) ON CONFLICT(k) DO UPDATE SET v=excluded.v WHERE v IS NOT excluded.v",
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
        // LOCK: set before the change, so a raise that cannot be written never compares vectors of two generations.
        if version > history {
            self.other_index.store(true, Ordering::Release);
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
                revision: format!("{LABEL}{version}"),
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
                if is_own_model(&model) && !revision.starts_with(LABEL) && (model != label.model_id || revision != label.revision) {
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
