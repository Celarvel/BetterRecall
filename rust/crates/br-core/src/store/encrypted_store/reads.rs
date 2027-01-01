// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Timeline, single captures and images.

use super::*;

impl EncryptedStore {
    pub fn timeline(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        limit: i32,
    ) -> Result<Vec<CaptureMeta>, StoreError> {
        let limit = limit.clamp(1, 100_000);
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        let mut stmt = r.prepare(
            "SELECT c.id, c.ts, c.kind, c.app, c.title, c.monitor, c.duration_ms, c.has_keyframe, v.rid, c.site
             FROM captures c LEFT JOIN vecidx v ON v.rid = c.rid
             WHERE c.state = 1 AND c.ts >= $from AND c.ts < $to AND c.kind <> 2 ORDER BY c.ts DESC LIMIT $n",
        )?;
        stmt.bind_all(&[
            ("$from", Value::Int64(from.timestamp_millis())),
            ("$to", Value::Int64(to.timestamp_millis())),
            ("$n", Value::Int(limit)),
        ])?;
        let mut list = Vec::new();
        while stmt.step()? {
            list.push(read_meta(&stmt)?);
        }
        Ok(list)
    }

    pub fn timeline_counts(&self, starts: &[DateTime<Utc>]) -> Result<Vec<i64>, StoreError> {
        const BUCKET_MS: i64 = 15 * 60 * 1000;
        let starts: Vec<i64> = starts.iter().map(DateTime::timestamp_millis).collect();
        let mut counts = vec![0i64; starts.len().saturating_sub(1)];
        let (Some(&from), Some(&to)) = (starts.first(), starts.last()) else {
            return Ok(counts);
        };
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        let mut stmt = r.prepare(
            "SELECT MIN(ts), COUNT(*) FROM captures INDEXED BY ix_captures_facets
             WHERE state = 1 AND ts >= $from AND ts < $to AND kind <> 2 GROUP BY ts / $bucket",
        )?;
        stmt.bind_all(&[
            ("$from", Value::Int64(from)),
            ("$to", Value::Int64(to)),
            ("$bucket", Value::Int64(BUCKET_MS)),
        ])?;
        while stmt.step()? {
            let ts = stmt.get_i64(0)?;
            let day = starts.partition_point(|s| *s <= ts).saturating_sub(1);
            if let Some(n) = counts.get_mut(day) {
                *n += stmt.get_i64(1)?;
            }
        }
        Ok(counts)
    }

    pub fn latest(
        &self,
        limit: i32,
        max_response_bytes: usize,
        from: Option<(&str, i64)>,
    ) -> Result<SearchResponse, StoreError> {
        let sw = Instant::now();
        let limit = limit.clamp(1, 20);
        let (from_id, from_ts) = from.unwrap_or(("", i64::MAX));
        let mut hits = Vec::with_capacity(limit as usize);
        {
            let rl = self.rl.lock().expect("rl");
            let r = rl.as_ref().ok_or(StoreError::Disposed)?;
            let mut stmt = r.prepare(
                "SELECT c.id, c.ts, c.kind, c.app, c.title, c.text, c.has_keyframe, c.duration_ms, c.site, r.replay_id, r.offset_ms
                 FROM captures c LEFT JOIN replay_frames r ON r.rid = c.rid
                 WHERE c.state = 1 AND c.kind <> 2 AND (c.ts < $ts OR c.id = $id)
                 ORDER BY c.ts DESC, c.rid DESC
                 LIMIT $n",
            )?;
            stmt.bind_named("$n", Value::Int(limit))?;
            stmt.bind_named("$ts", Value::Int64(from_ts))?;
            stmt.bind_named("$id", Value::Text(from_id))?;
            while stmt.step()? {
                let id = stmt.get_string(0)?;
                let ts = stmt.get_i64(1)?;
                let kind_i = stmt.get_i32(2)?;
                let app = stmt.get_string(3)?;
                let title = stmt.get_string(4)?;
                let text = stmt.get_opt_string(5)?;
                let kf = stmt.get_i32(6)? == 1;
                let dur = stmt.get_i32(7)?;
                let site = stmt.get_string(8)?;
                let replay_id = stmt.get_opt_string(9)?;
                let replay_offset_ms = stmt.get_opt_i32(10)?;
                let audio = kind_i == KIND_AUDIO;
                let snippet = if audio {
                    Self::snippet(text.as_deref().unwrap_or(""), &[])
                } else {
                    Self::screen_snippet(&title, text.as_deref(), &[])
                };
                hits.push(SearchHit {
                    id,
                    ts: ms_to_utc(ts),
                    kind: kind_of(kind_i),
                    app,
                    title,
                    score: 0.0,
                    snippet,
                    has_thumb: kf && !audio,
                    duration_s: if audio {
                        Some((dur + 500) / 1000)
                    } else {
                        None
                    },
                    cosine: None,
                    text_match: false,
                    weak: false,
                    site,
                    replay_id,
                    replay_offset_ms,
                });
            }
        }
        let truncated = Self::trim_search_hits(
            &mut hits,
            sw.elapsed().as_millis() as i64,
            max_response_bytes,
        )?;
        hits.reverse();
        Ok(SearchResponse {
            count: hits.len() as i32,
            truncated,
            took_ms: sw.elapsed().as_millis() as i64,
            results: hits,
            degraded: None,
            has_more: truncated,
        })
    }

    pub(crate) fn trim_search_hits(
        hits: &mut Vec<SearchHit>,
        took_ms: i64,
        max_response_bytes: usize,
    ) -> Result<bool, StoreError> {
        if max_response_bytes == 0 {
            return Ok(false);
        }
        let empty = SearchResponse {
            count: 0,
            truncated: true,
            took_ms,
            results: Vec::new(),
            degraded: None,
            has_more: true,
        };
        let empty_len = CoreJson::to_string(&empty)?.len();
        let budget = (max_response_bytes as i64) - (empty_len as i64) - 64;
        let mut used = 0i64;
        let mut keep = 0usize;
        for h in hits.iter() {
            let size = CoreJson::to_string(h)?.len() as i64 + 1;
            if used + size > budget {
                break;
            }
            used += size;
            keep += 1;
        }
        if keep < hits.len() {
            hits.truncate(keep);
            return Ok(true);
        }
        Ok(false)
    }

    pub fn transcript(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        limit: i32,
    ) -> Result<Vec<br_contracts::mcp_tools::TranscriptLine>, StoreError> {
        let limit = limit.clamp(1, 100_000);
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        let mut stmt = r.prepare(
            "SELECT id, ts, source, duration_ms, text, language FROM captures
             WHERE state = 1 AND kind = $k AND ts >= $from AND ts < $to ORDER BY ts ASC LIMIT $n",
        )?;
        stmt.bind_all(&[
            ("$k", Value::Int(KIND_AUDIO)),
            ("$from", Value::Int64(from.timestamp_millis())),
            ("$to", Value::Int64(to.timestamp_millis())),
            ("$n", Value::Int(limit)),
        ])?;
        let mut list = Vec::new();
        while stmt.step()? {
            list.push(br_contracts::mcp_tools::TranscriptLine {
                id: stmt.get_string(0)?,
                ts: ms_to_utc(stmt.get_i64(1)?),
                source: stmt.get_opt_string(2)?.unwrap_or_default(),
                duration_ms: stmt.get_i32(3)?,
                text: stmt.get_opt_string(4)?.unwrap_or_default(),
                language: stmt.get_opt_string(5)?.unwrap_or_default(),
            });
        }
        Ok(list)
    }

    #[allow(clippy::type_complexity)]
    pub fn neighbors(
        &self,
        id: &str,
        n: i32,
    ) -> Result<Option<(Vec<CaptureMeta>, Vec<CaptureMeta>)>, StoreError> {
        let n = n.clamp(1, 100);
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        let mut stmt = r.prepare("SELECT ts, rid FROM captures WHERE id=$id AND state=1")?;
        stmt.bind_named("$id", Value::Text(id))?;
        if !stmt.step()? {
            return Ok(None);
        }
        let (ts, rid) = (stmt.get_i64(0)?, stmt.get_i64(1)?);
        drop(stmt);
        let side = |sql: &str| -> Result<Vec<CaptureMeta>, StoreError> {
            let mut stmt = r.prepare(sql)?;
            stmt.bind_all(&[
                ("$ts", Value::Int64(ts)),
                ("$rid", Value::Int64(rid)),
                ("$n", Value::Int(n)),
            ])?;
            let mut list = Vec::new();
            while stmt.step()? {
                list.push(read_meta(&stmt)?);
            }
            Ok(list)
        };
        let before = side(
            "SELECT c.id, c.ts, c.kind, c.app, c.title, c.monitor, c.duration_ms, c.has_keyframe, v.rid, c.site
             FROM captures c LEFT JOIN vecidx v ON v.rid = c.rid
             WHERE c.state = 1 AND c.kind <> 2 AND c.ts <= $ts AND (c.ts < $ts OR c.rid < $rid) ORDER BY c.ts DESC, c.rid DESC LIMIT $n",
        )?;
        let after = side(
            "SELECT c.id, c.ts, c.kind, c.app, c.title, c.monitor, c.duration_ms, c.has_keyframe, v.rid, c.site
             FROM captures c LEFT JOIN vecidx v ON v.rid = c.rid
             WHERE c.state = 1 AND c.kind <> 2 AND c.ts >= $ts AND (c.ts > $ts OR c.rid > $rid) ORDER BY c.ts ASC, c.rid ASC LIMIT $n",
        )?;
        Ok(Some((before, after)))
    }

    pub fn replay_frame_ids(&self, replay_id: &str) -> Result<Vec<(String, i32)>, StoreError> {
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        let mut stmt = r.prepare(
            "SELECT c.id, r.offset_ms FROM replay_frames r JOIN captures c ON c.rid = r.rid
             WHERE r.replay_id = $rep AND c.state = 1 AND c.has_keyframe = 1 ORDER BY r.offset_ms ASC",
        )?;
        stmt.bind_named("$rep", Value::Text(replay_id))?;
        let mut list = Vec::new();
        while stmt.step()? {
            list.push((stmt.get_string(0)?, stmt.get_i32(1)?));
        }
        Ok(list)
    }

    pub fn get(&self, id: &str) -> Result<Option<CaptureDetail>, StoreError> {
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        let mut stmt = r.prepare(
            "SELECT c.id, c.ts, c.kind, c.app, c.title, c.text, c.has_keyframe, c.duration_ms, c.site, r.replay_id, r.offset_ms, c.fg_app, c.places
             FROM captures c LEFT JOIN replay_frames r ON r.rid = c.rid WHERE c.id=$id AND c.state=1",
        )?;
        stmt.bind_named("$id", Value::Text(id))?;
        if !stmt.step()? {
            return Ok(None);
        }
        let kind_i = stmt.get_i32(2)?;
        let audio = kind_i == KIND_AUDIO;
        let title = stmt.get_string(4)?;
        let raw_text = stmt.get_opt_string(5)?;
        let text = if audio {
            raw_text.unwrap_or_default()
        } else {
            match raw_text {
                Some(t) if !t.is_empty() => t,
                _ => title.clone(),
            }
        };
        let dur_ms = stmt.get_i32(7)?;
        Ok(Some(CaptureDetail {
            id: stmt.get_string(0)?,
            ts: ms_to_utc(stmt.get_i64(1)?),
            kind: kind_of(kind_i),
            app: stmt.get_string(3)?,
            title,
            text,
            has_thumb: stmt.get_i32(6)? == 1,
            duration_s: if audio {
                Some((dur_ms + 500) / 1000)
            } else {
                None
            },
            site: stmt.get_string(8)?,
            replay_id: stmt.get_opt_string(9)?,
            replay_offset_ms: stmt.get_opt_i32(10)?,
            places: match stmt.column_type(12) {
                crate::sqlite::ffi::SQLITE_NULL => Vec::new(),
                _ => Self::unpack_places(&stmt.get_blob(12)?).unwrap_or_default(),
            },
            fg_app: {
                let fg = stmt.get_string(11)?;
                if audio && !fg.eq_ignore_ascii_case(&stmt.get_string(3)?) {
                    fg
                } else {
                    String::new()
                }
            },
        }))
    }

    // PRIVACY: None = gone, Some(None) = hidden until the sensitive-image check and indexing are done, Some(Some(false)) = set aside unchecked, Some(Some(true)) = visible.
    pub fn capture_visible(&self, id: &str) -> Result<Option<Option<bool>>, StoreError> {
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        let mut stmt = r.prepare("SELECT state FROM captures WHERE id=$id")?;
        stmt.bind_named("$id", Value::Text(id))?;
        if !stmt.step()? {
            return Ok(None);
        }
        Ok(Some(match stmt.get_i32(0)? {
            STATE_PENDING => None,
            STATE_FAILED => Some(false),
            _ => Some(true),
        }))
    }

    pub fn get_stored_text(&self, id: &str) -> Result<Option<String>, StoreError> {
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        let mut stmt = r.prepare("SELECT text FROM captures WHERE id=$id")?;
        stmt.bind_named("$id", Value::Text(id))?;
        if !stmt.step()? {
            return Ok(None);
        }
        Ok(Some(stmt.get_opt_string(0)?.unwrap_or_default()))
    }

    pub fn get_info(&self, id: &str) -> Result<Option<CaptureInfo>, StoreError> {
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        let mut stmt = r.prepare(
            "SELECT c.id, c.exe, c.monitor, c.width, c.height, c.change_pct, c.is_switch, c.ocr_rev
             FROM captures c WHERE c.id=$id AND c.state=1",
        )?;
        stmt.bind_named("$id", Value::Text(id))?;
        if !stmt.step()? {
            return Ok(None);
        }
        let exe = stmt.get_string(1)?;
        Ok(Some(CaptureInfo {
            id: stmt.get_string(0)?,
            exe: exe_file_name(&exe),
            monitor: stmt.get_i32(2)?,
            width: stmt.get_i32(3)?,
            height: stmt.get_i32(4)?,
            change_pct: stmt.get_opt_f64(5)?,
            is_switch: stmt.get_opt_i32(6)? == Some(1),
            ocr_rev: stmt.get_opt_string(7)?.filter(|r| !r.is_empty()),
            image_mime: String::new(),
            image_bytes: 0,
        }))
    }

    pub fn get_keyframe(&self, id: &str) -> Result<Option<ThumbData>, StoreError> {
        self.keyframe(id, false)
    }

    // PRIVACY: for text recognition only: it also gives a picture that nobody may see before it is read and redacted. An image in a file set aside is an error that passes, never "no image".
    pub fn get_keyframe_to_read(&self, id: &str) -> Result<Option<ThumbData>, StoreError> {
        let found = self.keyframe(id, true)?;
        if found.is_none() {
            let rl = self.rl.lock().expect("rl");
            let r = rl.as_ref().ok_or(StoreError::Disposed)?;
            let not_aside = self.not_aside_sql(r, "")?;
            let there = r.query_scalar_i64(&format!("SELECT count(*) FROM captures WHERE id=$id{not_aside}"), &[("$id", Value::Text(id))])?;
            let known = r.query_scalar_i64("SELECT count(*) FROM captures WHERE id=$id", &[("$id", Value::Text(id))])?;
            if there != known {
                return Err(StoreError::ImagesUnreadable);
            }
        }
        Ok(found)
    }

    pub(super) fn keyframe(&self, id: &str, to_read: bool) -> Result<Option<ThumbData>, StoreError> {
        let (rid, month) = {
            let rl = self.rl.lock().expect("rl");
            let r = rl.as_ref().ok_or(StoreError::Disposed)?;
            let mut stmt = r.prepare(&format!(
                "SELECT rid, kf_month FROM captures WHERE id=$id AND state=1 AND has_keyframe=1 AND kf_month IS NOT NULL
                   AND ({} OR coalesce(ocr_rev, '') NOT LIKE '{HELD_OCR_REV}%')",
                i32::from(to_read)
            ))?;
            stmt.bind_named("$id", Value::Text(id))?;
            if !stmt.step()? {
                return Ok(None);
            }
            (stmt.get_i64(0)?, stmt.get_string(1)?)
        };
        let mut st = self.enter_write_priority();
        st.check_open()?;
        let Some(kc) = self.kf_conn(&mut st, &month, false)? else {
            return Ok(None);
        };
        let mut stmt = kc.prepare("SELECT mime, width, height, data FROM kf WHERE rid=$rid")?;
        stmt.bind_named("$rid", Value::Int64(rid))?;
        if !stmt.step()? {
            return Ok(None);
        }
        Ok(Some(ThumbData {
            id: id.to_string(),
            mime: stmt.get_string(0)?,
            width: stmt.get_i32(1)?,
            height: stmt.get_i32(2)?,
            bytes: stmt.get_blob(3)?,
        }))
    }

    pub fn tokens(q: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut cur = String::new();
        for ch in q.chars() {
            if is_token_char(ch) {
                cur.push(ch);
            } else if (is_emoji_joiner(ch) && cur.ends_with(is_emoji)) || (is_word_joiner(ch) && !cur.is_empty()) {
                continue;
            } else if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
                if out.len() >= 32 {
                    return out;
                }
            }
        }
        if !cur.is_empty() && out.len() < 32 {
            out.push(cur);
        }
        out
    }

    pub fn fts_query(q: &str) -> Option<String> {
        let tokens = Self::tokens(q);
        if tokens.is_empty() {
            return None;
        }
        let mut sb = String::new();
        for (i, tok) in tokens.iter().enumerate() {
            if i > 0 {
                sb.push_str(" OR ");
            }
            let star = if i == tokens.len() - 1 && tok.chars().count() >= 2 { "*" } else { "" };
            sb.push_str(&Self::token_query(tok, star));
        }
        Some(sb)
    }

    pub(super) fn token_query(tok: &str, star: &str) -> String {
        let Cow::Owned(s) = fts_text(tok) else {
            return format!("\"{tok}\"{star}");
        };
        if tok.chars().all(is_emoji) {
            return format!("\"{s}\"{star}");
        }
        if tok.contains(is_unspaced_mark)
            && tok.split(is_unspaced_mark).all(|part| part.chars().nth(1).is_none())
        {
            return format!("\"{s}\"{star}");
        }
        format!("\"{s}\"{star} OR \"{tok}\"{star}")
    }
}
