// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Replays, models, updates.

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
