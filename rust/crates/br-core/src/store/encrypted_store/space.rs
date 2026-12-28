// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! The embedding space and the switch to another model.

use super::*;

impl EncryptedStore {
    pub(super) fn in_space(space: &Option<EmbeddingInfo>, model: &str, revision: &str) -> bool {
        space
            .as_ref()
            .is_some_and(|s| s.model_id == model && s.revision == revision)
    }

    pub fn ensure_embedding_space(&self, info: &EmbeddingInfo) -> Result<(), StoreError> {
        self.enter_space(info, None)
    }

    pub(crate) fn enter_space(&self, info: &EmbeddingInfo, version: Option<i32>) -> Result<(), StoreError> {
        self.change_space(info, version)?;
        self.other_index.store(false, Ordering::Release);
        Ok(())
    }

    pub(super) fn change_space(&self, info: &EmbeddingInfo, version: Option<i32>) -> Result<(), StoreError> {
        if info.dim <= 0 || info.dim > 8192 {
            return Err(StoreError::InvalidArgument("Bad dim.".to_string()));
        }
        while self.shorten_vectors_ahead(info)? {
            thread::sleep(FTS_REBUILD_PAUSE);
        }
        let mut st = self.wl.lock();
        st.check_open()?;
        let old = st.space.clone();
        let raised = match version {
            Some(v) => index_version::read(st.w()?)?.is_some_and(|h| v > h),
            None => false,
        };
        if let Some(ref old_space) = old
            && old_space.model_id == info.model_id
            && old_space.revision == info.revision
        {
            if let Some(v) = version {
                index_version::write(st.w()?, v)?;
            }
            if info.dim < old_space.dim {
                while Self::truncate_vectors(st.w()?, info.dim)? > 0 {}
                Log::info(&format!("vectors shortened to {}-d", info.dim));
            }
            let stopped_at = Self::shorten_target(st.w()?, info)?;
            if info.dim > old_space.dim || stopped_at.is_some_and(|d| d < info.dim) {
                Self::queue_short_vectors(st.w()?, info)?;
            }
            if info.dim != old_space.dim || info.text_revision != old_space.text_revision {
                write_space(st.w()?, info)?;
                st.space = Some(info.clone());
                if info.dim != old_space.dim {
                    Log::info(&format!("embedding dim {} -> {}", old_space.dim, info.dim));
                }
            }
            if stopped_at.is_some() {
                Self::forget_shorten_target(st.w()?)?;
            }
            if info.dim < old_space.dim {
                let _rl = self.rl.lock().expect("rl");
                self.load_index_locked(&st)?;
            }
            return Ok(());
        }

        if old.is_none() {
            let other = st
                .w()?
                .query_scalar_i64(
                    "SELECT count(*) FROM vecidx WHERE space IN (SELECT id FROM vecspaces WHERE model_id<>$m OR revision<>$r)",
                    &[
                        ("$m", Value::Text(&info.model_id)),
                        ("$r", Value::Text(&info.revision)),
                    ],
                )?
                .unwrap_or(0);
            if other == 0 {
                let w = st.w()?;
                let tx = Self::begin_write(w)?;
                write_space(w, info)?;
                if let Some(v) = version {
                    index_version::write(w, v)?;
                }
                tx.commit()?;
                st.space = Some(info.clone());
                self.load_index_locked(&st)?;
                return Ok(());
            }
        }

        let text_compat = old.as_ref().is_some_and(|o| info.shares_text_tower(o));
        let now = Utc::now().timestamp_millis();
        let stopped_at = match old {
            Some(ref o) => Self::shorten_target(st.w()?, o)?,
            None => None,
        };
        {
            let w = st.w()?;
            let tx = Self::begin_write(w)?;
            write_space(w, info)?;
            if let Some(v) = version {
                index_version::write(w, v)?;
                if raised && old.as_ref().is_none_or(|o| is_own_model(&o.model_id)) {
                    index_version::plan_reindex(w)?;
                }
            }
            if text_compat
                && let Some(ref old_space) = old
            {
                let tr = info.text_revision.as_deref().unwrap_or("");
                if info.text_only {
                    w.execute(
                        "UPDATE vectors SET model_id=$m, revision=$r
                         WHERE (model_id=$om AND revision=$or) OR revision=$tr",
                        &[
                            ("$m", Value::Text(&info.model_id)),
                            ("$r", Value::Text(&info.revision)),
                            ("$om", Value::Text(&old_space.model_id)),
                            ("$or", Value::Text(&old_space.revision)),
                            ("$tr", Value::Text(tr)),
                        ],
                    )?;
                } else {
                    w.execute(
                        "UPDATE vectors SET model_id=$m, revision=$r
                         WHERE ((model_id=$om AND revision=$or) OR revision=$tr)
                           AND rid IN (SELECT rid FROM captures WHERE kind = 1 OR has_keyframe = 0)",
                        &[
                            ("$m", Value::Text(&info.model_id)),
                            ("$r", Value::Text(&info.revision)),
                            ("$om", Value::Text(&old_space.model_id)),
                            ("$or", Value::Text(&old_space.revision)),
                            ("$tr", Value::Text(tr)),
                        ],
                    )?;
                }
            }
            w.execute(
                "INSERT OR IGNORE INTO jobs(rid, created)
                 SELECT c.rid, $now FROM captures c LEFT JOIN vecidx v ON v.rid = c.rid
                 WHERE c.state = 1
                   AND v.rid IS NULL
                   AND ((c.kind IN (0, 2) AND c.has_keyframe = 1) OR (c.kind = 1 AND c.text IS NOT NULL AND c.text <> ''))",
                &[("$now", Value::Int64(now))],
            )?;
            tx.commit()?;
        }
        if stopped_at.is_some() {
            if text_compat {
                Self::queue_short_vectors(st.w()?, info)?;
            }
            Self::forget_shorten_target(st.w()?)?;
        }
        st.space = Some(info.clone());
        if text_compat {
            if info.text_only {
                Log::info("embedding model changed with identical text tower (Lite); existing vectors kept");
            } else {
                Log::info("embedding model changed with identical text tower; text vectors kept, image vectors await reindex");
            }
        } else {
            Log::info("embedding model changed, space updated; old-space rows await reindex");
        }
        let _rl = self.rl.lock().expect("rl");
        self.load_index_locked(&st)?;
        Ok(())
    }

    pub fn count_stale_vectors(&self) -> Result<i64, StoreError> {
        let space = {
            let st = self.wl.lock();
            st.check_open()?;
            st.space.clone()
        };
        let Some(info) = space else {
            return Ok(0);
        };
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        Ok(r.query_scalar_i64(
            &format!(
                "SELECT count(*) FROM vecidx v INDEXED BY ix_vecidx_space CROSS JOIN captures c ON c.rid = v.rid
             WHERE v.space IN (SELECT id FROM vecspaces WHERE model_id <> $m OR revision <> $r)
               AND +c.state = 1
               AND ((c.kind IN (0, 2) AND c.has_keyframe = 1) OR (c.kind = 1 AND c.text IS NOT NULL AND c.text <> '')){}",
                self.not_aside_sql(r, "c.")?
            ),
            &[
                ("$m", Value::Text(&info.model_id)),
                ("$r", Value::Text(&info.revision)),
            ],
        )?
        .unwrap_or(0))
    }

    pub fn count_switch_captures(&self, to_siglip: bool) -> Result<(i64, i64), StoreError> {
        {
            let st = self.wl.lock();
            st.check_open()?;
        }
        let cond = if to_siglip {
            "v.rid IS NULL OR lower(s.model_id) NOT LIKE '%siglip2%'"
        } else {
            "v.rid IS NULL OR lower(s.model_id) LIKE '%siglip2%'"
        };
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        let img_sql = format!(
            "SELECT count(*) FROM captures c INDEXED BY ix_captures_ocr
             LEFT JOIN vecidx v ON v.rid = c.rid LEFT JOIN vecspaces s ON s.id = v.space
             WHERE c.state = 1 AND c.kind IN (0, 2) AND c.has_keyframe = 1 AND ({cond})"
        );
        let txt_sql = format!(
            "SELECT count(*) FROM captures c
             LEFT JOIN vecidx v ON v.rid = c.rid LEFT JOIN vecspaces s ON s.id = v.space
             WHERE c.state = 1 AND c.kind = 1 AND c.text IS NOT NULL AND c.text <> '' AND ({cond})"
        );
        let images = r.query_scalar_i64(&img_sql, &[])?.unwrap_or(0);
        let text = r.query_scalar_i64(&txt_sql, &[])?.unwrap_or(0);
        Ok((images, text))
    }

    pub fn queue_stale_vectors(&self) -> Result<usize, StoreError> {
        let st = self.wl.lock();
        st.check_open()?;
        let Some(ref info) = st.space else {
            return Ok(0);
        };
        let now = Utc::now().timestamp_millis();
        let w = st.w()?;
        let tx = Self::begin_write(w)?;
        let n = w.execute(
            "INSERT OR IGNORE INTO jobs(rid, created)
             SELECT c.rid, $now FROM captures c LEFT JOIN vecidx v ON v.rid = c.rid
             WHERE c.state = 1
               AND (v.rid IS NULL OR v.space IN (SELECT id FROM vecspaces WHERE model_id <> $m OR revision <> $r))
               AND ((c.kind IN (0, 2) AND c.has_keyframe = 1) OR (c.kind = 1 AND c.text IS NOT NULL AND c.text <> ''))",
            &[
                ("$now", Value::Int64(now)),
                ("$m", Value::Text(&info.model_id)),
                ("$r", Value::Text(&info.revision)),
            ],
        )?;
        tx.commit()?;
        Ok(n)
    }

    pub fn count_stale_ocr(&self, cur: &str) -> Result<i64, StoreError> {
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        Self::count_stale_ocr_rows(r, cur, &self.not_aside_sql(r, "")?)
    }

    pub fn stale_ocr_batch(&self, cur: &str, limit: usize) -> Result<Vec<StaleOcrRow>, StoreError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        Self::stale_ocr_rows(r, cur, limit, &self.not_aside_sql(r, "")?)
    }
}
