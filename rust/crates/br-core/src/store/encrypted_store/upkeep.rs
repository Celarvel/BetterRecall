// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Size, statistics and maintenance.

use super::*;

impl EncryptedStore {
    pub(crate) fn file_size(p: &Path) -> i64 {
        fs::metadata(p).map(|m| m.len() as i64).unwrap_or(0)
    }

    pub(super) fn keyframe_bytes(&self, c: &Connection) -> i64 {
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

    pub(super) fn run_maintenance_steps(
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

    pub(super) fn sweep_orphan_keyframes(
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

    pub(super) fn delete_orphan_keyframes_locked(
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
}
