// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! The queue of captures that wait for their vector.

use super::*;

impl EncryptedStore {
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

    pub(super) fn queue_short_vectors(w: &Connection, info: &EmbeddingInfo) -> Result<(), StoreError> {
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
    pub(super) fn shorten_vectors_ahead(&self, info: &EmbeddingInfo) -> Result<bool, StoreError> {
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

    pub(super) fn is_leased(&self, st: &WriteState, rid: i64, now: i64) -> bool {
        let timeout = self.embedding_lease_timeout_ms.load(Ordering::Relaxed);
        st.inflight.get(&rid).is_some_and(|&at| now - at < timeout)
    }

    pub fn take_pending_embeddings(&self, max: usize) -> Result<Vec<PendingJob>, StoreError> {
        self.take_embeddings(max, false)
    }

    pub fn take_new_embeddings(&self, max: usize) -> Result<Vec<PendingJob>, StoreError> {
        self.take_embeddings(max, true)
    }

    pub(super) fn take_embeddings(&self, max: usize, new_only: bool) -> Result<Vec<PendingJob>, StoreError> {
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
    pub(super) fn take_readable(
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

    pub(super) fn read_job_image(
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

    pub(super) fn read_job_rows(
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
                self.note_ai_done(w, rid)?;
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

    pub(super) fn settle(&self, id: &str, gave_up: bool) -> Result<(), StoreError> {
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
                self.note_ai_done(w, rid)?;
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

    pub(super) fn fail_locked(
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
}
