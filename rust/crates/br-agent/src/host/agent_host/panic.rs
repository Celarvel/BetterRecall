// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Hotkeys, panic, and the deletes that are still owed.

use super::*;

fn locked_tip(lang: Lang, next: &str) -> String {
    format!("BetterRecall: {}", lang.say(next))
}

fn press_again_text(again: &str, seconds: u64, minutes: i64) -> String {
    format!("{again} again within {seconds} seconds to delete the last {minutes} min.")
}

impl AgentHost {
    #[doc(hidden)]
    pub fn on_hotkey_for_test(self: &Arc<Self>, name: &str) {
        self.on_hotkey(name);
    }

    // PRIVACY: while the agent stops, the state is set and written first, because the rest may wait for parts that are ending.
    pub(super) fn hold_now(&self, name: &str) {
        match name {
            "panic" => self.set_panic(),
            "lock" => self.gate.lock_by_user(),
            _ => return,
        }
        self.save_holds();
    }

    pub(super) fn on_hotkey(self: &Arc<Self>, name: &str) {
        AgentLog::info(&format!("hotkey {name}"));
        if self.quitting() {
            match name {
                "panic" => {}
                "lock" => return self.hold_now(name),
                "pause" if self.pause.paused_by_request() => return self.set_pause_while_quitting(false, None),
                "pause" => return self.set_pause_while_quitting(true, None),
                _ => return,
            }
        }
        match name {
            "search" => {
                let w = self.worker.clone();
                let _ = thread::Builder::new()
                    .name("BetterRecall.Prewarm".to_string())
                    .spawn(move || {
                        let _ = w.prewarm(&CancelToken::none());
                    });
                UiLauncher::show_launcher(&self.opt.install_dir, &self.opt.home);
            }
            "pause" => {
                if self.pause.paused_by_request() {
                    self.resume("user");
                } else {
                    self.pause(None, "user");
                }
            }
            "replay" => self.save_replay_from_hotkey(),
            "panic" => self.panic_off_loop(format!("Press {}", self.settings().hotkeys.panic), false),
            "timeline" => {
                UiLauncher::start(&self.opt.install_dir, &["--page", "timeline"]);
            }
            "home" => {
                UiLauncher::start(&self.opt.install_dir, &["--page", "home"]);
            }
            "lock" => self.lock(),
            _ => {}
        }
    }

    pub(super) fn save_replay_from_hotkey(self: &Arc<Self>) {
        let s = self.settings();
        if !s.replay.enabled {
            AgentLog::warn("replay hotkey: Instant replay is off.");
            let (text, page) = replay_off_note(&s.inference.edition);
            self.notify(Notification::ReplayFailed, "Replay not saved", text, Some(page));
            return;
        }
        let me = self.clone();
        let _ = thread::Builder::new()
            .name("BetterRecall.SaveReplay".to_string())
            .spawn(move || {
                if let Err(e) = me.save_replay(&CancelToken::none()) {
                    AgentLog::warn_err("replay save", &e.to_string());
                    me.notify(Notification::ReplayFailed, "Replay not saved", replay_failed_note(&e), None);
                }
            });
    }

    pub(super) fn panic_off_loop(self: &Arc<Self>, again: String, tray: bool) {
        if self.quitting() {
            self.hold_now("panic");
        }
        let act = self.panic_press(again, tray);
        self.run_act(act);
    }

    pub(super) fn run_act(&self, act: impl FnOnce() + Send + 'static) {
        if let Ok(t) = thread::Builder::new().name("BetterRecall.Panic".to_string()).spawn(act) {
            let mut acts = self.last_acts.lock().unwrap_or_else(|e| e.into_inner());
            acts.retain(|a| !a.is_finished());
            acts.push(t);
        }
    }

    pub(super) fn set_pause_while_quitting(&self, on: bool, minutes: Option<i64>) {
        if on {
            self.pause.set("user", minutes.map(|m| Utc::now() + ChronoDuration::minutes(m)));
        } else {
            Self::clear_for_resume(&self.pause, "user");
        }
        self.save_holds();
    }

    // PRIVACY: hotkey, tray and Danger zone share these presses: the first locks at once, only a second one within the window deletes.
    pub(super) fn panic_press(self: &Arc<Self>, again: String, tray: bool) -> impl FnOnce() + Send + 'static {
        let minutes = self.settings().privacy.panic_purge_minutes.max(0);
        let now = Instant::now();
        let (action, window) = {
            let mut p = self.panic_presses.lock().unwrap_or_else(|e| e.into_inner());
            let action = if tray { p.press_in_tray(now, minutes) } else { p.press(now, minutes) };
            (action, p.window())
        };
        AgentLog::info(&format!("panic press: {action:?}"));
        let me = self.clone();
        move || match action {
            PressAction::Ignore => me.panic_lock(),
            PressAction::LockOnly => {
                me.panic_lock();
                me.panic_notify("BetterRecall is locked and capture is paused. Your history is kept.");
            }
            PressAction::LockAndArm => {
                me.panic_lock();
                let next = press_again_text(&again, window.as_secs(), i64::from(minutes));
                me.panic_notify(&format!("BetterRecall is locked. Your history is kept. {next}"));
                me.panic_tip(&locked_tip(me.lang(), &next));
                me.panic_arm_timeout(now, window);
            }
            PressAction::Purge => {
                me.panic_lock();
                let (purged, text) = me.panic_purge(minutes, "Locked");
                me.panic_presses
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .purge_done();
                AgentLog::info(&format!("panic purge: {purged} rows"));
                me.panic_notify(&text);
                me.raise_status(true);
                me.panic_tip_restore();
            }
        }
    }

    // PRIVACY: a panic after an unlock is a first press again: it locks and deletes nothing.
    pub(super) fn end_panic(&self, locks: u64) {
        self.pause.clear("panic");
        if self.panic_lock_no.load(Ordering::SeqCst) > locks {
            self.pause.set("panic", None);
            return;
        }
        self.panic_presses.lock().unwrap_or_else(|e| e.into_inner()).disarm();
    }

    // PRIVACY: the lock comes before the pause, so an unlock that ends now either fails or sees this panic and leaves its pause.
    pub(super) fn set_panic(&self) {
        self.panic_lock_no.store(self.gate.lock_numbered(), Ordering::SeqCst);
        self.pause.set("panic", None);
    }

    #[doc(hidden)]
    pub fn panic_armed_for_test(&self) -> bool {
        self.panic_armed()
    }

    pub(super) fn panic_armed(&self) -> bool {
        let p = self.panic_presses.lock().unwrap_or_else(|e| e.into_inner());
        p.armed_at().is_some_and(|at| at.elapsed() <= p.window())
    }

    pub(super) fn tray_panic_text(&self) -> String {
        let minutes = self.settings().privacy.panic_purge_minutes;
        if minutes > 0 && self.panic_armed() {
            format!("Panic: delete the last {minutes} min")
        } else {
            PANIC_TEXT.to_string()
        }
    }

    pub(super) fn panic_arm_timeout(self: &Arc<Self>, armed: Instant, window: Duration) {
        let me = self.clone();
        let _ = thread::Builder::new()
            .name("BetterRecall.PanicWindow".to_string())
            .spawn(move || {
                thread::sleep(window);
                let expired = me
                    .panic_presses
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .expire(armed);
                if expired {
                    me.panic_notify("Locked, nothing deleted.");
                    me.panic_tip_restore();
                }
            });
    }

    pub(super) fn panic_notify(&self, text: &str) {
        let text = if self.core.settings().bypass_end_unsaved() {
            format!("{text} Bypass permissions are off, but this could not be saved yet and may not last after a restart.")
        } else {
            text.to_string()
        };
        self.notify(Notification::Panic, "BetterRecall", &text, None);
    }

    pub(super) fn panic_tip(&self, tip: &str) {
        if let Some(win) = self
            .window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            let tip = tip.to_string();
            let win_cb = win.clone();
            win.invoke(move || win_cb.update_tip(&tip));
        }
    }

    pub(super) fn panic_tip_restore(&self) {
        self.panic_tip(&format!("BetterRecall: {}", self.lang().say(&self.status_line())));
    }

    // PRIVACY: Pause capture, wipe in-RAM rings/samples/thumbs/scheduler/audio, lock the read gate, and ask for every permission again on panic.
    pub(super) fn panic_lock(&self) {
        let sw = Instant::now();
        self.core.settings().bypass().end_all();
        if let Some(g) = self.gate_rt() {
            g.cancel_shots();
        }
        self.set_panic();
        if let Some(c) = self.capture() {
            c.panic();
        }
        self.sampler.clear();
        self.replays().discard_saves_in_flight();
        if let Some(sc) = self.scheduler() {
            sc.clear();
        }
        self.thumbs.clear_cache();
        self.clear_audio();
        self.gate_lock_now();
        self.save_holds();
        if let Err(err) = self.core.settings().end_bypass(&BypassFeature::ALL, self.store().as_deref()) {
            AgentLog::warn(&format!("panic: bypass is off, not saved yet: {err}"));
        }
        let listeners: Vec<PanicListener> = self
            .panic_listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(_, cb)| cb.clone())
            .collect();
        for cb in listeners {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cb())).is_err() {
                AgentLog::warn("panic listener panicked");
            }
        }
        AgentLog::info(&format!("panic lock in {} ms", sw.elapsed().as_millis()));
        self.raise_status(true);
    }

    pub(super) fn panic_purge(&self, minutes: i32, done: &str) -> (usize, String) {
        if minutes <= 0 {
            return (0, format!("{done}."));
        }
        if let Some(g) = self.gate_rt() {
            g.cancel_shots();
        }
        let scope = PurgeScope::last(ChronoDuration::minutes(minutes as i64));
        let (Some(from), Some(to)) = (scope.from, scope.to) else {
            return (0, format!("{done}."));
        };
        let range = (from.timestamp_millis(), to.timestamp_millis());
        let owed = || self.owed_purges.lock().unwrap_or_else(|e| e.into_inner());
        // PRIVACY: the process can end before a long delete is through, so it is owed first; deleting the same minutes again does no harm.
        owed().push(range);
        self.save_holds();
        let res = match self.store() {
            Some(st) => st.purge(&scope),
            None => Err(StoreError::NotOpen),
        };
        if res.is_ok() {
            owed().retain(|r| *r != range);
            self.save_holds();
        }
        if let Err(ref e) = res {
            AgentLog::warn_err("panic purge failed, tried again until it works", &e.to_string());
            // PRIVACY: a purge that failed or found the store closed tells nobody, so the rule variables in memory go now; the retry clears the saved ones.
            if let Some(g) = self.gate_rt() {
                g.on_purged(&PurgeNotice {
                    reason: "purge".to_string(),
                    ids: Vec::new(),
                    from: scope.from,
                    to: scope.to,
                    newest: None,
                    scope: None,
                });
            }
            if matches!(e, StoreError::ImagesLeft { .. }) {
                self.note_owed_images(range);
            }
            self.save_holds();
        }
        let kept = self
            .replays()
            .list()
            .iter()
            .filter(|c| c.overlaps(from, to))
            .count();
        let unreadable = matches!(res, Err(StoreError::ImagesLeft { unreadable: true, .. }));
        let only_unreadable = matches!(res, Err(StoreError::ImagesLeft { images: 0, unreadable: true, .. }));
        let mut text = Self::panic_result_text(done, minutes, res.is_ok() || only_unreadable, kept);
        if unreadable {
            text.push(' ');
            text.push_str(br_core::CommandProcessor::IMAGES_UNREADABLE);
        }
        let rows = match res {
            Ok(n) | Err(StoreError::ImagesLeft { rows: n, .. }) => n,
            Err(_) => 0,
        };
        (rows, text)
    }

    pub fn panic_result_text(done: &str, minutes: i32, deleted: bool, kept_replays: usize) -> String {
        let mut text = if deleted {
            format!("{done}, last {minutes} min deleted.")
        } else {
            format!("{done}, but the last {minutes} min are not deleted yet. BetterRecall deletes them as soon as it can.")
        };
        match kept_replays {
            0 => {}
            1 => text.push_str(" 1 saved replay from that time was kept."),
            n => text.push_str(&format!(" {n} saved replays from that time were kept.")),
        }
        text
    }

    pub(super) fn note_owed_images(&self, range: (i64, i64)) {
        let mut g = self.owed_images.lock().unwrap_or_else(|e| e.into_inner());
        let e = g.entry(range).or_insert((0, i64::MIN));
        e.0 += 1;
        if e.0 > 2 {
            e.1 = tick_count64() + (30_000i64 << (e.0 - 2).min(6)).min(1_800_000);
        }
    }

    pub(super) fn tell_months_set_aside(&self) {
        for month in self.store().map(|st| st.take_months_set_aside()).unwrap_or_default() {
            self.notify_privacy("Some images cannot be shown", &Self::month_set_aside_text(&month));
        }
        for (month, images) in self.store().map(|st| st.take_images_lost()).unwrap_or_default() {
            self.notify_privacy("Some images cannot be shown", &Self::images_lost_text(&month, images));
        }
    }

    pub fn images_lost_text(month: &str, images: usize) -> String {
        format!("Images from {month} that are damaged and cannot be recovered: {images}. You can still search the text of these captures.")
    }

    pub fn month_set_aside_text(month: &str) -> String {
        format!("The image file of {month} is damaged or cannot be read. Captures up to now from that month have no image any more, but you can still search their text. New captures are not affected.")
    }

    // PRIVACY: A panic delete that failed or found the store closed stays owed, also across a restart, until it went through.
    pub fn retry_owed_purges(&self) {
        let owed = self.owed_purges.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let (false, Some(st)) = (owed.is_empty(), self.store()) else {
            return;
        };
        let mut done = Vec::new();
        for (from, to) in owed {
            let (Some(f), Some(t)) = (
                DateTime::from_timestamp_millis(from),
                DateTime::from_timestamp_millis(to),
            ) else {
                done.push((from, to));
                continue;
            };
            // PRIVACY: the minutes count as deleted only when the images a purge could not remove are gone too; once the rows are gone only the images are tried again.
            let waits = self
                .owed_images
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&(from, to))
                .map(|w| w.1);
            let rows = match waits {
                Some(due) if tick_count64() < due => continue,
                Some(_) => Ok(0),
                None => match st.purge(&PurgeScope::range(f, t)) {
                    Err(StoreError::ImagesLeft { rows, .. }) => Ok(rows),
                    r => r,
                },
            };
            let res = rows.and_then(|n| {
                st.delete_images_left_in(f, t)
                    .map(|_| n)
                    .inspect_err(|_| self.note_owed_images((from, to)))
            });
            match res {
                Ok(n) => {
                    AgentLog::info(&format!("panic purge caught up: {n} rows"));
                    done.push((from, to));
                }
                Err(e) => AgentLog::debug(&format!("panic purge still failing: {e}")),
            }
        }
        if done.is_empty() {
            return;
        }
        self.owed_purges
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|r| !done.contains(r));
        self.owed_images
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|r, _| !done.contains(r));
        self.save_holds();
        self.panic_notify("The minutes before the panic key was used are deleted now.");
        self.raise_status(true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tip_after_the_first_panic_press_fits_s26_g8() {
        let _why = br_testwhy::why!("sweep 26 G8: the tip of the tray icon after the first Panic press was the long notification text, and Windows cuts a tip at 127 characters, so the part about the second press was lost; the tip has only that part");
        for (code, _) in br_contracts::languages::LANGUAGES {
            for again in ["Choose Panic", "Press Ctrl+Alt+Shift+Win+PageDown"] {
                let next = press_again_text(again, 10, 1440);
                let tip = locked_tip(Lang::of(code), &next);
                let units = tip.encode_utf16().count();
                assert!(units <= 127, "{code}: {units}: {tip}");
                assert!(tip.contains("10") && tip.contains("1440"), "{code}: {tip}");
                assert_eq!(*code == "en", tip.ends_with(&next), "{code}: {tip}");
            }
        }
    }
}
