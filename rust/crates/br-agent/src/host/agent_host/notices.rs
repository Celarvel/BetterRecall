// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Balloons and alerts of the agent.

use super::*;

impl AgentHost {
    pub(super) fn check_ocr_drop_balloon(&self) {
        let s = self.settings();
        let paused = self.pause.current().0.is_some();
        let no_language = self.no_windows_language(&s);
        let missing = s.privacy.require_text_recognition
            && (no_language || self.keyframes().is_some_and(|k| k.ocr_not_installed()));
        let currently_failing = !paused
            && s.ocr.enabled
            && ocr_failure_drops_keyframes(&s)
            && !(missing && !no_language && self.models_downloading.load(Ordering::Acquire))
            && (missing || self.keyframes().is_some_and(|k| k.ocr_failing()));
        let show = self.can_notify() && {
            let mut st = self
                .ocr_drop_balloon
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let d = ocr_drop_balloon_step(Instant::now(), st.1, currently_failing, st.0);
            *st = (d.next_was_failing, d.next_last_shown);
            d.show
        };
        if show
            && self.notify(
                Notification::OcrDropped,
                "BetterRecall is not saving new screens",
                if no_language {
                    "Windows has no language with text recognition installed, so new screens are dropped to protect your privacy. Open BetterRecall to see how to fix it."
                } else if missing {
                    "Text recognition is not installed, so new screens are dropped to protect your privacy. Open BetterRecall to download it."
                } else {
                    "Text recognition keeps failing, so new screens are dropped to protect your privacy. Open BetterRecall to retry."
                },
                None,
            )
        {
            AgentLog::info("ocr-failing-dropping tray balloon shown");
        }
        self.check_capture_stall_balloon();
        self.check_fallbacks();
        self.flush_held_notifications();
        self.flush_gate_stays_on(&Self::fullscreen_now, &|title, body| {
            self.say_balloon(title, body, balloon_click_page_for(Notification::RecallGate))
        });
        self.flush_security_notice();
    }

    pub(super) fn flush_gate_stays_on(&self, fullscreen: &dyn Fn() -> bool, show: &dyn Fn(&str, &str) -> bool) {
        if !self.gate_stays_on_due.load(Ordering::Acquire) {
            return;
        }
        let s = self.settings();
        let kind = Notification::RecallGate;
        let fullscreen = s.notifications.quiet_fullscreen && s.notifications.is_on(kind) && fullscreen();
        let told = !s.gate.enabled
            || match br_contracts::notifications::decide_for(&s.notifications, kind, fullscreen) {
                NotifyDecision::Muted => true,
                NotifyDecision::Held => false,
                NotifyDecision::Show => show(
                    "Recall Gate stays on",
                    "Recall Gate is now off by default, but it stays on because you have saved rules. Rules can run programs and reach the internet. Turn it off in Settings > Recall Gate.",
                ),
            };
        if told {
            self.gate_stays_on_due.store(false, Ordering::Release);
            let notice = DataPaths::gate_stays_on_notice(&self.opt.home);
            if notice.exists()
                && let Err(e) = std::fs::remove_file(&notice)
            {
                AgentLog::warn_err("Recall Gate notice not removed", &e.to_string());
            }
        }
    }

    pub(super) fn can_notify(&self) -> bool {
        self.window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|w| w.can_notify())
    }

    #[doc(hidden)]
    pub fn check_fallbacks(&self) {
        let enabled = self.settings().capture.enabled;
        if surface_alert_wanted(enabled, &self.pause, self.guard().is_some_and(|g| g.surface_stuck())) {
            super::super::fallbacks::set(
                super::super::fallbacks::SHELL_SURFACE_ID,
                "Alt+Tab, Task View or a taskbar preview stays open, all screens are masked",
                None,
                1,
            );
        } else {
            super::super::fallbacks::clear(super::super::fallbacks::SHELL_SURFACE_ID);
        }
        // PRIVACY: tell the user when a memory-isolation step that protects captured screens did not
        // take effect, and clear the alert when the step recovers or memory isolation is turned off.
        let mem_iso = self.settings().security.memory_isolation;
        let skipped = MemoryIsolation::skipped();
        let dacl_failed = skipped.iter().any(|e| e.starts_with("process-dacl"));
        let wer_failed = skipped.iter().any(|e| e.starts_with("wer-exclusion"));
        let ring_failed = self
            .capture()
            .and_then(|c| c.engine())
            .is_some_and(|e| e.any_ring_lock_failed());
        for (id, label, active) in
            isolation_alert_states(mem_iso, dacl_failed, wer_failed, ring_failed)
        {
            if active {
                super::super::fallbacks::set(id, label, None, 1);
            } else {
                super::super::fallbacks::clear(id);
            }
        }
        self.check_hardware_notice();
        let fb_gen = super::super::fallbacks::generation();
        if self.fallback_gen_seen.swap(fb_gen, Ordering::AcqRel) != fb_gen {
            self.raise_status(true);
        }
        if !self.can_notify() {
            return;
        }
        let due = super::super::fallbacks::due_notifications(Instant::now());
        if due.is_empty() {
            return;
        }
        let ns = self.settings().notifications;
        let due: Vec<_> = due
            .into_iter()
            .filter(|f| ns.is_on(Notification::for_fallback(&f.component)))
            .collect();
        let Some(first) = due.first() else {
            return;
        };
        let kind = Notification::for_fallback(&first.component);
        let (title, body) = if due.len() == 1 {
            let (t, b) = super::super::fallbacks::balloon_text(first);
            (t.to_string(), b)
        } else {
            (
                "BetterRecall needs your attention".to_string(),
                format!("{} BetterRecall alerts need your attention. Open BetterRecall for details.", due.len()),
            )
        };
        let ids: Vec<&str> = due.iter().map(|f| f.id.as_str()).collect();
        let page = match (due.len(), first.id.as_str(), first.fallback.as_str()) {
            (1, super::super::fallbacks::SHORTAGE_ID, "memory") | (1, super::super::fallbacks::HARDWARE_MOVED_ID, _) => "settings:performance",
            (1, super::super::fallbacks::SHORTAGE_ID, _) => "settings:models",
            _ => "home",
        };
        if self.notify(kind, &title, &body, Some(page)) {
            AgentLog::info(&format!("fallback tray balloon shown: {}", ids.join(",")));
        }
    }

    fn check_hardware_notice(&self) {
        let notice = self.settings().ui.hardware_notice;
        if notice.is_empty() {
            super::super::fallbacks::clear(super::super::fallbacks::HARDWARE_MOVED_ID);
            return;
        }
        let told = notice == "told";
        super::super::fallbacks::set_once(super::super::fallbacks::HARDWARE_MOVED_ID, "", told);
        if !told {
            let patch = serde_json::json!({ "ui": { "hardwareNotice": "told" } });
            if let Some(e) = self.core.settings().try_update(&patch) {
                AgentLog::warn_err("hardware notice not saved as shown", &e);
            }
        }
    }

    pub(super) fn check_capture_stall_balloon(&self) {
        let s = self.settings();
        let paused = self.pause.current().0.is_some();
        let stalled_now = Self::capture_state(
            self.capture_started.load(Ordering::Acquire),
            paused,
            s.capture.enabled,
            self.capture().is_some_and(|c| c.capture_stalled()),
        )
        .1;
        let show = self.can_notify() && {
            let mut st = self
                .capture_stall_balloon
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let d = capture_stall_balloon_step(Instant::now(), st.1, st.0, stalled_now);
            *st = (d.next_was_shown, d.next_stalled_since);
            d.show
        };
        if show
            && self.notify(
                Notification::CaptureStalled,
                "Screen capture stopped",
                "Screen capture stopped: Windows gives BetterRecall no images. Open BetterRecall for details.",
                None,
            )
        {
            AgentLog::info("capture-stalled tray balloon shown");
        }
    }

    pub(super) fn fullscreen_now() -> bool {
        is_balloon_quiet_state(SystemProbe::notification())
    }

    pub(super) fn lang(&self) -> Lang {
        Lang::of(&self.settings().ui.language)
    }

    pub(super) fn say_balloon(&self, title: &str, body: &str, click_page: &str) -> bool {
        let lang = self.lang();
        self.show_balloon(&lang.say(title), &lang.say(body), click_page)
    }

    pub(super) fn notify(&self, kind: Notification, title: &str, body: &str, click_page: Option<&str>) -> bool {
        let lang = self.lang();
        self.notify_as_written(kind, &lang.say(title), &lang.say(body), click_page)
    }

    pub(super) fn notify_as_written(&self, kind: Notification, title: &str, body: &str, click_page: Option<&str>) -> bool {
        let ns = self.settings().notifications;
        let fullscreen = ns.quiet_fullscreen && ns.is_on(kind) && Self::fullscreen_now();
        match br_contracts::notifications::decide_for(&ns, kind, fullscreen) {
            NotifyDecision::Muted => {
                AgentLog::info(&format!("notification muted: {}", kind.id()));
                false
            }
            NotifyDecision::Held => {
                let n = self.notify_held.fetch_add(1, Ordering::AcqRel).saturating_add(1);
                AgentLog::info(&format!("notification held while full screen: {} ({n} held)", kind.id()));
                false
            }
            NotifyDecision::Show => {
                let page = click_page.unwrap_or_else(|| balloon_click_page_for(kind));
                self.send_balloon(title, body, page, kind == Notification::Panic)
            }
        }
    }

    pub(super) fn take_balloon_back(&self) {
        let win = self.window.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(win) = win {
            let win2 = win.clone();
            win.invoke(move || win2.take_back_notification());
        }
    }

    pub(super) fn show_balloon(&self, title: &str, body: &str, click_page: &str) -> bool {
        self.send_balloon(title, body, click_page, false)
    }

    fn send_balloon(&self, title: &str, body: &str, click_page: &str, first: bool) -> bool {
        let Some(win) = self
            .window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        else {
            return false;
        };
        if !win.can_notify() {
            return false;
        }
        self.bypass_balloon.store(false, Ordering::Release);
        let (title, body, page) = (title.to_string(), body.to_string(), click_page.to_string());
        let win2 = win.clone();
        win.invoke(move || if first { win2.notify_first(&title, &body, &page) } else { win2.notify_raw(&title, &body, &page) });
        true
    }

    pub(super) fn flush_held_notifications(&self) {
        if self.notify_held.load(Ordering::Acquire) == 0 {
            return;
        }
        let ns = self.settings().notifications;
        if ns.quiet_fullscreen && Self::fullscreen_now() {
            return;
        }
        let held = self.notify_held.swap(0, Ordering::AcqRel);
        if let Some((title, body)) = br_contracts::notifications::held_summary(held) {
            if self.say_balloon(title, &body, "home") {
                AgentLog::info(&format!("held notifications summary: {held}"));
            } else {
                self.notify_held.fetch_add(held, Ordering::AcqRel);
            }
        }
    }
}
