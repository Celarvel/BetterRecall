// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Screens whose AI work is done again because the device that did it answered wrong. They stay visible to the user, and connected apps and AI do not get them until the work is done.

use super::*;

pub const REDO_READ: i32 = 1;
pub const REDO_CHECK: i32 = 2;
const REDO_FLAGGED: i32 = 4;
const REDO_TRIES: i64 = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedoRow {
    pub rid: i64,
    pub id: String,
    pub title: String,
}

impl EncryptedStore {
    pub(super) fn migrate_redo(w: &Connection) -> Result<(), StoreError> {
        w.exec_batch(
            "CREATE TABLE IF NOT EXISTS redo_queue(rid INTEGER PRIMARY KEY, what INTEGER NOT NULL, tries INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE IF NOT EXISTS ai_done(rid INTEGER PRIMARY KEY, at INTEGER NOT NULL);
             CREATE INDEX IF NOT EXISTS ix_ai_done_at ON ai_done(at);
             CREATE TRIGGER IF NOT EXISTS captures_redo_gone AFTER DELETE ON captures
             BEGIN DELETE FROM redo_queue WHERE rid = old.rid; DELETE FROM ai_done WHERE rid = old.rid; END;",
        )?;
        Ok(())
    }

    // PRIVACY: when the AI work on a screen ended is not in the history itself. It is noted while the AI models may move, so a screen checked long after it was taken is still found.
    pub fn note_ai_times(&self, on: bool) {
        self.ai_times.store(on, Ordering::Release);
    }

    pub(super) fn note_ai_done(&self, w: &Connection, rid: i64) -> Result<(), StoreError> {
        if self.ai_times.load(Ordering::Acquire) {
            w.execute(
                "INSERT INTO ai_done(rid, at) VALUES($rid, $at) ON CONFLICT(rid) DO UPDATE SET at=excluded.at",
                &[("$rid", Value::Int64(rid)), ("$at", Value::Int64(Utc::now().timestamp_millis()))],
            )?;
        }
        Ok(())
    }

    pub fn forget_ai_times(&self, before_ms: i64) -> Result<usize, StoreError> {
        let st = self.wl.lock();
        st.check_open()?;
        Ok(st.w()?.execute("DELETE FROM ai_done WHERE at < $at", &[("$at", Value::Int64(before_ms))])?)
    }

    fn count_redo(&self, r: &Connection) -> Result<(), StoreError> {
        let n = r.query_scalar_i64("SELECT count(*) FROM redo_queue", &[])?.unwrap_or(0);
        self.redo_rows.store(n, Ordering::Release);
        Ok(())
    }

    pub(super) fn load_redo(&self, w: &Connection) -> Result<(), StoreError> {
        self.count_redo(w)
    }

    // PRIVACY: a hidden screen is left out: it is checked before it gets visible anyway.
    pub fn queue_redo(&self, from_ms: i64, to_ms: i64, what: i32) -> Result<usize, StoreError> {
        let st = self.wl.lock();
        st.check_open()?;
        let w = st.w()?;
        let tx = Self::begin_write(w)?;
        let n = w.execute(
            "INSERT INTO redo_queue(rid, what)
             SELECT rid, CASE WHEN has_keyframe = 1 THEN $what ELSE $what & 1 END FROM captures
             WHERE kind IN (0, 2) AND state = 1 AND (has_keyframe = 1 OR ($what & 1) <> 0)
               AND rid IN (SELECT rid FROM captures WHERE ts >= $from AND ts <= $to
                           UNION SELECT rid FROM ai_done WHERE at >= $from AND at <= $to)
             ON CONFLICT(rid) DO UPDATE SET what = (redo_queue.what | excluded.what), tries = 0",
            &[("$what", Value::Int(what)), ("$from", Value::Int64(from_ms)), ("$to", Value::Int64(to_ms))],
        )?;
        self.count_redo(w)?;
        tx.commit()?;
        Ok(n)
    }

    pub fn queue_redo_first(&self, id: &str, what: i32) -> Result<bool, StoreError> {
        let st = self.wl.lock();
        st.check_open()?;
        let w = st.w()?;
        let n = w.execute(
            "INSERT INTO redo_queue(rid, what, tries)
             SELECT rid, $what, -1 FROM captures WHERE id = $id AND kind IN (0, 2) AND state = 1 AND has_keyframe = 1
             ON CONFLICT(rid) DO UPDATE SET what = (redo_queue.what | excluded.what), tries = -1",
            &[("$what", Value::Int(what)), ("$id", Value::Text(id))],
        )?;
        self.count_redo(w)?;
        Ok(n > 0)
    }

    pub fn queue_vectors_again(&self, from_ms: i64, to_ms: i64) -> Result<usize, StoreError> {
        let st = self.wl.lock();
        st.check_open()?;
        Ok(st.w()?.execute(
            "INSERT OR IGNORE INTO jobs(rid, created)
             SELECT rid, $now FROM captures
             WHERE state = 1
               AND rid IN (SELECT rid FROM captures WHERE ts >= $from AND ts <= $to
                           UNION SELECT rid FROM ai_done WHERE at >= $from AND at <= $to)
               AND ((kind IN (0, 2) AND has_keyframe = 1) OR (kind = 1 AND text IS NOT NULL AND text <> ''))",
            &[
                ("$now", Value::Int64(Utc::now().timestamp_millis())),
                ("$from", Value::Int64(from_ms)),
                ("$to", Value::Int64(to_ms)),
            ],
        )?)
    }

    pub fn redo_waiting(&self) -> i64 {
        self.redo_rows.load(Ordering::Acquire)
    }

    // PRIVACY: an error counts as "everything waits" for the callers.
    pub fn withheld_ids(&self) -> Result<HashSet<String>, StoreError> {
        let mut ids = HashSet::new();
        if self.redo_waiting() == 0 {
            return Ok(ids);
        }
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        let mut stmt = r.prepare("SELECT c.id FROM redo_queue q JOIN captures c ON c.rid = q.rid")?;
        while stmt.step()? {
            ids.insert(stmt.get_string(0)?);
        }
        Ok(ids)
    }

    pub fn keep_shareable<T>(&self, rows: &mut Vec<T>, id: impl Fn(&T) -> &str) {
        if self.redo_waiting() == 0 {
            return;
        }
        match self.withheld_ids() {
            Ok(ids) => rows.retain(|r| !ids.contains(id(r))),
            Err(e) => {
                Log::warn_err("screens waiting for a new check", &e.to_string());
                rows.clear();
            }
        }
    }

    pub fn is_withheld(&self, id: &str) -> bool {
        self.redo_waiting() > 0 && self.redo_bits(id).unwrap_or(REDO_READ) != 0
    }

    fn redo_bits(&self, id: &str) -> Result<i32, StoreError> {
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        Ok(r.query_scalar_i64(
            "SELECT q.what FROM captures c JOIN redo_queue q ON q.rid = c.rid WHERE c.id = $id",
            &[("$id", Value::Text(id))],
        )?
        .unwrap_or(0) as i32)
    }

    pub fn needs_recheck(&self, id: &str) -> bool {
        self.redo_waiting() > 0 && self.redo_bits(id).unwrap_or(REDO_CHECK) & REDO_CHECK != 0
    }

    pub fn redo_read_batch(&self, limit: usize) -> Result<Vec<RedoRow>, StoreError> {
        let mut rows = Vec::new();
        if self.redo_waiting() == 0 {
            return Ok(rows);
        }
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        let not_aside = self.not_aside_sql(r, "c.")?;
        let mut stmt = r.prepare(&format!(
            "SELECT c.rid, c.id, c.title FROM redo_queue q CROSS JOIN captures c ON c.rid = q.rid
             WHERE (q.what & {REDO_READ}) <> 0 AND q.tries < {REDO_TRIES} AND c.state = 1 AND c.has_keyframe = 1{not_aside}
             ORDER BY q.tries, c.ts DESC LIMIT $n"
        ))?;
        stmt.bind_named("$n", Value::Int64(limit as i64))?;
        while stmt.step()? {
            rows.push(RedoRow { rid: stmt.get_i64(0)?, id: stmt.get_string(1)?, title: stmt.get_string(2)? });
        }
        Ok(rows)
    }

    pub fn redo_failed(&self, rid: i64) -> Result<(), StoreError> {
        let st = self.wl.lock();
        st.check_open()?;
        st.w()?.execute("UPDATE redo_queue SET tries = tries + 1 WHERE rid = $rid", &[("$rid", Value::Int64(rid))])?;
        Ok(())
    }

    pub fn redo_done(&self, id: &str, what: i32) -> Result<(), StoreError> {
        let st = self.wl.lock();
        st.check_open()?;
        let w = st.w()?;
        let tx = Self::begin_write(w)?;
        w.execute(
            "UPDATE redo_queue SET what = (what & ~$what), tries = 0 WHERE rid = (SELECT rid FROM captures WHERE id = $id)",
            &[("$what", Value::Int(what)), ("$id", Value::Text(id))],
        )?;
        w.exec_batch("DELETE FROM redo_queue WHERE what = 0")?;
        self.count_redo(w)?;
        tx.commit()?;
        Ok(())
    }

    // PRIVACY: the filter would have dropped this screen, but the user already sees it, so it is neither deleted nor hidden. Connected apps and AI never get it.
    pub fn recheck_flagged(&self, id: &str) -> Result<(), StoreError> {
        let mut st = self.wl.lock();
        st.check_open()?;
        let Some(rid) = rid_of(st.w()?, id)? else {
            return Ok(());
        };
        {
            let w = st.w()?;
            let tx = Self::begin_write(w)?;
            w.execute(
                &format!("UPDATE redo_queue SET what = ((what & ~{REDO_CHECK}) | {REDO_FLAGGED}), tries = 0 WHERE rid = $rid"),
                &[("$rid", Value::Int64(rid))],
            )?;
            w.execute("DELETE FROM jobs WHERE rid = $rid", &[("$rid", Value::Int64(rid))])?;
            tx.commit()?;
        }
        st.inflight.remove(&rid);
        Ok(())
    }

    pub fn queue_rechecks(&self) -> Result<usize, StoreError> {
        if self.redo_waiting() == 0 {
            return Ok(0);
        }
        let st = self.wl.lock();
        st.check_open()?;
        let w = st.w()?;
        let tx = Self::begin_write(w)?;
        let due = format!(
            "SELECT q.rid FROM redo_queue q JOIN captures c ON c.rid = q.rid
             WHERE (q.what & {REDO_CHECK}) <> 0 AND q.tries < {REDO_TRIES} AND c.state = 1 AND c.has_keyframe = 1
               AND q.rid NOT IN (SELECT rid FROM jobs)"
        );
        let mut rids = Vec::new();
        {
            let mut stmt = w.prepare(&due)?;
            while stmt.step()? {
                rids.push(stmt.get_i64(0)?);
            }
        }
        let now = Utc::now().timestamp_millis();
        let mut n = 0;
        for chunk in rids.chunks(500) {
            let list = in_list(chunk);
            w.exec_batch(&format!("UPDATE redo_queue SET tries = tries + 1 WHERE rid IN ({list})"))?;
            n += w.execute(
                &format!("INSERT OR IGNORE INTO jobs(rid, created) SELECT rid, $now FROM redo_queue WHERE rid IN ({list})"),
                &[("$now", Value::Int64(now))],
            )?;
        }
        tx.commit()?;
        Ok(n)
    }
}
