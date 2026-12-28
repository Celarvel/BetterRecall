// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Updates of the app: automatic checks, urgent updates, notices.

use super::*;

const PRESENT_WITHIN_MS: i64 = 60_000;
const PROOF_TICKS: u32 = 5 * 60;
const PUT_BACK_TICKS: u32 = 60;

enum AfterPutBack {
    Recording,
    Off,
    NewerHistory,
    Broken,
}

fn put_back_text(version: &str, running: &str, now: &AfterPutBack) -> String {
    match now {
        AfterPutBack::Recording => format!("BetterRecall {version} did not start, so {running} was put back. It is recording again."),
        AfterPutBack::Off => format!("BetterRecall {version} did not start, so {running} was put back. Recording is off or paused, as before."),
        AfterPutBack::NewerHistory => format!(
            "BetterRecall {version} did not start, so {running} was put back. The new version had already changed the history, so nothing is recorded. Install a newer version."
        ),
        AfterPutBack::Broken => {
            format!("BetterRecall {version} did not start, so {running} was put back, but it saves no new screens. Click to see why.")
        }
    }
}

impl AgentHost {
    pub fn is_busy_for_auto_update(&self) -> bool {
        self.models_downloading.load(Ordering::Acquire)
            || self.update_downloading.load(Ordering::Acquire)
            || self.core.is_export_running()
            || crate::util::try_lock_recover(&self.bench_lock, "bench_lock").is_none()
    }

    // PRIVACY: an urgent update interrupts nothing that writes or deletes the user's data: new work is refused first, then it goes on only if none runs. Pause, lock and panic are kept in holds.json over the restart.
    #[doc(hidden)]
    pub fn hold_work_for_update(&self) -> bool {
        self.core.hold_work(true);
        let is_loading = self.models_downloading.load(Ordering::Acquire) || self.update_downloading.load(Ordering::Acquire);
        let is_free = !(is_loading || self.is_user_work_running());
        if is_free {
            self.save_holds();
        } else {
            AgentLog::info("auto-update: the urgent update waits for work that must not be cut off");
            self.core.hold_work(false);
        }
        is_free
    }

    pub(super) fn is_user_work_running(&self) -> bool {
        crate::util::try_lock_recover(&self.save_lock, "save_lock").is_none()
            || self.last_acts.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|a| !a.is_finished())
            || self.core.is_work_running()
    }

    // LOCK: a Setup that still runs after `limit` no longer holds the user's work. From then on work and Setup exclude each other through the fence: Setup gives up while work runs, and no work starts once Setup closes BetterRecall.
    #[doc(hidden)]
    pub fn late_setup_tick(&self, limit: Duration) {
        let fence = self.updater.fence();
        if self.updater.is_setup_late(limit) {
            if self.core.is_work_held() && !self.is_update_step.load(Ordering::Acquire) && !fence.is_setup_closing() {
                AgentLog::warn("auto-update: Setup takes too long; saving, export, backup and delete work again");
                let gate = fence.clone();
                self.core.set_work_gate(Some(Arc::new(move || gate.enter().map(|u| Box::new(u) as _))));
                self.core.hold_work(false);
            }
            if self.core.has_work_gate() && self.is_user_work_running() {
                drop(fence.enter());
            }
        } else if self.core.has_work_gate() && !self.updater.is_applying() {
            self.core.set_work_gate(None);
        }
        fence.leave_if(|| !self.is_user_work_running());
    }

    #[doc(hidden)]
    pub fn urgent_tick(&self) {
        self.updater.settle_install(Utc::now());
        self.late_setup_tick(LATE_SETUP);
        if !self.core.is_work_held() || self.updater.is_applying() || self.is_update_step.load(Ordering::Acquire) {
            self.held_ticks.store(0, Ordering::Release);
        } else if self.held_ticks.fetch_add(1, Ordering::AcqRel) > 0 {
            self.core.hold_work(false);
        }
        let idle_ms = crate::native::idle_milliseconds();
        let is_present = idle_ms < PRESENT_WITHIN_MS && !self.session_locked.load(Ordering::Acquire);
        self.prove_update_tick(is_present, PROOF_TICKS);
        self.update_told_tick_with(&Self::fullscreen_now, &|title, body| {
            self.say_balloon(title, body, balloon_click_page_for(Notification::UpdateFailed))
        });
    }

    #[doc(hidden)]
    pub fn update_told_tick_with(&self, fullscreen: &dyn Fn() -> bool, show: &dyn Fn(&str, &str) -> bool) {
        if let Some(f) = self.updater.urgent_failure_to_tell()
            && self.told(Notification::UpdateFailed, fullscreen, &|| {
                show("Urgent update not installed", &urgent_failed_text(&f.version))
            })
        {
            self.updater.note_urgent_failure_told();
        }
        let Some(r) = self.updater.result_to_tell() else {
            return;
        };
        let info = &r.info;
        let is_installed = info.version == info.running;
        if r.is_put_back {
            if let Some(now) = self.after_put_back(PUT_BACK_TICKS)
                && self.told(Notification::UpdateFailed, fullscreen, &|| {
                    show("Update failed", &put_back_text(&info.version, &info.running, &now))
                })
            {
                self.updater.note_result_told();
            }
        } else if info.successful {
            let urgent = self.updater.urgent_install_to_tell();
            let told = self.told(Notification::UpdateInstalled, fullscreen, &|| match &urgent {
                Some(d) => show("Urgent update installed", &urgent_done_text(d)),
                None => show("Update installed", &update_done_text(&info.version, info.recording)),
            });
            if told {
                self.updater.note_result_told();
                if urgent.is_some() {
                    self.updater.note_urgent_install(None);
                }
            }
        } else if (r.urgent && !is_installed)
            || self.told(Notification::UpdateFailed, fullscreen, &|| {
                if is_installed {
                    show("BetterRecall is not recording", &update_not_recording_text(&info.version))
                } else {
                    show("Update failed", &update_failed_text(&info.version, &info.running))
                }
            })
        {
            self.updater.note_result_told();
        }
    }

    #[doc(hidden)]
    pub fn prove_update_tick(&self, is_present: bool, limit: u32) {
        if !self.updater.waits_for_proof() {
            return;
        }
        let s = self.settings();
        if self.is_capture_stored.load(Ordering::Acquire) {
            self.updater.note_works(true, Utc::now());
        } else if !s.capture.consented || !s.capture.enabled || self.pause.paused_by_request() {
            self.updater.note_works(false, Utc::now());
        } else if is_present
            && let Some(reason) = self.capture_problem(&s)
            && self.broken_ticks.fetch_add(1, Ordering::AcqRel) + 1 == limit
        {
            self.updater.note_not_recording(reason, Utc::now());
        }
    }

    fn after_put_back(&self, limit: u32) -> Option<AfterPutBack> {
        let s = self.settings();
        if self.pause.has(PAUSE_HISTORY_NEWER) {
            Some(AfterPutBack::NewerHistory)
        } else if self.is_capture_stored.load(Ordering::Acquire) {
            Some(AfterPutBack::Recording)
        } else if !s.capture.consented || !s.capture.enabled || self.pause.paused_by_request() {
            Some(AfterPutBack::Off)
        } else {
            let is_broken = self.capture_problem(&s).is_some() && self.broken_ticks.fetch_add(1, Ordering::AcqRel) + 1 >= limit;
            is_broken.then_some(AfterPutBack::Broken)
        }
    }

    fn capture_problem(&self, s: &Settings) -> Option<&'static str> {
        if self.pause.has("keylost") || self.pause.has("storeerror") || self.pause.has(PAUSE_HISTORY_NEWER) {
            return Some("The history could not be opened.");
        }
        if self.pause.current().0.is_some() {
            return None;
        }
        let capture = self.capture();
        if !self.capture_started.load(Ordering::Acquire)
            || capture.is_none_or(|c| c.capture_stalled() || c.wgc_blocked_warning().is_some())
        {
            return Some("The screen could not be captured.");
        }
        let no_ocr = ocr_failure_drops_keyframes(s) && self.keyframes().is_some_and(|k| k.ocr_failing() || k.ocr_not_installed());
        no_ocr.then_some("Text recognition does not work.")
    }

    // LOCK: new work stays refused from `may_cut_in` until the step has ended, whatever the status tick sees; then only a started Setup keeps the hold.
    #[doc(hidden)]
    pub fn run_update_step(&self, step: impl FnOnce() -> AutoStepOutcome) -> AutoStepOutcome {
        struct Hold<'a>(&'a AgentHost, Option<AutoStepOutcome>);
        impl Drop for Hold<'_> {
            fn drop(&mut self) {
                if self.1 != Some(AutoStepOutcome::Applied) {
                    self.0.core.hold_work(false);
                }
                self.0.is_update_step.store(false, Ordering::Release);
            }
        }
        self.is_update_step.store(true, Ordering::Release);
        let mut hold = Hold(self, None);
        let out = step();
        hold.1 = Some(out);
        out
    }

    pub(super) fn tell_urgent_update(&self, version: &str, reason: &str) -> bool {
        self.say_balloon(
            "Urgent update",
            &format!("BetterRecall {version} repairs a critical problem and is installed now. BetterRecall restarts. Reason: {reason}"),
            balloon_click_page_for(Notification::UpdateAvailable),
        )
    }

    // PRIVACY: An install restarts the agent, so it waits while the user paused, locked or used panic.
    #[doc(hidden)]
    pub fn idle_and_busy_for_auto_update(&self, idle_ms: i64) -> (i64, bool) {
        let idle_ms = if self.held_by_user() { 0 } else { idle_ms };
        (idle_ms, self.is_busy_for_auto_update())
    }

    #[doc(hidden)]
    pub fn set_capture_for_test(&self, cap: Arc<CaptureService>) {
        *self.capture.lock().unwrap_or_else(|e| e.into_inner()) = Some(cap);
    }

    #[doc(hidden)]
    pub fn sampler_for_test(&self) -> Arc<ReplaySampler> {
        self.sampler.clone()
    }

    pub(super) fn sync_auto_updater(self: &Arc<Self>) {
        let want = self.settings().update.auto && self.updater.can_install();
        let mut slot = self
            .auto_update_thread
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if !want {
            if let Some(mut handle) = slot.take() {
                drop(slot);
                handle.stop();
            }
            return;
        }
        if slot.is_some() {
            return;
        }
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let cts = CancelSource::new();
        let ct = cts.token();
        let stop_bg = stop.clone();
        let weak = Arc::downgrade(self);
        let thread = thread::Builder::new()
            .name("BetterRecall.AutoUpdate".to_string())
            .spawn(move || {
                let mut wait = AUTO_INITIAL_DELAY;
                loop {
                    let (lock, cv) = &*stop_bg;
                    let g = lock.lock().unwrap_or_else(|e| e.into_inner());
                    if *g || ct.is_cancelled() {
                        return;
                    }
                    let (g2, _) = cv.wait_timeout(g, wait).unwrap_or_else(|e| e.into_inner());
                    if *g2 || ct.is_cancelled() {
                        return;
                    }
                    drop(g2);
                    let Some(h) = weak.upgrade() else { return };
                    let auto_on = h.settings().update.auto;
                    if !auto_on {
                        return;
                    }
                    if !h.is_first_run_done() {
                        wait = AUTO_WAKE_INTERVAL;
                        continue;
                    }
                    let was_revoked = h.release_key_revoked();
                    let step = AutoStep {
                        idle_and_busy: &|| h.idle_and_busy_for_auto_update(crate::native::idle_milliseconds()),
                        on_metered_download: &|version, bytes| h.notify_security_update(version, bytes),
                        on_new_models: &|version, app, models| h.notify_model_update(version, app, models),
                        may_cut_in: &|| h.hold_work_for_update(),
                        tell_urgent: &|version, reason| h.tell_urgent_update(version, reason),
                    };
                    let out = h.run_update_step(|| h.updater.auto_step_as(Utc::now(), auto_on, &step, &ct));
                    if h.release_key_revoked() != was_revoked {
                        h.raise_status(true);
                    }
                    wait = if out == AutoStepOutcome::WaitsForWork { URGENT_WAKE_INTERVAL } else { AUTO_WAKE_INTERVAL };
                }
            })
            .ok();
        if let Some(t) = thread {
            *slot = Some(AutoUpdateHandle {
                stop,
                cts,
                thread: Some(t),
            });
        }
    }

    #[doc(hidden)]
    pub fn notify_security_update(&self, version: &str, bytes: u64) {
        *self.security_notice.lock().unwrap_or_else(|e| e.into_inner()) = Some((version.to_string(), bytes));
        self.flush_security_notice();
    }

    pub(super) fn notify_model_update(&self, version: &str, app: u64, models: u64) -> bool {
        let page = balloon_click_page_for(Notification::ModelUpdate);
        self.notify_model_update_with(version, app, models, &Self::fullscreen_now, &|title, body| {
            self.say_balloon(title, body, page)
        })
    }

    #[doc(hidden)]
    pub fn notify_model_update_with(
        &self,
        version: &str,
        app: u64,
        models: u64,
        fullscreen: &dyn Fn() -> bool,
        show: &dyn Fn(&str, &str) -> bool,
    ) -> bool {
        self.told(Notification::ModelUpdate, fullscreen, &|| {
            show("New AI models", &model_update_text(version, app, models))
        })
    }

    pub(super) fn flush_security_notice(&self) {
        let page = balloon_click_page_for(Notification::SecurityUpdate);
        self.flush_security_notice_with(&Self::fullscreen_now, &|title, body| self.say_balloon(title, body, page));
    }

    #[doc(hidden)]
    pub fn flush_security_notice_with(&self, fullscreen: &dyn Fn() -> bool, show: &dyn Fn(&str, &str) -> bool) {
        let mut slot = self.security_notice.lock().unwrap_or_else(|e| e.into_inner());
        let Some((version, bytes)) = slot.as_ref() else {
            return;
        };
        let Some(done) = self.updater.is_downloaded(version) else {
            return;
        };
        let told = self.told(Notification::SecurityUpdate, fullscreen, &|| {
            show("Security update", &security_update_text(version, *bytes, done))
        });
        if told {
            self.updater.metered_notice_told(version);
            *slot = None;
        }
    }

    pub(super) fn stop_auto_updater(&self) {
        let handle = self
            .auto_update_thread
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(mut h) = handle {
            h.stop();
        }
    }

    #[doc(hidden)]
    pub fn set_auto_updater_handle_for_test(&self, cts: CancelSource, thread: JoinHandle<()>) {
        let mut slot = self
            .auto_update_thread
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *slot = Some(AutoUpdateHandle {
            stop: Arc::new((Mutex::new(false), Condvar::new())),
            cts,
            thread: Some(thread),
        });
    }

    #[doc(hidden)]
    pub fn stop_auto_updater_for_test(&self) {
        self.stop_auto_updater();
    }
}
