// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! What the pipe can ask of the agent.

use super::*;

impl AgentControl for AgentHost {
    fn get_status(&self) -> AgentStatus {
        let (reason, until) = self.pause.current();
        let paused = reason.is_some();
        let mcp_paused = reason.as_deref() == Some("mcp");
        let s = self.settings();
        let stats = self.store_stats();
        let index_queue = self.index_queue(&stats);
        let device = if self.supervisor.is_running() {
            self.supervisor
                .hello()
                .map(|h| h.device)
                .unwrap_or_else(|| "none".to_string())
        } else if self.supervisor.is_starting() {
            "starting".to_string()
        } else {
            "none".to_string()
        };
        let replay_text = if !self.supervisor.is_held() {
            self.capture().and_then(|c| c.replay_text())
        } else {
            None
        };
        let warnings = self.warnings_with(replay_text.as_ref());
        AgentStatus {
            capturing: Self::capture_state(
                self.capture_started.load(Ordering::Acquire),
                paused,
                s.capture.enabled,
                self.capture().is_some_and(|c| c.capture_stalled()),
            )
            .0,
            paused,
            paused_until: until,
            pause_reason: reason,
            locked: !self.is_unlocked(),
            unlocked_until: self.gate.until(),
            audio: self.audio_state(),
            queue: QueueState {
                pending: i32::try_from(stats.pending_new.max(0)).unwrap_or(i32::MAX),
            },
            device,
            store: stats,
            retention_days: s.retention.days,
            hotkeys_failed: self
                .hotkeys_failed
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
            warnings,
            user_paused: self.pause.paused_by_request(),
            unlock_needs: None,
            pause_detail: if self.pause.has("keylost") || self.pause.has("storeerror") || self.pause.has(PAUSE_HISTORY_NEWER) {
                self.key_lost_detail
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
            } else if mcp_paused {
                Some(format!(
                    "Paused by {}",
                    self.mcp_paused_by.lock().unwrap_or_else(|e| e.into_inner())
                ))
            } else {
                self.storage_floor_detail().map(str::to_string)
            },
            wrong_account: self.pause.has("keylost") && self.core.keys().wrong_account(),
            developer_mode_used: {
                self.sync_dev_mode_active(&s, false);
                br_contracts::developer::taint_file_exists(&self.opt.home)
            },
            reindex: self.reindex().and_then(|r| r.status()),
            gpu_yield: self.gpu_yield.status(&s),
            ocr_not_installed: s.ocr.enabled
                && self.keyframes().is_some_and(|k| k.ocr_not_installed()),
            capture_drops: self.capture_drops_status().0,
            replay_text,
            wgc_border: self
                .capture()
                .and_then(|c| c.wgc_border_status().map(str::to_string)),
            index_queue,
            nsfw_engine: self
                .supervisor()
                .hello()
                .as_ref()
                .and_then(br_contracts::NsfwEngineStatus::from_hello),
            amd_ep: if s.inference.amd_experimental || (self.measuring.is_some() && s.inference.amd_packages_allowed()) {
                br_contracts::AmdEpStatus::load(&DataPaths::amd_ep_status(&self.opt.home))
            } else {
                None
            },
            fallbacks: Some(super::super::fallbacks::snapshot()).filter(|f| !f.is_empty()),
            excluded_visible: self.capture().is_some_and(|c| c.excluded_visible()),
            bypass: Some(self.core.settings().bypass().active()).filter(|b| !b.is_empty()),
            bypass_programs: Some(self.core.settings().bypass().programs()).filter(|b| !b.is_empty()),
            update_offer: self.updater.offer(s.update.auto),
            gate_programs: self.gate_rt().is_some_and(|g| g.runs_programs()),
            gate_program_ran: self.gate_rt().is_some_and(|g| g.program_ran()),
            network_folder: network_folder_key(&s)
                .or_else(|| self.core.backup().uses_network_folder().then_some("backup.folder"))
                .map(str::to_string),
        }
    }

    fn model_measurements(&self) -> Option<br_contracts::ModelMeasurements> {
        self.measured_now()
    }

    fn gpu_request(&self, seconds: Option<u64>, by: &str) {
        self.request_gpu(seconds, by);
    }

    fn pause(&self, duration: Option<Duration>, reason: &str) {
        let r = if reason == "ipc" {
            "ipc"
        } else if let Some(label) = reason.strip_prefix("mcp:") {
            *self.mcp_paused_by.lock().unwrap_or_else(|e| e.into_inner()) = label.to_string();
            "mcp"
        } else {
            "user"
        };
        let now = Utc::now();
        let until = duration.map(|d| now + ChronoDuration::from_std(d).unwrap_or_default());
        self.pause.set(r, until);
        if r == "mcp"
            && let Some(st) = self.store()
            && let Err(e) = st.add_pause_span(
                now,
                until.unwrap_or(now + ChronoDuration::minutes(60)),
                reason.strip_prefix("mcp:").unwrap_or_default(),
            )
        {
            AgentLog::warn(&format!("pause span not recorded: {e}"));
        }
        self.save_holds();
        self.flush_audio();
        let desc = match duration {
            None => "until resume".to_string(),
            Some(d) => format!("for {:.0} min", d.as_secs_f64() / 60.0),
        };
        AgentLog::info(&format!("paused ({r}) {desc}"));
        self.raise_status(true);
    }

    fn resume(&self, reason: &str) {
        Self::clear_for_resume(&self.pause, reason);
        self.save_holds();
        if let Some(g) = self.guard.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            g.refresh();
        }
        if let Some(st) = self.store()
            && let Err(e) = st.end_pause_spans(Utc::now())
        {
            AgentLog::warn(&format!("pause span not ended: {e}"));
        }
        let msg = if reason != "ipc" {
            "resumed"
        } else if self.pause.has("user") {
            "resumed (ipc), user pause kept"
        } else {
            "resumed (ipc)"
        };
        AgentLog::info(msg);
        self.raise_status(true);
    }

    fn is_panic_paused(&self) -> bool {
        self.pause.has("panic")
    }

    fn is_unlocked(&self) -> bool {
        self.gate
            .is_ui_open(br_contracts::developer::effective_require_unlock(&self.settings()))
    }

    fn is_unlocked_for_pipes(&self) -> bool {
        self.gate
            .is_open(br_contracts::developer::effective_require_unlock(&self.settings()))
    }

    fn ui_presence(&self, presence: &str) {
        if let Some(p) = UiPresence::parse(presence) {
            self.gate.presence(p, ui_relock(&self.settings()));
            self.raise_status(false);
        }
    }

    fn is_user_locked(&self) -> bool {
        self.gate.is_user_locked()
    }

    fn ui_busy(&self, busy: bool) {
        if busy {
            self.gate.hold_ui();
        } else if self.gate.release_ui(ui_relock(&self.settings())) {
            self.raise_status(false);
        }
    }

    fn unlock(&self, ct: &CancelToken) -> bool {
        self.unlock_detailed(ct).is_verified()
    }

    fn audio_models_ready(&self) -> bool {
        AgentHost::audio_models_ready(self)
    }

    fn diag_report(&self) -> String {
        use crate::host::diag_log;
        let mut out = diag_log::system_line(
            &self.opt.home,
            br_core::ipc::command_processor::CommandProcessor::APP_VERSION,
        );
        out.push('\n');
        for l in diag_log::config_lines(&self.settings()) {
            out.push_str(&l);
            out.push('\n');
        }
        out.push_str("Performance:\n");
        for l in diag_log::performance_lines(
            &self.core.settings().current(),
            &self.settings(),
            &self.core.settings().perf_context(),
        ) {
            out.push_str(&l);
            out.push('\n');
        }
        out.push('\n');
        out.push_str(&crate::host::diagnostics::Diagnostics::report(self));
        let now_ms = tick_count64();
        let tr = self.transcriber.lock().unwrap_or_else(|e| e.into_inner()).clone();
        for src in self.open_audio_sources() {
            if !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(&format!(
                "audio {}: segments {}, queue dropped {}, dropped audio {} s, last 10 min dropped {}",
                src.source(),
                src.segments(),
                src.evicted(),
                src.dropped_ms() / 1000,
                src.loss_share_at(now_ms)
                    .map_or_else(|| "n/a".to_string(), |p| format!("{:.0} %", p * 100.0)),
            ));
            if let Some(tr) = tr.as_ref() {
                out.push_str(&format!(
                    ", transcriber gave up {}, blocked {}",
                    tr.gave_up(),
                    tr.blocked()
                ));
            }
            out.push('\n');
        }
        out
    }

    fn set_hello_owner(&self, hwnd: isize, client_pid: i32) {
        if client_pid > 0 && window_pid(hwnd) == Some(client_pid as u32) {
            *self.hello_owner.lock().unwrap_or_else(|e| e.into_inner()) = Some((hwnd, client_pid));
        }
    }

    fn note_ui_pid(&self, pid: i32) {
        if pid > 0 && !self.is_side_window(pid as u32) {
            self.last_ui_pid.store(pid as u32, Ordering::Release);
        }
    }

    fn ui_client_seen(&self, pid: i32) {
        let Ok(pid) = u32::try_from(pid) else {
            return;
        };
        if pid == 0
            || self.ui_tether.tracked() == pid
            || self.quit_requested_at.load(Ordering::Acquire) != 0
            || self.is_side_window(pid)
            || !is_ui_process(pid)
        {
            return;
        }
        let weak = self
            .weak_self
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let _ = self
            .ui_restart_pid
            .compare_exchange(pid, 0, Ordering::AcqRel, Ordering::Acquire);
        self.ui_tether.attach(pid, move |pid, code| {
            if let Some(h) = weak.upgrade() {
                h.on_ui_ended(pid, code);
            }
        });
    }

    fn unlock_detailed(&self, ct: &CancelToken) -> HelloVerifyResult {
        let s = self.settings();
        let locks = self.gate.locks();
        if !br_contracts::developer::effective_require_unlock(&s) {
            self.gate.release_user_lock();
            if !self.core.keys().needs_passphrase() {
                self.end_panic(locks);
            }
            self.save_holds();
            self.raise_status(true);
            return HelloVerifyResult::Verified;
        }
        let lock_before = self.lock_before_prompt();
        let hwnd = self.hello_hwnd();
        let cancel_flag = Arc::new(AtomicBool::new(ct.is_cancelled()));
        let flag_cb = cancel_flag.clone();
        let _reg = ct.on_cancel(move || flag_cb.store(true, Ordering::Release));
        let mut res = self.core.keys().verify_user_detailed(
            hwnd,
            "Unlock BetterRecall to view your history",
            Some(&cancel_flag),
        );
        if res.is_verified() {
            self.end_stale_lock(lock_before);
        }
        if res.is_verified() && !self.core.keys().needs_passphrase() {
            if self
                .gate
                .open_since(locks, s.security.unlock_timeout_min, ui_relock(&s))
            {
                self.end_panic(locks);
                self.save_holds();
            } else {
                AgentLog::info("unlock: BetterRecall was locked meanwhile and stays locked");
                res = HelloVerifyResult::Canceled;
            }
        }
        self.raise_status(true);
        res
    }

    fn verify_user(&self, ct: &CancelToken) -> HelloVerifyResult {
        self.verify_user_message(
            "Confirm it is you to set a new BetterRecall unlock password",
            ct,
        )
    }

    fn verify_user_message(&self, message: &str, ct: &CancelToken) -> HelloVerifyResult {
        let hwnd = self.hello_hwnd();
        let cancel_flag = Arc::new(AtomicBool::new(ct.is_cancelled()));
        let flag_cb = cancel_flag.clone();
        let _reg = ct.on_cancel(move || flag_cb.store(true, Ordering::Release));
        let lock_before = self.lock_before_prompt();
        let res = self
            .core
            .keys()
            .verify_user_detailed(hwnd, message, Some(&cancel_flag));
        if res.is_verified() {
            self.end_stale_lock(lock_before);
        }
        res
    }

    fn gate(&self, call: br_core::GateCall) -> Result<String, AgentError> {
        let Some(g) = self.gate_rt() else {
            return Err(AgentError::NotSupported);
        };
        if matches!(call, br_core::GateCall::Run { source: br_core::GateSource::Ui, .. }) {
            self.sync_gate_lock(&g, &self.settings());
        }
        g.call(call, self.is_unlocked())
    }

    fn note_local_ai(&self, failure_code: Option<&str>) {
        super::super::fallbacks::note_local_ai(failure_code.is_some());
    }

    fn notify_privacy(&self, title: &str, body: &str) {
        self.notify(Notification::Privacy, title, body, None);
    }

    fn dismiss_amd_notice(&self) {
        self.close_amd_notice();
    }

    fn dismiss_shortage(&self) {
        self.close_shortage();
    }

    fn forget_measurements(&self) -> Result<(), AgentError> {
        self.forget_measurements().map_err(AgentError::InvalidOperation)
    }

    fn retry_amd(&self) -> Result<(), AgentError> {
        self.try_amd_again().map_err(AgentError::InvalidOperation)
    }

    fn dismiss_privacy_restored_notice(&self) {
        *self
            .privacy_guard_notice
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }

    // LOCK: an unlock with the passphrase answers only after the store is open; open_store_loop does the rest of the start.
    fn open_store_now(&self) {
        if let Err(e) = self.core.open_store_if_loaded(&self.cts.token()) {
            AgentLog::warn_err("store open after the passphrase failed", &e.to_string());
        }
    }

    fn on_key_recovered(&self) {
        match self.core.open_store_if_loaded(&self.cts.token()) {
            Ok(true) => {
                AgentLog::info("store open after recovery code");
                self.on_store_open();
                return;
            }
            Ok(false) => {}
            Err(e) => AgentLog::warn_err("store open after recovery code failed", &e.to_string()),
        }
        self.raise_status(true);
    }

    fn on_warnings_changed(&self) {
        self.raise_status(true);
    }

    fn restart(&self) {
        self.restart_asked.store(true, Ordering::Release);
        self.take_balloon_back();
        self.request_quit_with_source("restart for a restore");
    }

    fn capture_recheck(&self) -> Result<br_contracts::CaptureRecheck, AgentError> {
        let borderless = self
            .capture()
            .map(|c| c.recheck_borderless())
            .unwrap_or_else(|| "unknown".to_string());
        Ok(br_contracts::CaptureRecheck { borderless })
    }

    fn ocr_retry(&self) -> Result<br_contracts::OcrRetry, AgentError> {
        let models_missing = self.text_models_missing();
        if models_missing.iter().any(|m| m == "ocr") {
            AgentLog::info("ocr retry: the OCR model is not installed; download it in Settings > Models");
            return Ok(br_contracts::OcrRetry { retried: false, models_missing });
        }
        if let Some(k) = self.keyframes() {
            k.retry_ocr();
        }
        if let Some(c) = self.capture() {
            c.retry_all();
        }
        self.supervisor.clear_backoff();
        if !self.models_downloading.load(Ordering::Acquire) {
            if let Some(ref hook) = *self
                .on_worker_restart_for_test
                .lock()
                .unwrap_or_else(|e| e.into_inner())
            {
                hook("ocr retry");
            }
            self.supervisor.request_restart("ocr retry");
        }
        AgentLog::info("ocr retry: text recognition is tested again on the next keyframe");
        Ok(br_contracts::OcrRetry { retried: true, models_missing })
    }

    fn reindex_start(&self) -> Result<br_contracts::ReindexStatus, AgentError> {
        let rx = self
            .reindex()
            .ok_or_else(|| AgentError::InvalidOperation("Reindex runner not ready.".to_string()))?;
        let st = rx.start_reindex().map_err(AgentError::InvalidOperation)?;
        self.raise_status(true);
        Ok(st)
    }

    fn reindex_stop(&self) -> Result<br_contracts::ReindexStatus, AgentError> {
        let rx = self
            .reindex()
            .ok_or_else(|| AgentError::InvalidOperation("Reindex runner not ready.".to_string()))?;
        let st = rx.stop_reindex().map_err(AgentError::InvalidOperation)?;
        self.raise_status(true);
        Ok(st)
    }

    fn embedding_switch_estimate(
        &self,
        family: &str,
    ) -> Result<br_contracts::EmbeddingSwitchEstimate, AgentError> {
        let norm = family.trim();
        if !br_contracts::embedding_models::EMBEDDING_MODELS.contains(&norm) {
            return Err(AgentError::InvalidOperation(
                "Unknown embedding model family.".to_string(),
            ));
        }
        let Some(store) = self.store() else {
            return Ok(br_contracts::EmbeddingSwitchEstimate {
                captures: 0,
                eta_s: 0,
            });
        };
        let to_siglip = norm == "siglip2";
        let (images, text) = store
            .count_switch_captures(to_siglip)
            .map_err(|e| AgentError::InvalidOperation(e.to_string()))?;
        let (img_ms, txt_ms) = Self::cached_bench(&self.last_bench, &self.core)
            .and_then(|r| r.inference)
            .and_then(|inf| {
                let row = inf
                    .devices
                    .iter()
                    .find(|d| d.ok && d.device == inf.chosen)
                    .or_else(|| inf.devices.iter().find(|d| d.ok))?;
                Some((row.image_ms.max(0.0), row.text_ms.max(0.0)))
            })
            .unwrap_or((150.0, 20.0));
        let captures = images + text;
        let total_ms = if norm == "text" {
            captures as f64 * txt_ms
        } else {
            images as f64 * img_ms + text as f64 * txt_ms
        };
        let eta_s = (total_ms / 1000.0).ceil() as i64;
        Ok(br_contracts::EmbeddingSwitchEstimate { captures, eta_s })
    }

    fn mcp_client(&self, server_pid: i32) -> br_core::ipc::mcp_gate::McpClientInfo {
        self.mcp_identity.resolve(server_pid)
    }

    fn process_created(&self, pid: i32) -> Option<u64> {
        let pid = u32::try_from(pid).ok()?;
        crate::native::get_process_image_path_and_creation(pid)?.1
    }

    fn gate_caller(
        &self,
        client_pid: i32,
        created: Option<u64>,
        image: &str,
    ) -> br_core::ipc::gate_callers::OutsideCaller {
        crate::host::mcp_approval::describe_caller(client_pid, created, image, &self.opt.install_dir)
    }

    fn gate_caller_prompt(&self, _id: &str, display: &str, script_host: bool) {
        let extra = if script_host
            && (display.contains(" running inline:") || display.contains(" running cmd:"))
        {
            "This program runs code typed on its command line, so it can only be allowed once."
        } else if script_host {
            "This is a script host: allowing it trusts any program on your account that can start this script, so prefer Allow once."
        } else {
            ""
        };
        let lang = self.lang();
        self.notify_as_written(
            Notification::RecallGate,
            &lang.say("A program wants to use Recall Gate"),
            &caller_prompt_text(lang, display, extra),
            Some("settings:gate"),
        );
        self.on_warnings_changed();
    }

    fn mcp_capture_app(
        &self,
        app: &str,
        ct: &CancelToken,
    ) -> Result<br_contracts::ThumbData, AgentError> {
        let s = self.settings();
        if !s.capture.consented || !s.capture.enabled {
            return Err(AgentError::InvalidOperation("Capture is off.".to_string()));
        }
        if self.get_status().paused {
            return Err(AgentError::InvalidOperation(
                "Capture is paused.".to_string(),
            ));
        }
        let mut shot = crate::host::capture_app::capture_app(app, &s.privacy)
            .map_err(AgentError::InvalidOperation)?;
        let p = &s.privacy;
        // PRIVACY: Enforce the explicit-image filter before returning a live MCP capture and zeroize the image bytes on refusal or error.
        let gate = crate::host::capture_app::nsfw_gate(p.nsfw_filter, || {
            self.worker
                .nsfw_check(&shot.bytes, &shot.mime, p.nsfw_threshold, ct)
                .map(|r| r.dropped)
                .map_err(|e| e.to_string())
        });
        if let Err(why) = gate {
            shot.bytes.zeroize();
            AgentLog::info(&format!("mcp capture_app_now: {why}"));
            return Err(AgentError::InvalidOperation(why.to_string()));
        }
        Ok(shot)
    }

    fn mcp_approve(
        &self,
        req: &br_core::ipc::mcp_gate::McpApprovalRequest,
        abandoned: &dyn Fn() -> bool,
    ) -> br_core::ipc::mcp_gate::McpApprovalReply {
        let s = self.settings();
        let ui = crate::host::mcp_approval::FluentPromptUi {
            install_dir: &self.opt.install_dir,
            theme: &s.ui.theme,
            accent: &s.ui.catppuccin_accent,
            language: &s.ui.language,
        };
        let reply = self.mcp_prompter.ask(req, abandoned, Some(ui));
        AgentLog::info(&format!(
            "approval: {} by {}: {:?}",
            req.tool,
            req.client.label(),
            reply.answer
        ));
        reply
    }

    fn os_integrity_state(&self) -> Result<OsIntegrityState, AgentError> {
        Ok(self
            .os_integrity
            .state(self.settings().security.os_integrity))
    }

    fn os_integrity_run(&self, _ct: &CancelToken) -> Result<OsIntegrityState, AgentError> {
        if self.os_integrity.run(OsIntegrityService::MANUAL_BUDGET) {
            self.raise_status(true);
        }
        self.os_integrity_state()
    }

    fn os_integrity_ignore(
        &self,
        check: &str,
        fingerprint: &str,
        ignore: bool,
    ) -> Result<OsIntegrityState, AgentError> {
        let before = self.os_integrity.critical_open();
        self.os_integrity
            .set_ignored(check, fingerprint, ignore)
            .map_err(AgentError::InvalidOperation)?;
        if before != self.os_integrity.critical_open() {
            self.raise_status(true);
        }
        self.os_integrity_state()
    }

    fn os_integrity_ignore_all(&self) -> Result<OsIntegrityState, AgentError> {
        let before = self.os_integrity.critical_open();
        self.os_integrity
            .ignore_all()
            .map_err(AgentError::InvalidOperation)?;
        if before != self.os_integrity.critical_open() {
            self.raise_status(true);
        }
        self.os_integrity_state()
    }

    fn open_read_gate(&self) {
        self.open_read_gate_since(self.gate.locks());
    }

    fn read_gate_locks(&self) -> u64 {
        self.gate.locks()
    }

    fn open_read_gate_since(&self, locks: u64) -> bool {
        let s = self.settings();
        if !self
            .gate
            .open_since(locks, s.security.unlock_timeout_min, ui_relock(&s))
        {
            return false;
        }
        self.end_panic(locks);
        self.save_holds();
        self.raise_status(true);
        true
    }

    // PRIVACY: Lock the read gate and flush thumbnails, replay samples, and held keyframes from RAM.
    fn lock(&self) {
        if let Some(g) = self.gate_rt() {
            g.cancel_shots();
        }
        self.gate.lock_by_user();
        self.gate_lock_now();
        self.save_holds();
        self.thumbs.clear_cache();
        self.sampler.clear();
        if let Some(k) = self.keyframes() {
            k.clear_hold("lock");
        }
        self.raise_status(true);
    }

    fn consent(&self) {
        let patch = serde_json::json!({ "capture": { "consented": true } });
        if let Some(err) = self.core.settings().try_update(&patch) {
            AgentLog::warn_err("consent update failed", &err);
            return;
        }
        self.snapshot_without_listener();
        self.pause.clear("consent");
        self.raise_status(true);
    }

    fn save_replay(&self, ct: &CancelToken) -> Result<ReplayClip, AgentError> {
        let s = self.settings();
        if !s.replay.enabled {
            let lite = br_contracts::Edition::parse(&s.inference.edition) == br_contracts::Edition::Lite;
            return Err(AgentError::InvalidOperation(
                if lite { br_core::CommandProcessor::ERR_NOT_IN_LITE } else { br_core::CommandProcessor::ERR_REPLAY_OFF }.to_string(),
            ));
        }
        let capture = self
            .capture()
            .ok_or_else(|| AgentError::InvalidOperation("Replay is not running.".to_string()))?;
        let _pass = self.core.enter_work().map_err(|e| AgentError::InvalidOperation(e.to_string()))?;
        // LOCK: Serialize replay saves via save_lock so concurrent saves do not collide on export scratch or clip IDs.
        let guard = self.save_lock.lock().unwrap_or_else(|e| e.into_inner());
        let sw = Instant::now();
        let (ts, id, path, encrypted, duration_ms) =
            self.write_replay_clip(|out| capture.save_replay(out), ct)?;
        let bytes = std::fs::metadata(&path)
            .map(|m| m.len() as i64)
            .unwrap_or(0);
        AgentLog::info(&format!(
            "replay saved: {duration_ms} ms, {} KiB, encrypted={encrypted}, {} ms",
            bytes / 1024,
            sw.elapsed().as_millis()
        ));
        if self.settings().replay.notify {
            self.notify(
                Notification::ReplaySaved,
                "Replay saved",
                &format!(
                    "Last {} s saved. Click to open the replay list.",
                    duration_ms / 1000
                ),
                None,
            );
        }
        // LOCK: storing the search frames can wait for a busy store, so save_lock is released first.
        drop(guard);
        self.index_replay_frames(&id, ts, duration_ms);
        Ok(ReplayClip {
            id,
            ts,
            duration_ms,
            bytes,
            encrypted,
            path: path.to_string_lossy().into_owned(),
        })
    }

    fn list_replays(&self) -> Vec<ReplayClip> {
        self.replays().list()
    }

    fn export_replay(&self, id: &str, path: &Path, ct: &CancelToken) -> Result<(), AgentError> {
        self.replays().export(id, path, ct)
    }

    fn read_replay(&self, id: &str, offset: u64) -> Result<br_contracts::ReplayPart, AgentError> {
        self.replays().read_part(id, offset)
    }

    fn delete_replay(&self, id: &str) -> Result<(), AgentError> {
        self.replays().delete(id)?;
        if let Some(st) = self.store()
            && let Err(e) = st.delete_replay_frames(id)
        {
            AgentLog::warn_err("replay frames delete", &e.to_string());
            if let StoreError::ImagesLeft { images, unreadable, .. } = e {
                self.notify_privacy(
                    "Some images are not deleted yet",
                    &br_core::CommandProcessor::images_left_text(images, unreadable),
                );
            }
        }
        Ok(())
    }

    fn panic(&self) {
        let me = self.weak_self.lock().unwrap_or_else(|e| e.into_inner()).upgrade();
        match me {
            Some(me) => me.panic_press("Choose Panic".to_string(), false)(),
            None => self.panic_lock(),
        }
    }

    fn bench(&self, ct: &CancelToken) -> Result<BenchResult, AgentError> {
        // LOCK: Non-blocking try-lock on bench_lock ensures only one benchmark runs at a time while holding pause reason "bench".
        let Some(_bench_guard) = crate::util::try_lock_recover(&self.bench_lock, "bench_lock")
        else {
            return Err(AgentError::InvalidOperation(
                "A benchmark is already running.".to_string(),
            ));
        };
        let _paused = self.pause.hold("bench");
        let local = self.bench_cancel_source();
        let l2 = local.clone();
        let _link = ct.on_cancel(move || l2.cancel());
        let ct = &local.token();
        let res = self.worker.bench(ct).map_err(|e| match e {
            WorkerError::Cancelled => AgentError::Cancelled,
            other => AgentError::Other(other.message().to_string()),
        })?;
        self.prune_stale_models();
        let mut updated = self.current_bench().unwrap_or_else(|| BenchReport {
            ts: Utc::now(),
            took_ms: 0,
            hardware: br_contracts::HardwareInfo::default(),
            inference: None,
            encoders: Vec::new(),
            replay_skipped: false,
            capture: None,
            search: None,
            recommendations: Vec::new(),
            cpu_threads: None,
            undo: None,
        });
        updated.inference = Some(res.clone());
        self.apply_bench_report(updated);
        Ok(res)
    }

    fn bench_full(&self, ct: &CancelToken) -> Result<BenchReport, AgentError> {
        let capture = self
            .capture()
            .ok_or_else(|| AgentError::InvalidOperation("Capture is not running.".to_string()))?;
        // LOCK: Non-blocking try-lock on bench_lock ensures only one benchmark runs at a time while holding pause reason "bench".
        let Some(_bench_guard) = crate::util::try_lock_recover(&self.bench_lock, "bench_lock")
        else {
            return Err(AgentError::InvalidOperation(
                "A benchmark is already running.".to_string(),
            ));
        };
        let _paused = self.pause.hold("bench");
        let local = self.bench_cancel_source();
        let l2 = local.clone();
        let _link = ct.on_cancel(move || l2.cancel());
        let ct = &local.token();
        let worker = self.worker.clone();
        let threads_worker = self.worker.clone();
        let settings_store = self.core.settings().clone();
        let devices = capture.devices().clone();
        let target = AgentBenchTarget::from_capture(
            capture,
            Arc::new(move |ct2| match worker.bench(ct2) {
                Ok(res) => Ok(Some(res)),
                Err(WorkerError::Cancelled) => Err(BenchError::Cancelled),
                Err(e) => Err(BenchError::Failed(e.message().to_string())),
            }),
            Arc::new(move || settings_store.effective()),
            devices,
        )
        .map_err(|e| match e {
            BenchError::Cancelled => AgentError::Cancelled,
            BenchError::Failed(msg) => AgentError::InvalidOperation(msg),
        })?
        .with_cpu_threads_bench(Arc::new(move |ct2| match threads_worker.bench_threads(ct2) {
            Ok(res) => Ok(res),
            Err(WorkerError::Cancelled) => Err(BenchError::Cancelled),
            Err(e) => Err(BenchError::Failed(e.message().to_string())),
        }));
        let report =
            BenchRunner::run(&target, Duration::from_millis(2500), Utc::now, ct).map_err(|e| {
                match e {
                    BenchError::Cancelled => AgentError::Cancelled,
                    BenchError::Failed(msg) => AgentError::Other(msg),
                }
            })?;
        AgentLog::info(&format!(
            "full benchmark completed in {} ms with {} encoder results",
            report.took_ms,
            report.encoders.len()
        ));
        self.prune_stale_models();
        self.apply_bench_report(report.clone());
        Ok(report)
    }

    fn bench_cancel(&self) {
        // LOCK: Drain bench_cancels before calling cancel() so cancellation callbacks cannot re-enter bench_cancels.
        let list = std::mem::take(
            &mut *self
                .bench_cancels
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        );
        let mut n = 0;
        for c in list.iter().filter_map(std::sync::Weak::upgrade) {
            c.cancel();
            n += 1;
        }
        if n > 0 {
            AgentLog::info("benchmark cancelled");
        }
    }

    fn models_list(&self) -> Result<ModelsList, AgentError> {
        let (catalog, _) = self.effective_catalog()?;
        let live_settings = self.core.settings().current();
        let models_dir = DataPaths::models_dir(&self.opt.home, &live_settings);
        let downloading = self.models_downloading.load(Ordering::Acquire)
            || br_fetch::models_download_running(&models_dir);
        let needed = crate::host::models::needed_for_edition(
            br_contracts::ModelFileList::load(&DataPaths::models_needed(&self.opt.home)),
            &catalog,
            br_contracts::Edition::parse(&live_settings.inference.edition)
                == br_contracts::Edition::Lite,
        );
        let lite = br_contracts::Edition::parse(&live_settings.inference.edition)
            == br_contracts::Edition::Lite;
        let mut list = crate::host::models::list_models(&models_dir, &catalog, downloading, &needed);
        let selection = br_fetch::Selection::load(&models_dir);
        let bytes_in = |edition: br_contracts::Edition, sets: &[br_fetch::ModelSet]| -> Vec<u64> {
            let mut s = Settings::clone(&live_settings);
            s.inference.edition = edition.as_str().to_string();
            let mut sel = selection.clone();
            self.keep_measured_files(&mut sel, &models_dir, &catalog, &s);
            let filter = br_contracts::nsfw::FILTER_COMPONENT;
            sel.set_wanted_if_absent(&models_dir, &catalog, filter, br_contracts::nsfw::filter_model_wanted(&s));
            sets.iter()
                .map(|set| crate::host::models::set_bytes(&models_dir, &catalog, *set, &sel))
                .collect()
        };
        let full = bytes_in(
            br_contracts::Edition::Full,
            &[br_fetch::ModelSet::Full, br_fetch::ModelSet::Minimal],
        );
        list.full_bytes = full[0];
        list.minimal_bytes = full[1];
        list.lite_bytes = bytes_in(br_contracts::Edition::Lite, &[br_fetch::ModelSet::Lite])[0];
        list.variant_bytes = crate::host::models::variant_missing_bytes(&models_dir, &catalog, lite);
        list.waits_for_unmetered = self.updater.metered().waiting();
        list.agent_download = self
            .agent_download
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|(d, _)| d.clone());
        Ok(list)
    }

    fn models_cancel(&self) -> Result<ModelsList, AgentError> {
        let running = self
            .agent_download
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|(_, cancel)| cancel.clone());
        if let Some(cancel) = running {
            cancel.cancel();
        }
        self.models_list()
    }

    fn models_download(
        &self,
        target: &str,
        emit: &mut dyn FnMut(ModelsProgress),
        ct: &CancelToken,
    ) -> Result<(), AgentError> {
        self.filter_download_cancelled.store(false, Ordering::Release);
        let seq = self.filter_choice_seq.load(Ordering::Acquire);
        let res = self.models_download_synced(target, emit, ct);
        if ct.is_cancelled()
            && Self::brings_filter(target)
            && self.filter_choice_seq.load(Ordering::Acquire) == seq
        {
            self.filter_download_cancelled.store(true, Ordering::Release);
        }
        res
    }

    fn models_remove(&self, id: &str) -> Result<ModelsList, AgentError> {
        let busy = || {
            Err(AgentError::InvalidOperation(
                "Wait until the model download ends.".to_string(),
            ))
        };
        if self.models_downloading.load(Ordering::Acquire) {
            return busy();
        }
        let (catalog, _) = self.effective_catalog()?;
        if catalog.component(id).is_none() {
            return Err(AgentError::InvalidOperation("Unknown model.".to_string()));
        }
        let live_settings = self.core.settings().current();
        let models_dir = DataPaths::models_dir(&self.opt.home, &live_settings);
        if br_fetch::models_download_running(&models_dir) {
            return busy();
        }
        let installed = br_fetch::installed_state(&models_dir, &catalog)
            .into_iter()
            .any(|(cid, st)| cid == id && st != br_fetch::ComponentState::Missing);
        if !installed {
            return Err(AgentError::InvalidOperation("This model is not installed.".to_string()));
        }
        match self.remove_models_held(&models_dir, &catalog, &[id]) {
            Ok(()) => {
                self.audio_models_checked_at.store(i64::MIN, Ordering::Release);
                AgentLog::info(&format!("models remove: {id}"));
                if let Err(e) = br_fetch::Selection::update(&models_dir, |sel| {
                    sel.removed_components.insert(id.to_string());
                }) {
                    AgentLog::warn(&format!("models: saving selection.json failed: {e}"));
                }
            }
            Err(e) => {
                AgentLog::warn(&format!("models remove {id} failed: {e}"));
                return Err(AgentError::InvalidOperation(format!(
                    "The model could not be removed: {e}."
                )));
            }
        }
        self.models_list()
    }

    fn update_status(&self) -> Result<UpdateStatus, AgentError> {
        Ok(self
            .updater
            .status(self.core.settings().current().update.auto))
    }

    fn update_check(&self, ct: &CancelToken) -> Result<UpdateStatus, AgentError> {
        let was_revoked = self.release_key_revoked();
        let res = self
            .updater
            .check(self.core.settings().current().update.auto, ct);
        if self.release_key_revoked() != was_revoked {
            self.raise_status(true);
        }
        res
    }

    fn update_download(
        &self,
        emit: &mut dyn FnMut(UpdateProgress),
        ct: &CancelToken,
    ) -> Result<(), AgentError> {
        self.updater.download(emit, ct)
    }

    fn update_apply(&self) -> Result<UpdateStatus, AgentError> {
        self.updater
            .apply(self.core.settings().current().update.auto)
    }

    fn on_panicked(&self, cb: Arc<dyn Fn() + Send + Sync>) -> ListenerGuard {
        let id = self.next_listener_id.fetch_add(1, Ordering::Relaxed);
        let list = self.panic_listeners.clone();
        list.lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((id, cb));
        ListenerGuard::new(move || {
            list.lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|(i, _)| *i != id);
        })
    }

    fn on_status_changed(&self, cb: Arc<dyn Fn(&AgentStatus) + Send + Sync>) -> ListenerGuard {
        let id = self.next_listener_id.fetch_add(1, Ordering::Relaxed);
        let list = self.status_listeners.clone();
        list.lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((id, cb));
        ListenerGuard::new(move || {
            list.lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|(i, _)| *i != id);
        })
    }

    fn on_gate_event(&self, cb: Arc<dyn Fn(&str) + Send + Sync>) -> ListenerGuard {
        let id = self.next_listener_id.fetch_add(1, Ordering::Relaxed);
        let list = self.gate_event_listeners.clone();
        list.lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((id, cb));
        ListenerGuard::new(move || {
            list.lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|(i, _)| *i != id);
        })
    }

    fn on_capture_stored(&self, cb: Arc<dyn Fn(&CaptureMeta) + Send + Sync>) -> ListenerGuard {
        let id = self.next_listener_id.fetch_add(1, Ordering::Relaxed);
        let list = self.capture_listeners.clone();
        list.lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((id, cb));
        ListenerGuard::new(move || {
            list.lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|(i, _)| *i != id);
        })
    }
}
