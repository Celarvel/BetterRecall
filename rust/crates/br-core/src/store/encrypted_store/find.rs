// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Search, snippets and facets.

use super::*;

impl EncryptedStore {
    pub(super) fn text_matches(&self, q: &str, ranked: &[i64]) -> Result<HashSet<i64>, StoreError> {
        let all = || ranked.iter().copied().collect::<HashSet<i64>>();
        let tokens = Self::tokens(q);
        let mut parts: Vec<(String, usize)> = Vec::new();
        let mut seen = HashSet::new();
        for (i, tok) in tokens.iter().enumerate() {
            if seen.insert(tok.to_lowercase()) {
                let last = i == tokens.len() - 1 && tok.chars().count() >= 2;
                parts.push((Self::token_query(tok, if last { "*" } else { "" }), Self::token_chars(tok)));
            }
        }
        if parts.len() < 2 || ranked.is_empty() {
            return Ok(all());
        }
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        let rows = r
            .query_scalar_i64("SELECT (SELECT max(rid) FROM captures) - (SELECT min(rid) FROM captures) + 1", &[])?
            .unwrap_or(0);
        let mut stmt = r.prepare(&format!(
            "SELECT count(*), group_concat(CASE WHEN rowid IN ({}) THEN rowid END) FROM fts WHERE fts MATCH $q",
            in_list(ranked)
        ))?;
        let mut total = 0.0;
        let mut found: HashMap<i64, f64> = HashMap::new();
        for (part, chars) in &parts {
            stmt.reset()?;
            stmt.bind_named("$q", Value::Text(part))?;
            if !stmt.step()? {
                continue;
            }
            let with = stmt.get_i64(0)?;
            let rarity = (1.0 + ((rows - with).max(0) as f64 + 0.5) / (with as f64 + 0.5)).ln();
            let weight = rarity * *chars as f64;
            total += weight;
            for rid in stmt.get_opt_string(1)?.unwrap_or_default().split(',').filter_map(|s| s.parse().ok()) {
                *found.entry(rid).or_insert(0.0) += weight;
            }
        }
        let strong: HashSet<i64> =
            found.into_iter().filter(|(_, w)| *w >= total * TEXT_MATCH_MIN_SHARE).map(|(rid, _)| rid).collect();
        Ok(strong)
    }

    pub fn search(
        &self,
        request: &SearchRequest,
        query_vector: &[f32],
        max_results: i32,
        max_response_bytes: usize,
    ) -> Result<SearchResponse, StoreError> {
        let sw = Instant::now();
        let max_results = max_results.max(1);
        let limit = request.limit.unwrap_or(max_results).clamp(1, max_results) as usize;
        let offset = request.offset.unwrap_or(0).max(0) as usize;
        let max_results_usize = max_results as usize;
        let from = request.from.map_or(i64::MIN, |d| d.timestamp_millis());
        let to = request.to.map_or(i64::MAX, |d| d.timestamp_millis());
        let kind_mask = match request.kind.as_deref() {
            None | Some([]) => ALL_KINDS,
            Some(ks) => ks.iter().fold(0, |acc, &k| acc | kind_bit(k)),
        };
        let app_lc = request
            .app
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);
        let site = request
            .site
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(|s| Self::normalize_site(Some(s)));
        let use_text = request.mode != SearchMode::Vector;
        let use_vec =
            request.mode != SearchMode::Text && !query_vector.is_empty() && !self.other_index.load(Ordering::Acquire);

        let (text_res, vec_res, t_vec_ms, t_text_ms) = thread::scope(|scope| {
            let text_handle = if use_text {
                let q = request.q.as_str();
                let app_ref = app_lc.as_deref();
                let site_ref = site.as_deref();
                Some(
                    scope.spawn(move || self.fts_search(q, from, to, kind_mask, app_ref, site_ref)),
                )
            } else {
                None
            };
            let vec_res = if use_vec {
                self.vector_search(
                    query_vector,
                    from,
                    to,
                    kind_mask,
                    app_lc.as_deref(),
                    site.as_deref(),
                )
            } else {
                Ok(Vec::new())
            };
            let t_vec_ms = sw.elapsed().as_secs_f64() * 1000.0;
            let text_res = match text_handle {
                Some(h) => h.join().unwrap_or_else(|_| Ok(Vec::new())),
                None => Ok(Vec::new()),
            };
            let t_text_ms = sw.elapsed().as_secs_f64() * 1000.0;
            (text_res, vec_res, t_vec_ms, t_text_ms)
        });
        let mut text_ranked = text_res?;
        let vec_scored = vec_res?;
        let mut faint = Vec::new();
        if use_text && !vec_scored.is_empty() {
            let strong = self.text_matches(&request.q, &text_ranked)?;
            (text_ranked, faint) = text_ranked.into_iter().partition(|rid| strong.contains(rid));
        }

        let mut cos_by_id = HashMap::with_capacity(vec_scored.len());
        for &(vr, vc) in &vec_scored {
            cos_by_id.insert(vr, vc);
        }
        let text_set: HashSet<i64> = text_ranked.iter().copied().collect();

        let lists = usize::from(use_text) + usize::from(use_vec);
        let mut fused: HashMap<i64, f64> = HashMap::new();
        for (i, &rid) in text_ranked.iter().enumerate() {
            *fused.entry(rid).or_insert(0.0) += 1.0 / ((RRF_K + i + 1) as f64);
        }
        for (i, &(rid, _)) in vec_scored.iter().enumerate() {
            *fused.entry(rid).or_insert(0.0) += 1.0 / ((RRF_K + i + 1) as f64);
        }
        let mut norm = if lists == 0 {
            1.0
        } else {
            (lists as f64) * (1.0 / ((RRF_K + 1) as f64))
        };
        if use_vec && (lists == 1 || text_ranked.is_empty()) {
            fused.clear();
            for &(rid, cos) in &vec_scored {
                fused.insert(rid, f64::from(cos.max(0.0)));
            }
            norm = 1.0;
        }
        for rid in faint {
            fused.entry(rid).or_insert(0.0);
        }
        let mut top: Vec<(i64, f64)> = fused.into_iter().collect();
        top.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| b.0.cmp(&a.0)));
        let total_capped = top.len().min(max_results_usize);
        let start = offset.min(total_capped);
        let end = offset.saturating_add(limit).min(total_capped);
        let had_more_after_slice = end < total_capped;
        let page_top = &top[start..end];

        let mut hits = Vec::with_capacity(page_top.len());
        if !page_top.is_empty() {
            let rids: Vec<i64> = page_top.iter().map(|&(rid, _)| rid).collect();
            let mut meta = HashMap::with_capacity(rids.len());
            {
                let rl = self.rl.lock().expect("rl");
                let r = rl.as_ref().ok_or(StoreError::Disposed)?;
                let mut stmt = r.prepare(&format!(
                    "SELECT c.rid, c.id, c.ts, c.kind, c.app, c.title, c.text, c.has_keyframe, c.duration_ms, c.site, r.replay_id, r.offset_ms
                     FROM captures c LEFT JOIN replay_frames r ON r.rid = c.rid WHERE c.rid IN ({}) AND +c.state=1",
                    in_list(&rids)
                ))?;
                while stmt.step()? {
                    meta.insert(
                        stmt.get_i64(0)?,
                        (
                            stmt.get_string(1)?,
                            stmt.get_i64(2)?,
                            stmt.get_i32(3)?,
                            stmt.get_string(4)?,
                            stmt.get_string(5)?,
                            stmt.get_opt_string(6)?,
                            stmt.get_i32(7)? == 1,
                            stmt.get_i32(8)?,
                            stmt.get_string(9)?,
                            stmt.get_opt_string(10)?,
                            stmt.get_opt_i32(11)?,
                        ),
                    );
                }
            }
            let tokens = Self::tokens(&request.q);
            for &(rid, score) in page_top {
                let Some((id, ts, kind_i, app, title, text, kf, dur, site, replay, offset)) =
                    meta.remove(&rid)
                else {
                    continue;
                };
                let audio = kind_i == KIND_AUDIO;
                let snippet = if audio {
                    Self::snippet(text.as_deref().unwrap_or(""), &tokens)
                } else {
                    Self::screen_snippet(&title, text.as_deref(), &tokens)
                };
                let norm_score = ((score / norm).min(1.0) * 10_000.0).round() / 10_000.0;
                let cosine = cos_by_id
                    .get(&rid)
                    .map(|&c| ((f64::from(c) * 10_000.0).round() / 10_000.0) as f32);
                hits.push(SearchHit {
                    id,
                    ts: ms_to_utc(ts),
                    kind: kind_of(kind_i),
                    app,
                    title,
                    score: norm_score as f32,
                    snippet,
                    has_thumb: kf && !audio,
                    duration_s: if audio {
                        Some((dur + 500) / 1000)
                    } else {
                        None
                    },
                    cosine,
                    text_match: text_set.contains(&rid),
                    weak: false,
                    site,
                    replay_id: replay,
                    replay_offset_ms: offset,
                });
            }
        }

        let t_meta_ms = sw.elapsed().as_secs_f64() * 1000.0;
        let truncated = Self::trim_search_hits(
            &mut hits,
            sw.elapsed().as_millis() as i64,
            max_response_bytes,
        )?;
        let has_more = had_more_after_slice || truncated;
        let total_ms = sw.elapsed().as_secs_f64() * 1000.0;
        *self.last_timings.lock().expect("timings") = Some(format!(
            "vec {t_vec_ms:.1} text {t_text_ms:.1} meta {t_meta_ms:.1} total {total_ms:.1}"
        ));
        Ok(SearchResponse {
            count: hits.len() as i32,
            truncated,
            took_ms: sw.elapsed().as_millis() as i64,
            results: hits,
            degraded: None,
            has_more,
        })
    }

    pub(super) fn fts_search(
        &self,
        q: &str,
        from: i64,
        to: i64,
        kind_mask: i32,
        app_lc: Option<&str>,
        site: Option<&str>,
    ) -> Result<Vec<i64>, StoreError> {
        let Some(match_q) = Self::fts_query(q) else {
            return Ok(Vec::new());
        };
        let mut cond = String::new();
        let mut params: Vec<(&str, Value<'_>)> = vec![("$q", Value::Text(&match_q))];
        let mut time = String::new();
        if from != i64::MIN {
            time.push_str(" AND ts >= $from");
            params.push(("$from", Value::Int64(from)));
        }
        if to != i64::MAX {
            time.push_str(" AND ts < $to");
            params.push(("$to", Value::Int64(to)));
        }
        if let Some(a) = app_lc {
            cond.push_str(&format!(" AND +rowid IN (SELECT rid FROM captures INDEXED BY ix_captures_app WHERE app_lc = $app{time})"));
            params.push(("$app", Value::Text(a)));
        }
        if let Some(s) = site {
            cond.push_str(&format!(" AND +rowid IN (SELECT rid FROM captures INDEXED BY ix_captures_site WHERE site = $site{time})"));
            params.push(("$site", Value::Text(s)));
        }
        if app_lc.is_none() && site.is_none() && !time.is_empty() {
            cond.push_str(&format!(" AND +rowid IN (SELECT rid FROM captures INDEXED BY ix_captures_ts WHERE 1{time})"));
        }
        if kind_mask != ALL_KINDS {
            let screens = kind_mask & 1 != 0;
            let ids: Vec<&str> = [(2, "id >= 'a' AND id < 'b'"), (4, "id >= 'r' AND id < 's'")]
                .into_iter()
                .filter(|(bit, _)| (kind_mask & bit != 0) != screens)
                .map(|(_, range)| range)
                .collect();
            let ids = if ids.is_empty() { "0".to_string() } else { ids.join(" OR ") };
            let not = if screens { "NOT " } else { "" };
            cond.push_str(&format!(" AND +rowid {not}IN (SELECT rid FROM captures WHERE {ids})"));
        }
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        let mut ranked = Vec::new();
        let mut stmt = r.prepare(&format!(
            "SELECT rid FROM (SELECT rowid AS rid, rank AS score FROM fts
               WHERE fts MATCH $q AND rank MATCH 'bm25(4.0, 2.0, 1.0)'{cond} ORDER BY rowid DESC LIMIT -1)
             ORDER BY score, rid DESC LIMIT {FTS_CANDIDATES}"
        ))?;
        stmt.bind_all(&params)?;
        while stmt.step()? {
            ranked.push(stmt.get_i64(0)?);
        }
        Ok(ranked)
    }

    pub(super) fn vector_search(
        &self,
        q: &[f32],
        from: i64,
        to: i64,
        kind_mask: i32,
        app_lc: Option<&str>,
        site: Option<&str>,
    ) -> Result<Vec<(i64, f32)>, StoreError> {
        let app_id = app_lc.map_or(-1, |a| self.index.app_id(a));
        let site_id = site.map_or(-1, |s| self.index.site_id(s));
        let vsw = Instant::now();
        let cands = self.index.scan(
            q,
            VectorFilter::new(from, to, kind_mask, app_id, site_id),
            VECTOR_SCAN_TOP,
        );
        let scan_ms = vsw.elapsed().as_secs_f64() * 1000.0;
        if cands.is_empty() {
            *self.last_vector_timings.lock().expect("vec timings") =
                Some(format!("scan {scan_ms:.1}"));
            return Ok(Vec::new());
        }
        let mut by_rid: HashMap<i64, usize> = HashMap::with_capacity(cands.len());
        let mut sorted_rids: Vec<i64> = Vec::with_capacity(cands.len());
        for c in &cands {
            by_rid.insert(c.rid, c.dim as usize);
            sorted_rids.push(c.rid);
        }
        sorted_rids.sort_unstable();
        let mut scored = Vec::with_capacity(cands.len());
        {
            let vl = self.vl.lock().expect("vl");
            let rv = vl.as_ref().ok_or(StoreError::Disposed)?;
            let mut stmt = rv.prepare(&format!(
                "SELECT rid, vec FROM vectors WHERE rid IN ({})",
                in_list(&sorted_rids)
            ))?;
            while stmt.step()? {
                let rid = stmt.get_i64(0)?;
                let blob = stmt.get_blob(1)?;
                let row = to_floats(&blob);
                let dim = by_rid[&rid].min(row.len()).min(q.len());
                scored.push((rid, BinaryVectorIndex::prefix_cosine(q, &row, dim)));
            }
        }
        let rerank_ms = vsw.elapsed().as_secs_f64() * 1000.0;
        *self.last_vector_timings.lock().expect("vec timings") =
            Some(format!("scan {scan_ms:.1} rerank-done {rerank_ms:.1}"));
        scored.sort_by(|a, b| b.1.total_cmp(&a.1));
        scored.truncate(VECTOR_KEEP);
        Ok(scored)
    }

    pub fn normalize_site(site: Option<&str>) -> String {
        let Some(site) = site else {
            return String::new();
        };
        let trimmed = site.trim();
        if trimmed.is_empty() {
            return String::new();
        }
        let mut s = trimmed.to_lowercase();
        if let Some(rest) = s.strip_prefix("www.") {
            s = rest.to_string();
        }
        let char_len = s.chars().count();
        if (1..=253).contains(&char_len)
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || (c as u32) > 127)
        {
            s
        } else {
            String::new()
        }
    }

    pub fn facets(
        &self,
        from: Option<DateTime<Utc>>,
        to: Option<DateTime<Utc>>,
        limit: i32,
    ) -> Result<FacetsReply, StoreError> {
        let limit = limit.clamp(1, 200);
        let f = from.map_or(i64::MIN, |d| d.timestamp_millis());
        let t = to.map_or(i64::MAX, |d| d.timestamp_millis());
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        let read_facets = |sql: &str| -> Result<Vec<FacetCount>, StoreError> {
            let mut list = Vec::new();
            let mut stmt = r.prepare(sql)?;
            stmt.bind_all(&[
                ("$from", Value::Int64(f)),
                ("$to", Value::Int64(t)),
                ("$n", Value::Int(limit)),
            ])?;
            while stmt.step()? {
                list.push(FacetCount {
                    name: stmt.get_string(0)?,
                    count: stmt.get_i32(1)?,
                });
            }
            Ok(list)
        };
        let apps = read_facets(
            "SELECT max(app), count(*) AS n FROM captures INDEXED BY ix_captures_facets WHERE state = 1 AND ts >= $from AND ts < $to AND app <> ''
             GROUP BY app_lc ORDER BY n DESC, 1 LIMIT $n",
        )?;
        let sites = read_facets(
            "SELECT site, count(*) AS n FROM captures INDEXED BY ix_captures_facets WHERE state = 1 AND ts >= $from AND ts < $to AND site <> ''
             GROUP BY site ORDER BY n DESC, 1 LIMIT $n",
        )?;
        Ok(FacetsReply { apps, sites })
    }

    pub fn history(&self, limit: i32) -> Result<Vec<HistoryEntry>, StoreError> {
        let limit = limit.clamp(1, 1000);
        let rl = self.rl.lock().expect("rl");
        let r = rl.as_ref().ok_or(StoreError::Disposed)?;
        let mut stmt = r.prepare("SELECT q, ts FROM search_history ORDER BY ts DESC LIMIT $n")?;
        stmt.bind_named("$n", Value::Int(limit))?;
        let mut list = Vec::new();
        while stmt.step()? {
            list.push(HistoryEntry {
                q: stmt.get_string(0)?,
                ts: ms_to_utc(stmt.get_i64(1)?),
            });
        }
        Ok(list)
    }

    pub fn add_history(&self, q: &str, ts: DateTime<Utc>, max: i32) -> Result<(), StoreError> {
        let q = q.trim();
        let len = q.chars().count();
        if len == 0 || len > 1024 {
            return Ok(());
        }
        let st = self.wl.lock();
        let w = st.w()?;
        w.execute(
            "INSERT INTO search_history(q, ts) VALUES($q, $ts) ON CONFLICT(q) DO UPDATE SET ts=excluded.ts",
            &[("$q", Value::Text(q)), ("$ts", Value::Int64(ts.timestamp_millis()))],
        )?;
        w.execute(
            "DELETE FROM search_history WHERE q NOT IN (SELECT q FROM search_history ORDER BY ts DESC LIMIT $n)",
            &[("$n", Value::Int(max.max(1)))],
        )?;
        Ok(())
    }

    pub fn delete_history(&self, q: Option<&str>) -> Result<usize, StoreError> {
        let st = self.wl.lock();
        let w = st.w()?;
        let n = match q {
            None => {
                let n = w.execute("DELETE FROM search_history", &[])?;
                checkpoint_locked(&st);
                n
            }
            Some(term) => w.execute(
                "DELETE FROM search_history WHERE q=$q",
                &[("$q", Value::Text(term.trim()))],
            )?,
        };
        drop(st);
        if n > 0 || q.is_some() {
            crate::backup::restore::note_removed(&self.home, crate::backup::restore::SEARCHES, q);
        }
        Ok(n)
    }

    pub fn history_needles(scope: &PurgeScope) -> Vec<String> {
        let mut needles: Vec<String> = Vec::new();
        let mut add = |w: &str| {
            let w = w.trim();
            if w.chars().count() >= 3 && !needles.iter().any(|x| x.eq_ignore_ascii_case(w)) {
                needles.push(w.to_string());
            }
        };
        if scope.kind == "app"
            && let Some(ref app) = scope.app
            && !app.trim().is_empty()
        {
            let a = app.trim();
            add(a);
            if let Some(stem) = br_contracts::strip_suffix_ci(a, ".exe")
                && !stem.is_empty()
            {
                add(stem);
            }
        } else if scope.kind == "site" {
            let host = Self::normalize_site(scope.site.as_deref());
            if !host.is_empty() {
                let host = host.strip_prefix("www.").unwrap_or(&host);
                add(host);
                let labels: Vec<&str> = host.split('.').filter(|s| !s.is_empty()).collect();
                if labels.len() >= 2 {
                    let mut i = labels.len() - 2;
                    if labels.len() >= 3
                        && matches!(
                            labels[labels.len() - 2],
                            "co" | "com" | "net" | "org" | "gov" | "edu" | "ac"
                        )
                    {
                        i = i.saturating_sub(1);
                    }
                    add(labels[i]);
                }
            }
        }
        needles
    }

    pub(crate) fn cut(s: &str, max: usize) -> String {
        let chars: Vec<char> = s.chars().collect();
        if chars.len() <= max {
            s.to_string()
        } else {
            let mut out: String = chars[..max.saturating_sub(1)].iter().collect();
            out.push('…');
            out
        }
    }

    pub(super) fn fold_snippet_char(c: char) -> impl Iterator<Item = char> {
        let c = match c {
            '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
            _ => c,
        };
        c.to_lowercase()
            .filter(|lc| !is_unicode_mark(*lc))
            .filter(|lc| !is_word_joiner(*lc))
            .map(|lc| match fold_arabic(lc) {
                'ς' => 'σ',
                'đ' => 'd',
                _ if lc.is_ascii() || is_unspaced_script(lc) => lc,
                _ => match crate::win32::decompose(lc).as_slice() {
                    [base, marks @ ..] if marks.iter().all(|m| is_unicode_mark(*m)) => *base,
                    _ => fold_arabic(lc),
                },
            })
    }

    pub fn screen_snippet(title: &str, text: Option<&str>, tokens: &[String]) -> String {
        let Some(text) = text else {
            return Self::cut(title, SNIPPET_MAX);
        };
        if text.is_empty() || tokens.is_empty() {
            return Self::cut(title, SNIPPET_MAX);
        }
        let title_lc: String = title.chars().flat_map(Self::fold_snippet_char).collect();
        let text_lc: String = text.chars().flat_map(Self::fold_snippet_char).collect();
        let tokens_lc: Vec<String> = tokens
            .iter()
            .map(|t| t.chars().flat_map(Self::fold_snippet_char).collect())
            .collect();
        let in_title = tokens_lc.iter().any(|t| title_lc.contains(t.as_str()));
        let in_text = tokens_lc.iter().any(|t| text_lc.contains(t.as_str()));
        if in_text && !in_title {
            Self::snippet(text, tokens)
        } else {
            Self::cut(title, SNIPPET_MAX)
        }
    }

    pub fn snippet(text: &str, tokens: &[String]) -> String {
        let chars: Vec<char> = text.chars().collect();
        if chars.len() <= SNIPPET_MAX {
            return text.to_string();
        }

        let mut lc_chars = Vec::new();
        let mut lc_to_orig = Vec::new();
        for (orig_idx, &c) in chars.iter().enumerate() {
            for lc_c in Self::fold_snippet_char(c) {
                lc_chars.push(lc_c);
                lc_to_orig.push(orig_idx);
            }
        }
        let text_lc: String = lc_chars.into_iter().collect();

        let mut at_char: Option<usize> = None;
        for t in tokens {
            let t_lc: String = t.chars().flat_map(Self::fold_snippet_char).collect();
            if let Some(byte_pos) = text_lc.find(&t_lc) {
                let lc_idx = text_lc[..byte_pos].chars().count();
                at_char = Some(lc_to_orig.get(lc_idx).copied().unwrap_or(chars.len()));
                break;
            }
        }
        let Some(at) = at_char else {
            return Self::cut(text, SNIPPET_MAX);
        };

        let at = at.min(chars.len());
        let start = at.saturating_sub(100).min(chars.len());
        let available = chars.len().saturating_sub(start);
        let len = (SNIPPET_MAX.saturating_sub(2)).min(available);
        let end = start.saturating_add(len).min(chars.len());

        let mut s = String::new();
        if start > 0 {
            s.push('…');
        }
        for &c in &chars[start..end] {
            s.push(c);
        }
        if end < chars.len() {
            s.push('…');
        }
        let s_chars: Vec<char> = s.chars().collect();
        if s_chars.len() <= SNIPPET_MAX {
            s
        } else {
            s_chars[..SNIPPET_MAX.min(s_chars.len())].iter().collect()
        }
    }
}
