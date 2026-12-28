// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Deletes by the user, by age and by size.

use super::*;

impl EncryptedStore {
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
    pub(super) fn delete_rows_skipping_locked(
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
    pub(super) fn delete_bulk(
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
    pub(super) fn purge_set_aside_of_slice_locked(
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
    pub(super) fn finish_stopped_purge(&self, cancel: Option<&AtomicBool>) -> bool {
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

    pub(super) fn scope_parts(c: &Connection, scope: &PurgeScope) -> Result<Vec<ScopePart>, StoreError> {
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

    pub(super) fn select_scope(w: &Connection, scope: &PurgeScope) -> Result<Vec<i64>, StoreError> {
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
    pub(super) fn fence_and_wipe_traces_locked(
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
}
