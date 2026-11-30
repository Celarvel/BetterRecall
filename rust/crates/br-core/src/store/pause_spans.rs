// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! MCP capture pauses (plan 0.4.2 item 7.4): kept so the timeline can mark the gap
//! ("Capture paused by <client>"). Purged with the captures of the same window and by retention.

use br_contracts::PauseSpan;
use chrono::{DateTime, Utc};

use crate::sqlite::{Connection, Value};
use crate::store::StoreError;
use crate::store::encrypted_store::{EncryptedStore, ms_to_utc};

impl EncryptedStore {
    pub(crate) fn migrate_pause_spans(w: &Connection) -> Result<(), StoreError> {
        w.exec_batch(
            "CREATE TABLE IF NOT EXISTS pause_spans(seq INTEGER PRIMARY KEY, start INTEGER NOT NULL, end INTEGER NOT NULL, label TEXT NOT NULL);
             CREATE INDEX IF NOT EXISTS ix_pause_spans_start ON pause_spans(start);",
        )?;
        Ok(())
    }

    /// Records a pause from `from` to its planned end; an open span ends where this one starts.
    pub fn add_pause_span(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        label: &str,
    ) -> Result<(), StoreError> {
        self.end_pause_spans(from)?;
        let label: String = label.chars().take(200).collect();
        let st = self.wl.lock();
        st.w()?.execute(
            "INSERT INTO pause_spans(start, end, label) VALUES($s, $e, $l)",
            &[
                ("$s", Value::Int64(from.timestamp_millis())),
                ("$e", Value::Int64(to.max(from).timestamp_millis())),
                ("$l", Value::Text(&label)),
            ],
        )?;
        Ok(())
    }

    /// Ends every span still running at `now` (capture resumed early).
    pub fn end_pause_spans(&self, now: DateTime<Utc>) -> Result<usize, StoreError> {
        let st = self.wl.lock();
        let ms = now.timestamp_millis();
        Ok(st.w()?.execute(
            "UPDATE pause_spans SET end = $n WHERE end > $n AND start <= $n",
            &[("$n", Value::Int64(ms))],
        )?)
    }

    /// Spans that overlap `[from, to]`, oldest first.
    pub fn pause_spans(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Vec<PauseSpan>, StoreError> {
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        let mut stmt = r.prepare(
            "SELECT start, end, label FROM pause_spans WHERE start <= $t AND end >= $f ORDER BY start LIMIT 1000",
        )?;
        stmt.bind_named("$f", Value::Int64(from.timestamp_millis()))?;
        stmt.bind_named("$t", Value::Int64(to.timestamp_millis()))?;
        let mut out = Vec::new();
        while stmt.step()? {
            out.push(PauseSpan {
                from: ms_to_utc(stmt.get_i64(0)?),
                to: ms_to_utc(stmt.get_i64(1)?),
                by: stmt.get_string(2)?,
            });
        }
        Ok(out)
    }

    pub(crate) fn delete_pause_spans_locked(
        w: &Connection,
        from_ms: i64,
        to_ms: i64,
    ) -> Result<(), StoreError> {
        w.execute(
            "DELETE FROM pause_spans WHERE start <= $t AND end >= $f",
            &[("$f", Value::Int64(from_ms)), ("$t", Value::Int64(to_ms))],
        )?;
        Ok(())
    }
}
