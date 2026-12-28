// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Replays, benchmark, models, updates.

use super::*;

impl CommandProcessor {
    pub(super) fn replay(&self, s: &ClientSession, rest: &str, ct: &CancelToken) -> Reply {
        let (sub, tail) = split_verb(rest);
        let args: Vec<&str> = tail.split_whitespace().collect();
        let purge_epoch = self.purge_all_epoch.load(Ordering::Acquire);
        let sub_lower = sub.to_ascii_lowercase();
        if s.kind == PipeKind::Public {
            if !args.is_empty() || !matches!(sub_lower.as_str(), "save" | "list") {
                return Reply::err(Self::USAGE_REPLAY_PUBLIC);
            }
            if sub_lower == "save" && self.control_off(s) {
                return Reply::err(Self::ERR_CONTROL_OFF);
            }
        }

        let res: Result<Reply, AgentError> = match sub_lower.as_str() {
            "save" if args.is_empty() => {
                if self.key_needs_passphrase() {
                    return Reply::err(Self::ERR_LOCKED);
                }
                self.d
                    .agent
                    .save_replay(ct)
                    .map(|clip: ReplayClip| Reply::ok(CoreJson::to_string(&clip).unwrap()))
            }
            "list" if args.is_empty() => {
                if let Some(locked) = self.lock_error_for(s) {
                    return Reply::err(locked);
                }
                if let Some(no) = self.read_refused(s, "replay list", ct) {
                    return no;
                }
                let items = self.d.agent.list_replays();
                self.audit(s, "replay list", items.len() as i32, "");
                Ok(Reply::ok(
                    CoreJson::to_string(&ItemsReply { items }).unwrap(),
                ))
            }
            "export" if args.len() >= 2 => {
                let (id, path_raw) = split_verb(tail);
                let path = path_raw.trim();
                if !is_abs_path(path) {
                    return Reply::err(Self::USAGE_REPLAY);
                }
                if let Some(locked) = self.lock_error_for(s) {
                    return Reply::err(locked);
                }
                let lock_tok = self.lock_token(s.kind);
                let linked = CancelSource::linked2(ct, &lock_tok);
                let _export_guard = ActiveExportGuard::acquire(&self.active_exports);
                self.d
                    .agent
                    .export_replay(id, Path::new(path), &linked.token())
                    .map(|()| {
                        if self.is_locked(s.kind) {
                            let _ = fs::remove_file(path);
                            return Reply::err(Self::ERR_LOCKED);
                        }
                        self.audit(s, "replay export", 1, "");
                        Reply::ok("null".to_string())
                    })
            }
            // PRIVACY: a replay is played from pieces in memory, so no unencrypted file is written; the lock is checked for every piece.
            "read" if args.len() == 2 => {
                let Ok(offset) = args[1].parse::<u64>() else {
                    return Reply::err(Self::USAGE_REPLAY);
                };
                if let Some(locked) = self.lock_error_for(s) {
                    return Reply::err(locked);
                }
                self.d.agent.read_replay(args[0], offset).map(|mut part| {
                    let reply = if self.is_locked(s.kind) {
                        Reply::err(Self::ERR_LOCKED)
                    } else {
                        Reply::ok(CoreJson::to_string(&part).unwrap())
                    };
                    part.bytes.zeroize();
                    if offset == 0 {
                        self.audit(s, "replay play", 1, "");
                    }
                    reply
                })
            }
            "delete" if args.len() == 1 => {
                if let Some(locked) = self.lock_error_for(s) {
                    return Reply::err(locked);
                }
                self.d
                    .agent
                    .delete_replay(args[0])
                    .map(|()| Reply::ok("null".to_string()))
            }
            _ => return Reply::err(Self::USAGE_REPLAY),
        };

        match res {
            Ok(reply) => reply,
            Err(ref e)
                if self.purge_all_epoch.load(Ordering::Acquire) != purge_epoch
                    || is_replay_purge_refusal(e) =>
            {
                Log::info(&format!("replay {sub_lower}: purge all ran during it"));
                Reply::err(Self::ERR_PURGED_DURING)
            }
            Err(AgentError::Cancelled) if !ct.is_cancelled() => Reply::err(Self::ERR_LOCKED),
            Err(AgentError::Cancelled) => Reply::err_close(Self::ERR_INTERNAL),
            Err(AgentError::Locked) => Reply::err(Self::ERR_LOCKED),
            Err(AgentError::InvalidOperation(ref m)) if m == Self::ERR_LOCKED => {
                Reply::err(Self::ERR_LOCKED)
            }
            Err(AgentError::InvalidOperation(ref m)) if m == Self::ERR_REPLAY_OFF => {
                Log::info(&format!("replay {sub_lower}: instant replay is off"));
                Reply::err(Self::ERR_REPLAY_OFF)
            }
            Err(AgentError::InvalidOperation(ref m)) if m == Self::ERR_NOT_IN_LITE => {
                Reply::err(Self::ERR_NOT_IN_LITE)
            }
            Err(AgentError::InvalidOperation(ref m)) if m == Self::ERR_REPLAY_DRIVE_FULL => {
                Log::warn("replay not saved: the drive is full");
                Reply::err(Self::ERR_REPLAY_DRIVE_FULL)
            }
            Err(AgentError::NotFound) => Reply::err(Self::ERR_NOT_FOUND),
            Err(e) => {
                Log::error_err("replay command failed", &e.to_string());
                Reply::err(Self::ERR_INTERNAL)
            }
        }
    }

    pub(super) fn bench(&self, s: &ClientSession, args: &[&str], rest: &str, ct: &CancelToken) -> Reply {
        if args.is_empty() {
            return match self.d.agent.bench(ct) {
                Ok(r) => Reply::ok(CoreJson::to_string(&r).unwrap()),
                Err(AgentError::Cancelled) if ct.is_cancelled() => {
                    Reply::err_close(Self::ERR_INTERNAL)
                }
                Err(_) => Reply::err(Self::ERR_INTERNAL),
            };
        }
        if args[0].eq_ignore_ascii_case("remember") {
            let (_, json) = split_verb(rest);
            return self.bench_remember(json);
        }
        if args.len() != 1 {
            return Reply::err(Self::USAGE_BENCH);
        }
        match args[0].to_ascii_lowercase().as_str() {
            "undo" => self.bench_undo(s),
            "full" => {
                let sw = Instant::now();
                let mut report = match self.d.agent.bench_full(ct) {
                    Ok(r) => r,
                    Err(AgentError::Cancelled) if ct.is_cancelled() => {
                        return Reply::err_close(Self::ERR_INTERNAL);
                    }
                    Err(_) => return Reply::err(Self::ERR_INTERNAL),
                };
                if let Some(search) = self.run_search_bench(s.kind) {
                    report.search = Some(search);
                }
                report.took_ms = report.took_ms.max(sw.elapsed().as_millis() as i64);
                let eff_s = self.live();
                let rec_limits = crate::recommender::RecLimits {
                    cpu_limit_pct: eff_s.budget.rec_cpu_limit_pct,
                    realtime_share: eff_s.budget.rec_realtime_share,
                };
                report.recommendations =
                    Recommender::recommend_with(&report, &eff_s, rec_limits);
                report.undo = self.load_report().and_then(|r| r.undo);
                self.save_report(&report);
                Reply::ok(CoreJson::to_string(&report).unwrap())
            }
            "last" => match self.load_report() {
                Some(r) => Reply::ok(CoreJson::to_string(&r).unwrap()),
                None => Reply::err(Self::ERR_NOT_FOUND),
            },
            "cancel" => {
                self.d.agent.bench_cancel();
                Reply::ok("null".to_string())
            }
            _ => Reply::err(Self::USAGE_BENCH),
        }
    }

    pub(super) fn bench_remember(&self, json: &str) -> Reply {
        let Ok(undo) = serde_json::from_str::<Value>(json) else {
            return Reply::err(Self::ERR_JSON);
        };
        if !undo.is_object() {
            return Reply::err(Self::ERR_JSON);
        }
        let Some(mut report) = self.load_report() else {
            return Reply::err(Self::ERR_NOT_FOUND);
        };
        report.undo = Some(match report.undo.take() {
            Some(prev) => crate::recommender::merge_undo(prev, undo),
            None => undo,
        });
        self.save_report(&report);
        Reply::ok("null".to_string())
    }

    pub(super) fn bench_undo(&self, s: &ClientSession) -> Reply {
        let Some(mut report) = self.load_report() else {
            return Reply::err(Self::ERR_NOT_FOUND);
        };
        let Some(undo) = report.undo.clone() else {
            return Reply::err(Self::ERR_NOT_FOUND);
        };
        let reply = self.settings_verb(s, &format!("set {}", CoreJson::to_string(&undo).unwrap()));
        if reply.is_ok() {
            report.undo = None;
            self.save_report(&report);
            Log::info("bench: applied recommendations undone");
        }
        reply
    }

    pub fn run_search_bench(&self, kind: PipeKind) -> Option<SearchBench> {
        let store = (self.d.store)()?;
        if self.is_locked(kind) {
            return None;
        }
        let rows = store.stats().ok()?.rows;
        if rows == 0 {
            return None;
        }
        let dim = store
            .space()
            .map_or(self.settings().index.dim, |sp| sp.dim)
            .max(1) as usize;
        let mut seed = 2026_1110_u64;
        let mut next_f32 = || -> f32 {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let u = ((seed >> 11) as f64) / ((1u64 << 53) as f64);
            (u * 2.0 - 1.0) as f32
        };
        let mut vec_ms = Vec::with_capacity(20);
        let mut hyb_ms = Vec::with_capacity(20);
        for i in 0..20 {
            let mut q = vec![0.0f32; dim];
            for x in &mut q {
                *x = next_f32();
            }
            let t = Instant::now();
            let _ = store.search(
                &SearchRequest {
                    q: "x".to_string(),
                    limit: Some(10),
                    offset: None,
                    from: None,
                    to: None,
                    app: None,
                    kind: None,
                    mode: SearchMode::Vector,
                    site: None,
                },
                &q,
                10,
                Self::UI_MAX_RESPONSE_BYTES,
            );
            vec_ms.push(t.elapsed().as_secs_f64() * 1000.0);

            let t = Instant::now();
            let _ = store.search(
                &SearchRequest {
                    q: Self::BENCH_WORDS[i % Self::BENCH_WORDS.len()].to_string(),
                    limit: Some(10),
                    offset: None,
                    from: None,
                    to: None,
                    app: None,
                    kind: None,
                    mode: SearchMode::Hybrid,
                    site: None,
                },
                &q,
                10,
                Self::UI_MAX_RESPONSE_BYTES,
            );
            hyb_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        Some(SearchBench {
            rows,
            vector_ms: (median(&mut vec_ms) * 100.0).round() / 100.0,
            hybrid_ms: (median(&mut hyb_ms) * 100.0).round() / 100.0,
        })
    }

    pub(super) fn save_report(&self, report: &BenchReport) {
        let (Some(blobs), Some(home)) = (self.d.blobs.as_ref(), self.d.home.as_ref()) else {
            Log::info("bench report not saved (no key)");
            return;
        };
        if !self.d.keys.key_loaded() {
            Log::info("bench report not saved (no key)");
            return;
        }
        let path = DataPaths::bench_report(home);
        let tmp = PathBuf::from(format!("{}.tmp", path.display()));
        let Ok(json) = CoreJson::to_string(report) else {
            return;
        };
        let res = (|| -> Result<(), Box<dyn std::error::Error>> {
            let mut w = blobs.open_write(&tmp)?;
            w.write_all(json.as_bytes())?;
            w.finish()?;
            win32::move_replace(&tmp, &path)?;
            Ok(())
        })();
        if let Err(e) = res {
            Log::warn_err("bench report save failed", &e.to_string());
        }
    }

    pub(super) fn load_report(&self) -> Option<BenchReport> {
        let (Some(blobs), Some(home)) = (self.d.blobs.as_ref(), self.d.home.as_ref()) else {
            return None;
        };
        self.d.keys.key_loaded().then(|| read_bench_report(blobs, home)).flatten()
    }

    pub(super) fn models_verb(&self, args: &[&str], ct: &CancelToken) -> Reply {
        if args.is_empty() {
            return Reply::err(Self::USAGE_MODELS);
        }
        match args[0].to_ascii_lowercase().as_str() {
            "list" if args.len() == 1 => match self.d.agent.models_list() {
                Ok(list) => Reply::ok(CoreJson::to_string(&list).unwrap()),
                Err(AgentError::InvalidOperation(msg)) => Reply::err(&msg),
                Err(AgentError::NotSupported) => Reply::err("Not supported."),
                Err(e) => {
                    Log::error_err("models list failed", &e.to_string());
                    Reply::err(Self::ERR_INTERNAL)
                }
            },
            "remove" if args.len() == 2 => match self.d.agent.models_remove(args[1]) {
                Ok(list) => Reply::ok(CoreJson::to_string(&list).unwrap()),
                Err(AgentError::InvalidOperation(msg)) => Reply::err(&msg),
                Err(AgentError::NotSupported) => Reply::err("Not supported."),
                Err(e) => {
                    Log::error_err("models remove failed", &e.to_string());
                    Reply::err(Self::ERR_INTERNAL)
                }
            },
            "cancel" if args.len() == 1 => match self.d.agent.models_cancel() {
                Ok(list) => Reply::ok(CoreJson::to_string(&list).unwrap()),
                Err(AgentError::InvalidOperation(msg)) => Reply::err(&msg),
                Err(AgentError::NotSupported) => Reply::err("Not supported."),
                Err(e) => {
                    Log::error_err("models cancel failed", &e.to_string());
                    Reply::err(Self::ERR_INTERNAL)
                }
            },
            "download" if args.len() == 2 => {
                let target = args[1].to_string();
                let agent = self.d.agent.clone();
                let ct_owned = ct.clone();
                Reply::stream(move |emit_line| {
                    let res = agent.models_download(
                        &target,
                        &mut envelope_emitter::<ModelsProgress, _>(emit_line),
                        &ct_owned,
                    );
                    match res {
                        Ok(()) => {}
                        Err(AgentError::InvalidOperation(msg)) => {
                            emit_line(Envelope::error(&msg));
                        }
                        Err(AgentError::NotSupported) => {
                            emit_line(Envelope::error("Not supported."));
                        }
                        Err(AgentError::Cancelled) => {
                            if let Ok(line) = Envelope::ok(&ModelsProgress {
                                phase: "cancelled".to_string(),
                                done_bytes: 0,
                                total_bytes: 0,
                                file: None,
                                error: None,
                            }) {
                                emit_line(line);
                            }
                        }
                        Err(e) => {
                            Log::error_err("models download failed", &e.to_string());
                            emit_line(Envelope::error(Self::ERR_INTERNAL));
                        }
                    }
                })
            }
            _ => Reply::err(Self::USAGE_MODELS),
        }
    }

    pub(super) fn update_verb(&self, args: &[&str], ct: &CancelToken) -> Reply {
        if args.len() != 1 {
            return Reply::err(Self::USAGE_UPDATE);
        }
        match args[0].to_ascii_lowercase().as_str() {
            "status" => match self.d.agent.update_status() {
                Ok(st) => Reply::ok(CoreJson::to_string(&st).unwrap()),
                Err(AgentError::InvalidOperation(msg)) => Reply::err(&msg),
                Err(AgentError::NotSupported) => Reply::err("Not supported."),
                Err(e) => {
                    Log::error_err("update status failed", &e.to_string());
                    Reply::err(Self::ERR_INTERNAL)
                }
            },
            "check" => match self.d.agent.update_check(ct) {
                Ok(st) => Reply::ok(CoreJson::to_string(&st).unwrap()),
                Err(AgentError::InvalidOperation(msg)) => Reply::err(&msg),
                Err(AgentError::NotSupported) => Reply::err("Not supported."),
                Err(AgentError::Cancelled) => Reply::err_close(Self::ERR_INTERNAL),
                Err(e) => {
                    Log::error_err("update check failed", &e.to_string());
                    Reply::err(Self::ERR_INTERNAL)
                }
            },
            "download" => {
                let agent = self.d.agent.clone();
                let ct_owned = ct.clone();
                Reply::stream(move |emit_line| {
                    let res = agent.update_download(
                        &mut envelope_emitter::<UpdateProgress, _>(emit_line),
                        &ct_owned,
                    );
                    match res {
                        Ok(()) => {}
                        Err(AgentError::InvalidOperation(msg)) => {
                            emit_line(Envelope::error(&msg));
                        }
                        Err(AgentError::NotSupported) => {
                            emit_line(Envelope::error("Not supported."));
                        }
                        Err(AgentError::Cancelled) => {
                            if let Ok(line) = Envelope::ok(&UpdateProgress {
                                phase: "cancelled".to_string(),
                                done_bytes: 0,
                                total_bytes: 0,
                                error: None,
                            }) {
                                emit_line(line);
                            }
                        }
                        Err(e) => {
                            Log::error_err("update download failed", &e.to_string());
                            emit_line(Envelope::error(Self::ERR_INTERNAL));
                        }
                    }
                })
            }
            "apply" => match self.d.agent.update_apply() {
                Ok(st) => Reply::ok(CoreJson::to_string(&st).unwrap()),
                Err(AgentError::InvalidOperation(msg)) => Reply::err(&msg),
                Err(AgentError::NotSupported) => Reply::err("Not supported."),
                Err(e) => {
                    Log::error_err("update apply failed", &e.to_string());
                    Reply::err(Self::ERR_INTERNAL)
                }
            },
            _ => Reply::err(Self::USAGE_UPDATE),
        }
    }

    pub(super) fn stream_gate(&self, stream: &PipeStream, caller: GateSubCaller, ct: &CancelToken) {
        let cts = Arc::new(CancelSource::linked(ct));
        let sub_ct = cts.token();
        let producer = self.gate_subscribe_stream(caller, cts.clone());
        let drain_handle = cancel_on_close(stream, &cts);
        producer(&mut |line| {
            if stream.write_line(&line, None, &sub_ct).is_err() {
                cts.cancel();
            }
        });
        cts.cancel();
        if let Ok(h) = drain_handle {
            let _ = h.join();
        }
    }
}
