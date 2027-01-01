// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Verbs that read the history: search, captures, timeline, export.

use super::*;

impl CommandProcessor {
    pub fn parse_search(
        rest: &str,
        default_limit: i32,
        max_limit: i32,
    ) -> Result<SearchRequest, &'static str> {
        let text = rest.trim();
        if text.is_empty() {
            return Err(Self::USAGE_SEARCH);
        }
        if !text.starts_with('{') {
            if text.encode_utf16().count() > 1024 {
                return Err("Invalid q.");
            }
            return Ok(SearchRequest {
                q: text.to_string(),
                limit: Some(default_limit),
                offset: None,
                from: None,
                to: None,
                app: None,
                kind: None,
                mode: SearchMode::Hybrid,
                site: None,
            });
        }
        let root: Value = serde_json::from_str(text).map_err(|_| Self::ERR_JSON)?;
        let Some(obj) = root.as_object() else {
            return Err(Self::ERR_JSON);
        };
        let mut q: Option<String> = None;
        let mut limit = default_limit;
        let mut offset: Option<i32> = None;
        let mut from: Option<DateTime<Utc>> = None;
        let mut to: Option<DateTime<Utc>> = None;
        let mut app: Option<String> = None;
        let mut kinds: Option<Vec<CaptureKind>> = None;
        let mut mode = SearchMode::Hybrid;
        let mut site: Option<String> = None;

        for (k, v) in obj {
            match k.as_str() {
                "q" => {
                    let Some(s) = v.as_str() else {
                        return Err("Invalid q.");
                    };
                    q = Some(s.trim().to_string());
                }
                "limit" => {
                    let Some(l) = v.as_i64() else {
                        return Err("Invalid limit.");
                    };
                    if l < 1 {
                        return Err("Invalid limit.");
                    }
                    limit = l.min(max_limit as i64) as i32;
                }
                "offset" => {
                    let Some(o) = v.as_i64() else {
                        return Err("Invalid offset.");
                    };
                    if !(0..=10_000).contains(&o) {
                        return Err("Invalid offset.");
                    }
                    offset = Some(o as i32);
                }
                "from" => {
                    let Some(s) = v.as_str() else {
                        return Err("Invalid from.");
                    };
                    let Some(dt) = Self::try_iso(s) else {
                        return Err("Invalid from.");
                    };
                    from = Some(dt);
                }
                "to" => {
                    let Some(s) = v.as_str() else {
                        return Err("Invalid to.");
                    };
                    let Some(dt) = Self::try_iso(s) else {
                        return Err("Invalid to.");
                    };
                    to = Some(dt);
                }
                "app" => {
                    if v.is_null() {
                        continue;
                    }
                    let Some(s) = v.as_str() else {
                        return Err("Invalid app.");
                    };
                    if s.trim().is_empty() || s.encode_utf16().count() > 260 {
                        return Err("Invalid app.");
                    }
                    app = Some(s.trim().to_string());
                }
                "site" => {
                    if v.is_null() {
                        continue;
                    }
                    let Some(s) = v.as_str() else {
                        return Err("Invalid site.");
                    };
                    let norm = EncryptedStore::normalize_site(Some(s));
                    if norm.is_empty() {
                        return Err("Invalid site.");
                    }
                    site = Some(norm);
                }
                "kind" => {
                    let Some(arr) = v.as_array() else {
                        return Err("Invalid kind.");
                    };
                    let mut ks = Vec::new();
                    for item in arr {
                        let Some(sv) = item.as_str() else {
                            return Err("Invalid kind.");
                        };
                        let ck = match sv.to_ascii_lowercase().as_str() {
                            "screen" => CaptureKind::Screen,
                            "audio" => CaptureKind::Audio,
                            "replay" => CaptureKind::Replay,
                            _ => return Err("Invalid kind."),
                        };
                        if !ks.contains(&ck) {
                            ks.push(ck);
                        }
                    }
                    if ks.is_empty() {
                        return Err("Invalid kind.");
                    }
                    kinds = Some(ks);
                }
                "mode" => {
                    let Some(sv) = v.as_str() else {
                        return Err("Invalid mode.");
                    };
                    mode = match sv.to_ascii_lowercase().as_str() {
                        "hybrid" => SearchMode::Hybrid,
                        "text" => SearchMode::Text,
                        "vector" => SearchMode::Vector,
                        _ => return Err("Invalid mode."),
                    };
                }
                _ => {}
            }
        }
        let Some(q_val) = q else {
            return Err("Invalid q.");
        };
        let q_len = q_val.encode_utf16().count();
        if q_len == 0 || q_len > 1024 {
            return Err("Invalid q.");
        }
        if let (Some(f), Some(t)) = (from, to)
            && f >= t
        {
            return Err("Invalid from.");
        }
        Ok(SearchRequest {
            q: q_val,
            limit: Some(limit),
            offset,
            from,
            to,
            app,
            kind: kinds,
            mode,
            site,
        })
    }

    pub fn try_iso(s: &str) -> Option<DateTime<Utc>> {
        let trimmed = s.trim();
        if trimmed.is_empty() || !trimmed.as_bytes()[0].is_ascii_digit() {
            return None;
        }
        utc_timestamp::parse_utc(trimmed).ok()
    }

    pub fn export_io_error(e: &std::io::Error) -> &'static str {
        if Self::disk_full(e) { Self::ERR_DRIVE_FULL } else { "Export failed." }
    }

    pub(super) fn disk_full(e: &std::io::Error) -> bool {
        const HANDLE_DISK_FULL: i32 = 39;
        const DISK_FULL: i32 = 112;
        matches!(e.raw_os_error(), Some(HANDLE_DISK_FULL | DISK_FULL))
    }

    pub(super) fn rate_limited(&self, s: &ClientSession) -> bool {
        if s.kind == PipeKind::Ui {
            return false;
        }
        let now = self.monotonic_now();
        let queue = if s.kind == PipeKind::Mcp {
            &self.mcp_searches
        } else {
            &self.public_searches
        };
        let mut times = queue.lock().unwrap_or_else(|e| e.into_inner());
        while let Some(&front) = times.front() {
            if now.saturating_duration_since(front) >= Duration::from_secs(60) {
                times.pop_front();
            } else {
                break;
            }
        }
        if times.len() >= self.settings().ipc.max_search_per_minute.max(0) as usize {
            return true;
        }
        times.push_back(now);
        false
    }

    // PRIVACY: the typed words go to the worker and nowhere else: no log line, no audit row, no store, and errors don't repeat them.
    pub(super) fn embed_words_verb(&self, s: &ClientSession, text: &str, ct: &CancelToken) -> Reply {
        if s.kind != PipeKind::Ui {
            return Reply::err("Unknown command 'embed-words'.");
        }
        if text.chars().count() > Self::EMBED_WORDS_MAX_CHARS {
            return Reply::err("The text is too long.");
        }
        {
            let now = self.monotonic_now();
            let mut times = self.embedded_words.lock().unwrap_or_else(|e| e.into_inner());
            while times.front().is_some_and(|t| now.saturating_duration_since(*t) >= Duration::from_secs(1)) {
                times.pop_front();
            }
            if times.len() >= Self::EMBED_WORDS_PER_SECOND {
                return Reply::err(Self::ERR_RATE);
            }
            times.push_back(now);
        }
        let to = CancelSource::with_timeout(ct, Self::EMBED_WORDS_WAIT);
        let found = self.d.embedder.embed_words(text.trim(), &to.token());
        let ready = found.is_some();
        let v = found.unwrap_or_default();
        let top = v.iter().fold(0.0f32, |m, x| m.max(x.abs()));
        let vector = if top > 0.0 { v.iter().map(|x| (x / top * 127.0).round() as i8).collect() } else { Vec::new() };
        Reply::ok(CoreJson::to_string(&br_contracts::EmbedWordsReply { ready, vector }).unwrap())
    }

    pub(super) fn search(&self, s: &ClientSession, rest: &str, ct: &CancelToken) -> Reply {
        let sw = Instant::now();
        let ipc = self.settings().ipc;
        let max = if s.kind == PipeKind::Ui {
            ipc.max_results.max(Self::UI_MAX_RESULTS)
        } else {
            ipc.max_results
        };
        let req = match Self::parse_search(rest, ipc.default_results.min(max), max) {
            Ok(r) => r,
            Err(e) => return Reply::err(e),
        };
        if let Some(locked) = self.lock_error_for(s) {
            if s.http {
                self.audit(s, "search refused locked", 0, "");
            }
            return Reply::err(locked);
        }
        if let Some(no) = self.read_refused(s, "search", ct) {
            return no;
        }
        if self.rate_limited(s) {
            if s.http {
                self.audit(s, "search refused rate", 0, "");
            }
            return Reply::err(Self::ERR_RATE);
        }
        let Some(mut store) = (self.d.store)() else {
            return Reply::err(self.not_open_error());
        };

        let mut qv: Vec<f32> = Vec::new();
        let mut degraded: Option<String> = None;
        if req.mode != SearchMode::Text {
            let worker_cold = !self.d.embedder.warm();
            let cold = worker_cold && req.mode != SearchMode::Vector;
            let wait_dur = if cold {
                Duration::from_millis(self.cold_embed_wait_ms.load(Ordering::Acquire).max(1) as u64)
            } else if req.mode == SearchMode::Vector {
                Self::VECTOR_EMBED_WAIT
            } else {
                Self::WARM_EMBED_WAIT
            };
            let to = CancelSource::with_timeout(ct, wait_dur);
            match self.d.embedder.embed_query(&req.q, &to.token()) {
                Ok(v) => qv = v,
                Err(EmbedError::Cancelled) if ct.is_cancelled() => {
                    return Reply::err_close(Self::ERR_INTERNAL);
                }
                Err(err) => {
                    let is_timeout = matches!(err, EmbedError::Cancelled);
                    Log::warn(if req.mode == SearchMode::Vector {
                        "query embedding failed, vector search has no answer"
                    } else {
                        "query embedding failed, text-only search"
                    });
                    qv.clear();
                    degraded = Some(
                        if is_timeout {
                            "vector".to_string()
                        } else {
                            "vector-unavailable".to_string()
                        },
                    );
                }
            }
            if let Some(locked) = self.lock_error_for(s) {
                if s.http {
                    self.audit(s, "search refused locked", 0, "");
                }
                return Reply::err(locked);
            }
            let Some(st2) = (self.d.store)() else {
                return Reply::err(self.not_open_error());
            };
            store = st2;
        }

        let mut resp = if req.mode == SearchMode::Vector && qv.is_empty() {
            SearchResponse {
                count: 0,
                truncated: false,
                took_ms: 0,
                results: Vec::new(),
                degraded: None,
                has_more: false,
            }
        } else {
            match store.search(&req, &qv, max, self.max_response_bytes(s.kind)) {
                Ok(r) => r,
                Err(e) => {
                    Log::error_err("search failed", &e.to_string());
                    return Reply::err(Self::ERR_INTERNAL);
                }
            }
        };
        if s.kind != PipeKind::Ui {
            store.keep_shareable(&mut resp.results, |h| &h.id);
            resp.count = resp.results.len() as i32;
        }
        if degraded.is_some() {
            resp.degraded = degraded;
        }
        let weak_below = self.settings().index.weak_match_below;
        if weak_below > 0.0 {
            for h in &mut resp.results {
                h.weak = !h.text_match && f64::from(h.cosine.unwrap_or(0.0)) < weak_below;
            }
        }
        if s.kind == PipeKind::Mcp {
            mcp::mask_hits(&store, &mut resp, self.max_response_bytes(s.kind));
        }
        resp.took_ms = sw.elapsed().as_millis() as i64;
        if let Some(locked) = self.lock_error_for(s) {
            if s.http {
                self.audit(s, "search refused locked", 0, "");
            }
            return Reply::err(locked);
        }
        self.audit(s, "search", resp.count, &self.query_hash(&req.q));
        Reply::ok(CoreJson::to_string(&resp).unwrap())
    }

    pub(super) fn latest(&self, s: &ClientSession, args: &[&str], ct: &CancelToken) -> Reply {
        let n = match args {
            [] => 1i32,
            [raw] if raw.bytes().all(|b| b.is_ascii_digit()) => match raw.parse::<i32>() {
                Ok(v) if (1..=20).contains(&v) => v,
                _ => return Reply::err(Self::USAGE_LATEST),
            },
            _ => return Reply::err(Self::USAGE_LATEST),
        };
        if let Some(locked) = self.lock_error_for(s) {
            return Reply::err(locked);
        }
        if let Some(no) = self.read_refused(s, "latest", ct) {
            return no;
        }
        if self.rate_limited(s) {
            return Reply::err(Self::ERR_RATE);
        }
        let Some(store) = (self.d.store)() else {
            return Reply::err(self.not_open_error());
        };
        let mut resp = match store.latest(n, self.max_response_bytes(s.kind), s.latest_from.as_ref().map(|(id, ts)| (id.as_str(), *ts))) {
            Ok(r) => r,
            Err(e) => {
                Log::error_err("latest failed", &e.to_string());
                return Reply::err(Self::ERR_INTERNAL);
            }
        };
        if s.kind != PipeKind::Ui {
            store.keep_shareable(&mut resp.results, |h| &h.id);
            resp.count = resp.results.len() as i32;
        }
        if s.kind == PipeKind::Mcp {
            resp.results.reverse();
            mcp::mask_hits(&store, &mut resp, self.max_response_bytes(s.kind));
            resp.results.reverse();
        }
        if let Some(locked) = self.lock_error_for(s) {
            return Reply::err(locked);
        }
        self.audit(s, "latest", resp.count, "");
        Reply::ok(CoreJson::to_string(&resp).unwrap())
    }

    pub(super) fn get_capture(&self, s: &ClientSession, args: &[&str], ct: &CancelToken) -> Reply {
        if args.len() != 1 {
            return Reply::err(Self::USAGE_GET);
        }
        if let Some(locked) = self.lock_error_for(s) {
            return Reply::err(locked);
        }
        if let Some(no) = self.read_refused(s, "get", ct) {
            return no;
        }
        let Some(store) = (self.d.store)() else {
            return Reply::err(self.not_open_error());
        };
        let mut d = match store.get(args[0]) {
            Ok(v) => v,
            Err(_) => return Reply::err(Self::ERR_INTERNAL),
        };
        if s.kind != PipeKind::Ui && store.is_withheld(args[0]) {
            d = None;
        }
        // PRIVACY: only BetterRecall's own window gets the places of the text, no AI app and no command line.
        if s.kind != PipeKind::Ui
            && let Some(d) = d.as_mut()
        {
            d.places.clear();
        }
        if s.kind == PipeKind::Mcp
            && let Some(d) = d.as_mut()
        {
            mcp::mask_detail(d);
        }
        if let Some(locked) = self.lock_error_for(s) {
            return Reply::err(locked);
        }
        self.audit(s, "get", i32::from(d.is_some()), "");
        let Some(detail) = d else {
            return Reply::err(Self::ERR_NOT_FOUND);
        };
        let budget = self.max_response_bytes(s.kind).saturating_sub(32);
        Reply::ok(Self::fit_detail(&detail, budget))
    }

    pub fn fit_detail(d: &CaptureDetail, budget: usize) -> String {
        let mut json = CoreJson::to_string(d).unwrap();
        if json.len() <= budget {
            return json;
        }
        let mut cur = d.clone();
        if !cur.places.is_empty() {
            cur.places.clear();
            json = CoreJson::to_string(&cur).unwrap();
        }
        for _ in 0..24 {
            if cur.text.is_empty() || json.len() <= budget {
                break;
            }
            let over = json.len() - budget;
            let char_count = cur.text.chars().count();
            let cut = (over / 2 + 1).clamp(1, char_count);
            cur.text = cur.text.chars().take(char_count - cut).collect();
            json = CoreJson::to_string(&cur).unwrap();
        }
        json
    }

    pub(super) fn thumb(&self, s: &ClientSession, args: &[&str], ct: &CancelToken) -> Reply {
        if s.kind == PipeKind::Public && !self.settings().ipc.allow_thumbnails {
            return Reply::err(Self::ERR_THUMBS_OFF);
        }
        if args.is_empty() || args.len() > 2 {
            return Reply::err(Self::USAGE_THUMB);
        }
        let mut width = 320i32;
        if args.len() == 2 {
            if !args[1].bytes().all(|b| b.is_ascii_digit()) {
                return Reply::err(Self::USAGE_THUMB);
            }
            let Ok(w) = args[1].parse::<i32>() else {
                return Reply::err(Self::USAGE_THUMB);
            };
            if !(64..=1280).contains(&w) {
                return Reply::err("Invalid width.");
            }
            width = w;
        }
        if let Some(locked) = self.lock_error_for(s) {
            return Reply::err(locked);
        }
        if let Some(no) = self.read_refused(s, "thumb", ct) {
            return no;
        }
        // PRIVACY: a program gets no picture whose masking or filter check is being done again.
        let withheld = s.kind != PipeKind::Ui && (self.d.store)().is_none_or(|st| st.is_withheld(args[0]));
        let t = if withheld { None } else { self.d.thumbnailer.get_thumb(args[0], width, ct) };
        if let Some(locked) = self.lock_error_for(s) {
            return Reply::err(locked);
        }
        if s.kind != PipeKind::Ui {
            self.audit(s, "thumb", i32::from(t.is_some()), "");
        }
        let Some(thumb) = t else {
            return Reply::err(Self::ERR_NOT_FOUND);
        };
        Reply::ok(CoreJson::to_string(&thumb).unwrap())
    }

    pub(super) fn capture_info(&self, s: &ClientSession, args: &[&str]) -> Reply {
        if args.len() != 1 {
            return Reply::err(Self::USAGE_INFO);
        }
        if let Some(locked) = self.lock_error_for(s) {
            return Reply::err(locked);
        }
        let Some(store) = (self.d.store)() else {
            return Reply::err(self.not_open_error());
        };
        let info = match store.get_info(args[0]) {
            Ok(v) => v,
            Err(_) => return Reply::err(Self::ERR_INTERNAL),
        };
        self.audit(s, "info", i32::from(info.is_some()), "");
        let Some(info) = info else {
            return Reply::err(Self::ERR_NOT_FOUND);
        };
        Reply::ok(CoreJson::to_string(&info).unwrap())
    }

    pub(super) fn keyframe(&self, s: &ClientSession, args: &[&str]) -> Reply {
        if args.len() != 1 {
            return Reply::err(Self::USAGE_KEYFRAME);
        }
        if let Some(locked) = self.lock_error_for(s) {
            return Reply::err(locked);
        }
        let Some(store) = (self.d.store)() else {
            return Reply::err(self.not_open_error());
        };
        let t = match store.get_keyframe(args[0]) {
            Ok(v) => v,
            Err(_) => return Reply::err(Self::ERR_INTERNAL),
        };
        self.audit(s, "keyframe", i32::from(t.is_some()), "");
        let Some(kf) = t else {
            return Reply::err(Self::ERR_NOT_FOUND);
        };
        let mut ui = self.d.thumbnailer.transcode(kf, "ui");
        let reply = Reply::ok(CoreJson::to_string(&ui).unwrap());
        ui.bytes.zeroize();
        reply
    }

    pub(super) fn logs_export(&self, rest: &str) -> Reply {
        #[derive(serde::Deserialize)]
        struct Req {
            path: String,
            #[serde(default)]
            ui: String,
        }
        if rest.is_empty() {
            return Reply::err(Self::USAGE_LOGS_EXPORT);
        }
        let Ok(r) = serde_json::from_str::<Req>(rest) else {
            return Reply::err(Self::ERR_JSON);
        };
        if !crate::log_export::valid_dest(&r.path) {
            return Reply::err("Invalid path.");
        }
        let Some(home) = self.d.home.as_ref() else {
            return Reply::err(Self::ERR_INTERNAL);
        };
        let logs = br_contracts::DataPaths::logs_dir(home);
        let ui: String = r.ui.chars().take(64 * 1024).collect();
        match crate::log_export::write_bundle(
            &logs,
            std::path::Path::new(r.path.trim()),
            &self.d.agent.diag_report(),
            &ui,
            Self::APP_VERSION,
        ) {
            Ok(res) => Reply::ok(CoreJson::to_string(&res).unwrap()),
            Err(e) => {
                Log::warn(&format!("logs export failed: {e}"));
                Reply::err(&format!("Could not write the file: {e}"))
            }
        }
    }

    pub(super) fn export(&self, s: &ClientSession, rest: &str, ct: &CancelToken) -> Reply {
        if rest.is_empty() {
            return Reply::err(Self::USAGE_EXPORT);
        }
        let r: ExportRequest = match serde_json::from_str(rest) {
            Ok(v) => v,
            Err(_) => return Reply::err(Self::ERR_JSON),
        };
        if r.from >= r.to {
            return Reply::err("Invalid from.");
        }
        if !r.dry_run
            && (r.path.trim().is_empty()
                || !is_abs_path(&r.path)
                || !r.path.to_ascii_lowercase().ends_with(".zip")
                || r.path
                    .chars()
                    .any(|c| matches!(c, '<' | '>' | '"' | '|' | '?' | '*')))
        {
            return Reply::err("Invalid path.");
        }
        if let Some(locked) = self.lock_error_for(s) {
            return Reply::err(locked);
        }
        let Some(store) = (self.d.store)() else {
            return Reply::err(self.not_open_error());
        };
        if r.dry_run {
            return match CaptureExporter::count(&store, &r) {
                Ok(res) => Reply::ok(CoreJson::to_string(&res).unwrap()),
                Err(_) => Reply::err(Self::ERR_INTERNAL),
            };
        }

        let lock_tok = self.lock_token(s.kind);
        let linked = CancelSource::linked2(ct, &lock_tok);
        let linked_tok = linked.token();
        let cancel_flag = Arc::new(AtomicBool::new(linked_tok.is_cancelled()));
        let cancel_flag_cb = cancel_flag.clone();
        let _reg = linked_tok.on_cancel(move || cancel_flag_cb.store(true, Ordering::Release));

        let thumbs = self.d.thumbnailer.clone();
        let _export_guard = ActiveExportGuard::acquire(&self.active_exports);

        let is_locked = || self.is_locked(s.kind);
        let res = CaptureExporter::write_with_lock(
            &store,
            &r,
            move |kf, target| thumbs.transcode(kf, target),
            Some(is_locked),
            Some(&cancel_flag),
        );
        match res {
            Ok(result) => {
                if self.is_locked(s.kind) {
                    let _ = fs::remove_file(&r.path);
                    return Reply::err(Self::ERR_LOCKED);
                }
                self.audit(s, "export", result.count, "");
                Reply::ok(CoreJson::to_string(&result).unwrap())
            }
            Err(StoreError::ExportLocked) => Reply::err(Self::ERR_LOCKED),
            Err(StoreError::Cancelled) if !ct.is_cancelled() => Reply::err(Self::ERR_LOCKED),
            Err(StoreError::Cancelled) => Reply::err_close(Self::ERR_INTERNAL),
            Err(StoreError::ExportPurged) => {
                Log::info("export aborted: a purge ran during it");
                Reply::err(Self::ERR_PURGED_DURING)
            }
            Err(StoreError::Io(e)) => {
                Log::warn_err("export failed", &e.to_string());
                Reply::err(Self::export_io_error(&e))
            }
            Err(StoreError::DirectoryNotFound) => {
                Log::warn("export failed: directory not found");
                Reply::err("Export failed.")
            }
            Err(e) => {
                Log::error_err("export failed", &e.to_string());
                Reply::err(Self::ERR_INTERNAL)
            }
        }
    }

    pub(super) fn timeline_days(&self, s: &ClientSession, starts: &[&str]) -> Reply {
        let parsed: Option<Vec<_>> = starts.iter().map(|a| Self::try_iso(a)).collect();
        let Some(starts) = parsed.filter(|v| (2..=32).contains(&v.len()) && v.is_sorted_by(|a, b| a < b)) else {
            return Reply::err(Self::USAGE_TIMELINE);
        };
        if let Some(locked) = self.lock_error_for(s) {
            return Reply::err(locked);
        }
        let Some(store) = (self.d.store)() else {
            return Reply::err(self.not_open_error());
        };
        let Ok(items) = store.timeline_counts(&starts) else {
            return Reply::err(Self::ERR_INTERNAL);
        };
        self.audit(s, "timeline", items.iter().sum::<i64>().min(i64::from(i32::MAX)) as i32, "");
        Reply::ok(CoreJson::to_string(&ItemsReply { items }).unwrap())
    }

    pub(super) fn timeline(&self, s: &ClientSession, args: &[&str]) -> Reply {
        if let Some((&"days", starts)) = args.split_first() {
            return self.timeline_days(s, starts);
        }
        if !(2..=3).contains(&args.len()) {
            return Reply::err(Self::USAGE_TIMELINE);
        }
        let (Some(from), Some(to)) = (Self::try_iso(args[0]), Self::try_iso(args[1])) else {
            return Reply::err(Self::USAGE_TIMELINE);
        };
        let mut limit = 500i32;
        if args.len() == 3 {
            if !args[2].bytes().all(|b| b.is_ascii_digit()) {
                return Reply::err(Self::USAGE_TIMELINE);
            }
            let Ok(l) = args[2].parse::<i32>() else {
                return Reply::err(Self::USAGE_TIMELINE);
            };
            if l < 1 {
                return Reply::err("Invalid limit.");
            }
            limit = l.min(5000);
        }
        if from >= to {
            return Reply::err("Invalid from.");
        }
        if let Some(locked) = self.lock_error_for(s) {
            return Reply::err(locked);
        }
        let Some(store) = (self.d.store)() else {
            return Reply::err(self.not_open_error());
        };
        let Ok(items) = store.timeline(from, to, limit) else {
            return Reply::err(Self::ERR_INTERNAL);
        };
        self.audit(s, "timeline", items.len() as i32, "");
        Reply::ok(CoreJson::to_string(&ItemsReply { items }).unwrap())
    }

    pub(super) fn pauses(&self, s: &ClientSession, args: &[&str], ct: &CancelToken) -> Reply {
        const USAGE: &str = "Usage: pauses <from> <to>";
        let [a, b] = args else {
            return Reply::err(USAGE);
        };
        let (Some(from), Some(to)) = (Self::try_iso(a), Self::try_iso(b)) else {
            return Reply::err(USAGE);
        };
        if from >= to {
            return Reply::err("Invalid from.");
        }
        if let Some(locked) = self.lock_error_for(s) {
            return Reply::err(locked);
        }
        if let Some(no) = self.read_refused(s, "pauses", ct) {
            return no;
        }
        let Some(store) = (self.d.store)() else {
            return Reply::err(self.not_open_error());
        };
        match store.pause_spans(from, to) {
            Ok(spans) => {
                if s.kind != PipeKind::Ui {
                    self.audit(s, "pauses", spans.len() as i32, "");
                }
                Reply::ok(CoreJson::to_string(&spans).unwrap())
            }
            Err(_) => Reply::err(Self::ERR_INTERNAL),
        }
    }

    pub(super) fn audit_verb(&self, s: &ClientSession, args: &[&str]) -> Reply {
        let mut limit = 200i32;
        if args.len() > 1 {
            return Reply::err(Self::USAGE_AUDIT);
        }
        if args.len() == 1 {
            if !args[0].bytes().all(|b| b.is_ascii_digit()) {
                return Reply::err(Self::USAGE_AUDIT);
            }
            let Ok(l) = args[0].parse::<i32>() else {
                return Reply::err(Self::USAGE_AUDIT);
            };
            limit = l;
        }
        if !(1..=10_000).contains(&limit) {
            return Reply::err("Invalid limit.");
        }
        if let Some(locked) = self.lock_error_for(s) {
            return Reply::err(locked);
        }
        let Some(store) = (self.d.store)() else {
            return Reply::err(self.not_open_error());
        };
        let Ok(items) = store.read_audit(limit) else {
            return Reply::err(Self::ERR_INTERNAL);
        };
        Reply::ok(CoreJson::to_string(&ItemsReply { items }).unwrap())
    }

    pub(super) fn facets(&self, s: &ClientSession, args: &[&str]) -> Reply {
        let (from, to) = if args.len() == 2 {
            let (Some(f), Some(t)) = (Self::try_iso(args[0]), Self::try_iso(args[1])) else {
                return Reply::err(Self::USAGE_FACETS);
            };
            if f >= t {
                return Reply::err("Invalid from.");
            }
            (Some(f), Some(t))
        } else if args.is_empty() {
            (None, None)
        } else {
            return Reply::err(Self::USAGE_FACETS);
        };
        if let Some(locked) = self.lock_error_for(s) {
            return Reply::err(locked);
        }
        let Some(store) = (self.d.store)() else {
            return Reply::err(self.not_open_error());
        };
        let Ok(r): Result<FacetsReply, _> = store.facets(from, to, 30) else {
            return Reply::err(Self::ERR_INTERNAL);
        };
        Reply::ok(CoreJson::to_string(&r).unwrap())
    }

    pub(super) fn history(&self, s: &ClientSession, rest: &str) -> Reply {
        let (sub, text) = split_verb(rest);
        if let Some(locked) = self.lock_error_for(s) {
            return Reply::err(locked);
        }
        let Some(store) = (self.d.store)() else {
            return Reply::err(self.not_open_error());
        };
        let p = self.settings().privacy;
        let max = p.search_history_max.clamp(10, 1000);
        match sub.to_ascii_lowercase().as_str() {
            "" => {
                let items: Vec<HistoryEntry> = if p.search_history {
                    store.history(max).unwrap_or_default()
                } else {
                    Vec::new()
                };
                Reply::ok(CoreJson::to_string(&ItemsReply { items }).unwrap())
            }
            "add" if !text.trim().is_empty() && text.trim().encode_utf16().count() <= 1024 => {
                if p.search_history {
                    let _ = store.add_history(text.trim(), self.now(), max);
                }
                Reply::ok("null".to_string())
            }
            "delete" if !text.trim().is_empty() => {
                let _ = store.delete_history(Some(text.trim()));
                Reply::ok("null".to_string())
            }
            "clear" if text.is_empty() => {
                let _ = store.delete_history(None);
                Reply::ok("null".to_string())
            }
            _ => Reply::err(Self::USAGE_HISTORY),
        }
    }
}
