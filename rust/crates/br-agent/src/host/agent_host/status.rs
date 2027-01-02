// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Status, warnings and the slow maintenance.

use super::*;

impl AgentHost {
    pub(super) fn audit_agent(&self, verb: &str) {
        if let Some(st) = self.store()
            && let Err(e) = st.append_audit(&br_contracts::AuditEntry {
                ts: Utc::now(),
                pipe: "agent".to_string(),
                client_pid: std::process::id() as i32,
                client_image: String::new(),
                verb: verb.to_string(),
                result_count: 1,
                query_sha256: String::new(),
            })
        {
            AgentLog::warn_err("audit append failed", &e.to_string());
        }
    }

    pub(super) fn status_tip(&self) -> Option<String> {
        if self.panic_armed() {
            return None;
        }
        let bypass = bypass_until(&self.bypass_ends(), Local::now());
        let lang = self.lang();
        let line = lang.say(&self.status_line());
        let name = if self.updater.offer(false).is_some() { "BetterRecall (update available)" } else { "BetterRecall" };
        Some(match bypass {
            Some(until) => format!("{}: {}.{}{line}", lang.say(name), lang.say(&until), lang.gap()),
            None => format!("{}: {line}", lang.say(name)),
        })
    }

    pub fn sync_key_lock_pause(pause: &PauseController, store_open: bool, needs_passphrase: bool) {
        if !store_open && needs_passphrase {
            pause.set("keylocked", None);
        }
    }

    pub(super) fn status_line(&self) -> String {
        let (reason, until) = self.pause.current();
        let s = self.settings();
        let Some(reason) = reason else {
            if !self.capture_started.load(Ordering::Acquire) {
                return "Starting".to_string();
            }
            if self.release_key_revoked() {
                return "BetterRecall's installed files are signed with a key that has been withdrawn. Update BetterRecall.".to_string();
            }
            if !VcRuntime::present() {
                return "Capturing (search off: install the Microsoft Visual C++ 2015-2022 Redistributable, x64)".to_string();
            }
            if Self::capture_state(
                true,
                false,
                s.capture.enabled,
                self.capture().is_some_and(|c| c.capture_stalled()),
            )
            .1
            {
                return "Not capturing: no images from the screen".to_string();
            }
            if s.ocr.enabled
                && self.keyframes().is_some_and(|k| {
                    ocr_missing_warning(k.ocr_not_installed() || self.no_windows_language(&s), &s)
                })
            {
                return if !s.privacy.require_text_recognition {
                    "Capturing (screens saved without text redaction: text recognition not installed)"
                } else if self.no_windows_language(&s) {
                    "Not saving new screens: no Windows language with text recognition"
                } else {
                    "Not saving new screens: text recognition not installed"
                }
                .to_string();
            }
            if s.ocr.enabled && self.keyframes().is_some_and(|k| k.ocr_failing()) {
                return if ocr_failure_drops_keyframes(&s) {
                    "Not saving new screens: text recognition failing".to_string()
                } else {
                    "Capturing (keyframes without text: text recognition failing)".to_string()
                };
            }
            if s.replay.enabled
                && let Some(err) = self.capture().and_then(|c| c.replay_last_error())
                && err.starts_with("encoder failed")
            {
                return format!("Capturing (replay {err})");
            }
            if let Some(budget) = self.keyframes().and_then(|k| k.budget_status()) {
                return budget;
            }
            return "Capturing".to_string();
        };

        match reason.as_str() {
            "consent" if self.core.settings().load_error().is_some() => {
                "Waiting for consent (settings.json unreadable, defaults in use until you save)"
                    .to_string()
            }
            "consent" => "Waiting for consent".to_string(),
            "keylocked" => "Locked: enter passphrase".to_string(),
            "keylost" if self.core.keys().wrong_account() => "Paused: the history belongs to another Windows account".to_string(),
            "keylost" => "Paused: the history cannot be opened".to_string(),
            "storeerror" => "Paused: storage could not be opened, retrying".to_string(),
            PAUSE_HISTORY_NEWER if self.key_lost_detail.lock().unwrap_or_else(|e| e.into_inner()).as_deref() == Some(br_contracts::HISTORY_UNREADABLE) => {
                "Paused: the history is damaged. Restore a backup".to_string()
            }
            PAUSE_HISTORY_NEWER => "Paused: the history was made by a newer version. Update BetterRecall".to_string(),
            "lock" => "Paused: session locked".to_string(),
            "panic" => "Paused after panic: unlock to resume".to_string(),
            "fullscreen" => "Paused: fullscreen".to_string(),
            "restore" => "Paused: read the message about the restore first".to_string(),
            "storage" if self.storage_floor_detail().is_some() => "Paused: drive nearly full".to_string(),
            "storage" => "Paused: storage limit".to_string(),
            "mcp" => {
                let by = self
                    .mcp_paused_by
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                match until {
                    Some(u) => {
                        let local: DateTime<Local> = u.with_timezone(&Local);
                        format!("Paused by {by} until {}", local.format("%H:%M"))
                    }
                    None => format!("Paused by {by}"),
                }
            }
            _ => match until {
                Some(u) => {
                    let local: DateTime<Local> = u.with_timezone(&Local);
                    format!("Paused until {}", local.format("%H:%M"))
                }
                None => "Paused".to_string(),
            },
        }
    }

    pub(super) fn raise_status(&self, force: bool) {
        let st = self.get_status();
        let warnings_str = st
            .warnings
            .as_ref()
            .map(|w| w.join(","))
            .unwrap_or_default();
        let pipes_open = self.is_unlocked_for_pipes();
        let now_ms = tick_count64();
        let reindex_key = {
            let mut rp = self
                .last_reindex_push
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            match st.reindex.as_ref() {
                None => {
                    *rp = ReindexPushState::default();
                    String::new()
                }
                Some(rx) => {
                    let (push_done, push_eta) = if !rx.active {
                        (rx.done, rx.eta_secs)
                    } else {
                        let pct_changed = (rx.done - rp.last_done).abs() * 100 >= rx.total.max(1);
                        let finished = rx.total > 0 && rx.done >= rx.total && rx.done != rp.last_done;
                        let time_elapsed = (rx.done != rp.last_done || rx.eta_secs != rp.last_eta)
                            && now_ms.saturating_sub(rp.last_push_ms) >= 10_000;
                        if force || pct_changed || finished || time_elapsed {
                            (rx.done, rx.eta_secs)
                        } else {
                            (rp.last_done, rp.last_eta)
                        }
                    };
                    format!(
                        "{},{},{},{:?},{:?},{},{},{:?}",
                        rx.offer_ocr,
                        rx.offer_embed,
                        rx.active,
                        rx.phase,
                        rx.state,
                        rx.total,
                        push_done,
                        push_eta
                    )
                }
            }
        };
        let gpu_key = st
            .gpu_yield
            .as_ref()
            .map(|g| {
                let names: Vec<&str> = g.programs.iter().map(|p| p.name.as_str()).collect();
                format!("{}:{}", g.mode, names.join(","))
            })
            .unwrap_or_default();
        let key = format!(
            "{}|{}|{:?}|{:?}|{}|{}|{}|{:?}|{}|{pipes_open}|{warnings_str}|{reindex_key}|{gpu_key}|{:?}|{:?}|{}|{}|{:?}|{:?}|{:?}|{:?}|{:?}",
            st.capturing,
            st.paused,
            st.pause_reason,
            st.paused_until,
            st.locked,
            st.device,
            st.queue.pending,
            st.audio,
            st.user_paused,
            st.wgc_border,
            st.amd_ep,
            super::super::fallbacks::generation(),
            st.excluded_visible,
            st.bypass,
            st.bypass_programs,
            st.pause_detail,
            st.update_offer,
            st.monitor_choice
        );
        {
            let mut last = self
                .last_status_key
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if !force && *last == key {
                return;
            }
            *last = key;
        }
        if let Some(ref rx) = st.reindex {
            let mut rp = self
                .last_reindex_push
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            rp.last_done = rx.done;
            rp.last_eta = rx.eta_secs;
            rp.last_push_ms = now_ms;
        }
        let listeners: Vec<StatusListener> = self
            .status_listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(_, cb)| cb.clone())
            .collect();
        for cb in listeners {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cb(&st))).is_err() {
                AgentLog::warn("StatusChanged handler panicked");
            }
        }
    }

    pub(super) fn text_index_step(&self) {
        let Some(store) = self.store() else { return };
        match store.rebuild_text_index(TEXT_INDEX_STEP) {
            Ok(_) | Err(StoreError::Disposed | StoreError::Cancelled) => {}
            Err(e) => AgentLog::warn_err("text index", &e.to_string()),
        }
    }

    pub(super) fn daily_tpm_check(&self) {
        if self.store().is_none() {
            return;
        }
        let due = {
            let last = self
                .last_tpm_health_check
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            last.is_none_or(|t| Utc::now().signed_duration_since(t) >= ChronoDuration::hours(24))
        };
        if !due {
            return;
        }
        let was = self.core.keys().tpm_key_at_risk();
        let _ = self.core.keys().check_tpm_health();
        *self
            .last_tpm_health_check
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(Utc::now());
        if self.core.keys().tpm_key_at_risk() != was {
            self.raise_status(true);
        }
    }

    // LOCK: the store-open steps run in the reply to a recovery code and on the status timer, and a maintenance can take minutes, so it gets its own thread.
    pub(super) fn maintenance_beside(&self) {
        let me = self.weak_self.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Err(e) = thread::Builder::new()
            .name("BetterRecall.Maintenance".to_string())
            .spawn(move || {
                if let Some(h) = me.upgrade() {
                    h.maintenance();
                }
            })
        {
            AgentLog::warn_err("maintenance not started, the next one is in an hour", &e.to_string());
        }
    }

    pub(super) fn maintenance(&self) {
        let _one = self.maintaining.lock().unwrap_or_else(|e| e.into_inner());
        self.daily_tpm_check();
        let Some(store) = self.store() else { return };
        let sw = Instant::now();
        let mut skip_logged = self.retention_skip_logged.load(Ordering::Acquire);
        let allowed = Self::retention_allowed(Some(self.core.settings()), &mut skip_logged);
        self.retention_skip_logged
            .store(skip_logged, Ordering::Release);
        let allowed = self.core.settle_limits() && allowed;
        let s = self.settings();
        let allowed = allowed && self.date_trusted(&store, s.retention.days);
        match store.run_maintenance(&s, allowed) {
            Ok(()) => {
                AgentLog::info(&format!(
                    "maintenance done in {} ms",
                    sw.elapsed().as_millis()
                ));
                self.storage_check();
            }
            Err(e) => AgentLog::warn_err("maintenance", &e.to_string()),
        }
    }

    pub(super) fn date_trusted(&self, store: &EncryptedStore, retention_days: i32) -> bool {
        let mut clock = self.retention_clock.lock().unwrap_or_else(|e| e.into_inner());
        let saved = store.get_meta(RETENTION_CLOCK_META_KEY).ok().flatten();
        clock.load(saved.as_deref());
        let newest = if saved.is_none() {
            store.stats().ok().and_then(|s| s.newest).map(|t| t.timestamp_millis())
        } else {
            None
        };
        let ok = clock.allow(
            Utc::now().timestamp_millis(),
            tick_count64(),
            retention_days,
            newest,
        );
        if let Err(e) = store.set_meta(RETENTION_CLOCK_META_KEY, Some(&clock.to_json())) {
            AgentLog::warn_err("maintenance: clock state not saved", &e.to_string());
        }
        ok
    }

    pub fn capture_drops_status(&self) -> (Option<CaptureDrops>, DateTime<Utc>) {
        let counts = self
            .keyframes()
            .map(|k| k.drop_counts())
            .unwrap_or_default();
        let nsfw = self.scheduler().map_or(0, |sc| sc.dropped() as i64);
        let now = Utc::now();
        let mut w = self
            .capture_drops_window
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if now - w.0 >= ChronoDuration::hours(24) {
            *w = (now, counts, nsfw);
        }
        let delta = KeyframeDropCounts {
            unchecked: counts.unchecked.saturating_sub(w.1.unchecked),
            ocr_timeouts: counts.ocr_timeouts.saturating_sub(w.1.ocr_timeouts),
            worker_busy: counts.worker_busy.saturating_sub(w.1.worker_busy),
            superseded: counts.superseded.saturating_sub(w.1.superseded),
            held_total: counts.held_total.saturating_sub(w.1.held_total),
            hold_recovered: counts.hold_recovered.saturating_sub(w.1.hold_recovered),
        };
        let delta_nsfw = nsfw.saturating_sub(w.2);
        (capture_drops_of(delta, delta_nsfw, w.0), w.0)
    }

    pub fn replay_text_behind_secs(&self) -> i64 {
        self.capture()
            .map_or(0, |c| c.replay_text_behind_secs())
    }

    pub(super) fn warnings_with(&self, replay_text: Option<&ReplayTextStatus>) -> Option<Vec<String>> {
        let mut list = Vec::new();
        if self.open_audio_sources().iter().any(|s| s.dropping()) {
            list.push("audio-dropping".to_string());
        }
        if self.core.settings().load_error().is_some() {
            list.push("settings-unreadable".to_string());
        }
        if !VcRuntime::present() {
            list.push("vc-runtime-missing".to_string());
        }
        if self.supervisor.integrity_failed() {
            list.push("files-damaged".to_string());
        }
        if br_core::install_integrity::dev_mode_bypassed() {
            list.push("files-damaged-dev-mode".to_string());
        }
        if self.release_key_revoked() {
            list.push("release-key-revoked".to_string());
        }
        if !self.supervisor.is_held()
            && let Some(rt) = replay_text
        {
            list.push(CaptureService::replay_text_warning_code(rt.reason).to_string());
        }
        let capture_running =
            self.capture_started.load(Ordering::Acquire) && self.pause.current().0.is_none() && self.settings().capture.enabled;
        if capture_running {
            if let Some(code) = self.capture().and_then(|c| c.wgc_blocked_warning()) {
                list.push(code.to_string());
            } else if self.capture().is_some_and(|c| c.capture_stalled()) {
                list.push(
                    self.capture()
                        .map_or("capture-stalled", |c| c.current_stall_code())
                        .to_string(),
                );
            } else if self.capture().is_some_and(|c| c.some_outputs_stalled()) {
                list.push("capture-output-stalled".to_string());
            }
        }
        let s = self.settings();
        if s.ocr.enabled {
            let no_language = self.no_windows_language(&s);
            if self.keyframes().is_some_and(|k| ocr_missing_warning(k.ocr_not_installed() || no_language, &s)) {
                list.push(ocr_missing_code(no_language, s.privacy.require_text_recognition).to_string());
            } else if self.keyframes().is_some_and(|k| k.ocr_failing()) {
                list.push(ocr_failure_warning_code(&s).to_string());
            }
            if (s.privacy.redact_names || s.privacy.redact_addresses) && self.keyframes().is_some_and(|k| k.entities_missing()) {
                list.push("ner-unavailable".to_string());
            }
        } else if ocr_off_warning(&s) {
            list.push("ocr-off".to_string());
        }
        let scheduler = self.scheduler();
        if scheduler.as_ref().is_some_and(|sc| sc.search_model_unfit()) {
            list.push(br_contracts::SEARCH_MODEL_UNFIT.to_string());
        }
        match scheduler.map(|sc| sc.last_decision()).as_deref() {
            Some("model-missing") => list.push(br_contracts::SEARCH_MODEL_MISSING.to_string()),
            Some(br_contracts::FILTER_MODEL_MISSING) => list.push(br_contracts::FILTER_MODEL_MISSING.to_string()),
            _ => {}
        }
        if self.core.keys().tpm_key_at_risk() {
            list.push("tpm-key-at-risk".to_string());
        }
        if self.core.keys().dpapi_fallback_notice() {
            list.push("key-protection-dpapi".to_string());
        }
        if self.settings().ui.bypass_notice && self.core.settings().bypass().active().is_empty() {
            list.push(br_core::ipc::command_processor::BYPASS_REPLACED.to_string());
        }
        if self.settings().security.os_integrity && self.os_integrity.critical_open() {
            list.push("os-integrity".to_string());
        }
        if let Some((tampered, ref keys)) = *self
            .privacy_guard_notice
            .lock()
            .unwrap_or_else(|e| e.into_inner())
        {
            if tampered && keys.is_empty() {
                list.push("privacy-tampered".to_string());
            } else if tampered {
                list.push(format!("privacy-tampered:{}", keys.join(", ")));
            } else if !keys.is_empty() {
                list.push(format!("privacy-restored:{}", keys.join(", ")));
            }
        }
        if list.is_empty() { None } else { Some(list) }
    }

    pub(super) fn store_stats(&self) -> StoreStats {
        let now = tick_count64();
        {
            let cache = self.stats_cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((ref st, at)) = *cache
                && now.saturating_sub(at) < 5000
            {
                return st.clone();
            }
        }
        let st = self
            .store()
            .and_then(|s| s.stats().ok())
            .unwrap_or_default();
        *self.stats_cache.lock().unwrap_or_else(|e| e.into_inner()) = Some((st.clone(), now));
        st
    }

    pub(super) fn index_queue(&self, stats: &StoreStats) -> Option<br_contracts::IndexQueueStatus> {
        let rate = self.scheduler().and_then(|s| s.jobs_per_min());
        let was = self.index_queue_long.load(Ordering::Acquire);
        let (status, long) = crate::scheduling::index_queue_status(
            i64::from(stats.pending_embeddings),
            stats.pending_new,
            rate,
            was,
        );
        self.index_queue_long.store(long, Ordering::Release);
        status
    }
}
