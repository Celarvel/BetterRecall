// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! The Recall Gate inside the agent: screenshots, start, lock.

use super::*;

impl AgentHost {
    pub(super) fn gate_rt(&self) -> Option<Arc<crate::host::gate_host::GateRuntime>> {
        self.gate_rt.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    // PRIVACY: Recall Gate screenshots run the same deny-list, affinity, private-browser, OCR redaction and NSFW checks as MCP live capture, fail closed.
    pub(super) fn take_gate_shot(
        &self,
        req: &crate::host::gate::shots::ShotRequest,
        cancel: &AtomicBool,
    ) -> Result<crate::host::gate::shots::ShotImage, String> {
        use crate::host::gate::shots::{
            ERR_SHOT_CANCELLED, ERR_SHOT_LOCKED, ERR_SHOT_TOO_BIG, ERR_SHOTS_OFF, MAX_SHOT_BYTES,
            ShotFormat, ShotImage, ShotSource, epoch, locked,
        };
        let s = self.settings();
        if !s.gate.screenshots_out {
            return Err(ERR_SHOTS_OFF.to_string());
        }
        let start_epoch = epoch();
        if locked() || !self.is_unlocked() {
            return Err(ERR_SHOT_LOCKED.to_string());
        }
        if cancel.load(Ordering::Acquire) {
            return Err(ERR_SHOT_CANCELLED.to_string());
        }
        let (raw, redact_id, scene) = match req.source {
            ShotSource::Now => {
                if !s.capture.consented || !s.capture.enabled {
                    return Err("Capture is off.".to_string());
                }
                if self.get_status().paused {
                    return Err("Capture is paused.".to_string());
                }
                let (thumb, scene) = if let Some(app) = req.app.as_deref() {
                    crate::host::capture_app::capture_app_max(app, &s.privacy, req.max_px as i32)?
                } else if let Some(mon) = req.monitor {
                    let guard = self.guard();
                    crate::host::capture_app::capture_monitor(
                        mon,
                        &s.privacy,
                        req.max_px as i32,
                        || guard.as_ref().map(|g| g.denied_rects()).unwrap_or_default(),
                    )?
                } else {
                    return Err("screenshot needs app or monitor.".to_string());
                };
                (thumb, "now".to_string(), Some(scene))
            }
            ShotSource::Capture => {
                let id = req.id.as_deref().ok_or("screenshot needs id.")?;
                let st = self.store().ok_or("Store is not open.")?;
                let detail = st
                    .get(id)
                    .map_err(|_| "Could not read that capture.".to_string())?
                    .ok_or("No capture with that id.")?;
                if detail.kind != br_contracts::CaptureKind::Screen {
                    return Err("That capture is not a screenshot.".to_string());
                }
                let info = crate::guardrails::WindowInfo {
                    hwnd: 0,
                    pid: 0,
                    exe_path: detail.app,
                    title: detail.title,
                    class_name: String::new(),
                };
                if crate::guardrails::GuardrailPolicy::match_deny_lists(&info, &s.privacy)
                    != crate::guardrails::GuardReason::None
                {
                    return Err("That app or window is excluded from capture in BetterRecall.".to_string());
                }
                let kf = st
                    .get_keyframe(id)
                    .map_err(|_| "Could not read that screenshot.".to_string())?
                    .ok_or("No stored image for that capture.")?;
                if kf.bytes.is_empty() {
                    return Err("No stored image for that capture.".to_string());
                }
                (kf, id.to_string(), None)
            }
        };
        let redactor = match self.core.describe_redactor() {
            Some(r) => r,
            None => {
                let mut b = raw.bytes;
                b.zeroize();
                return Err("Text recognition is not available, so the screenshot was not sent.".to_string());
            }
        };
        let cs = Arc::new(CancelSource::new());
        let ct = cs.token();
        struct JoinWatch {
            done: Arc<AtomicBool>,
            handle: Option<std::thread::JoinHandle<()>>,
        }
        impl Drop for JoinWatch {
            fn drop(&mut self) {
                self.done.store(true, Ordering::Release);
                if let Some(w) = self.handle.take() {
                    let _ = w.join();
                }
            }
        }
        let watch_done = Arc::new(AtomicBool::new(false));
        let watch_done_bg = watch_done.clone();
        let cs_bg = cs.clone();
        let cancel_ptr = cancel as *const AtomicBool as usize;
        // SAFETY: `_watch` joins the watcher thread on drop (including early return or unwind) before `cancel` can be invalidated.
        let watcher = std::thread::Builder::new()
            .name("BetterRecall.GateShotCancel".to_string())
            .spawn(move || {
                while !watch_done_bg.load(Ordering::Acquire) {
                    // SAFETY: `cancel_ptr` points to the caller's live `AtomicBool` until `JoinWatch::drop` sets `watch_done` and joins this thread.
                    let c = unsafe { &*(cancel_ptr as *const AtomicBool) };
                    if c.load(Ordering::Acquire) || locked() || epoch() != start_epoch {
                        cs_bg.cancel();
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            })
            .ok();
        let _watch = JoinWatch { done: watch_done, handle: watcher };
        let redaction = br_contracts::mcp_prompt::RedactionLevel::of(&self.settings().privacy);
        let image = br_core::OutgoingImage {
            bytes: raw.bytes,
            mime: raw.mime,
            width: raw.width,
            height: raw.height,
            redacted: false,
        };
        let redacted = match &scene {
            Some(scene) => redactor.redact_live(scene, image, &ct),
            None => redactor.redact(&redact_id, image, &ct),
        };
        let mut out = match redacted {
            Ok(img) if img.redacted => img,
            Ok(mut img) => {
                img.bytes.zeroize();
                return Err("Text recognition could not check the screenshot, so it was not sent.".to_string());
            }
            Err(e) => {
                return Err(e.to_string());
            }
        };
        let gate = crate::host::capture_app::nsfw_gate(s.privacy.nsfw_filter, || {
            self.worker
                .nsfw_check(&out.bytes, &out.mime, s.privacy.nsfw_threshold, &ct)
                .map(|r| r.dropped)
                .map_err(|e| e.to_string())
        });
        drop(_watch);
        if let Err(why) = gate {
            out.bytes.zeroize();
            return Err(why.to_string());
        }
        if cancel.load(Ordering::Acquire) || locked() || epoch() != start_epoch {
            out.bytes.zeroize();
            return Err(ERR_SHOT_CANCELLED.to_string());
        }
        let target_fmt = match req.format {
            ShotFormat::Png => "png",
            ShotFormat::Jpg => "jpeg",
        };
        let encoded = ImageCodec::scale_and_encode(
            &out.bytes,
            &out.mime,
            target_fmt,
            req.max_px as i32,
            85,
        );
        out.bytes.zeroize();
        let (mut bytes, _mime, w, h) = encoded?;
        if bytes.len() > MAX_SHOT_BYTES {
            bytes.zeroize();
            return Err(ERR_SHOT_TOO_BIG.to_string());
        }
        if cancel.load(Ordering::Acquire) || locked() || epoch() != start_epoch {
            bytes.zeroize();
            return Err(ERR_SHOT_CANCELLED.to_string());
        }
        let mut img = ShotImage::new(bytes, req.format, w, h);
        img.redaction = redaction;
        if img.epoch != start_epoch {
            return Err(ERR_SHOT_CANCELLED.to_string());
        }
        Ok(img)
    }

    pub(super) fn confirm_gate_shot(
        &self,
        rule: &str,
        dest: &crate::host::gate::shots::ShotDest,
        img: &crate::host::gate::shots::ShotImage,
        cancel: &AtomicBool,
    ) -> Result<bool, String> {
        let s = self.settings();
        if !s.gate.screenshots_out_confirm {
            return Ok(false);
        }
        let bypass = self.core.settings().bypass();
        let (who, kind) = (ProgramId::rule(rule), AskKind::SendScreenshots(shot_target(dest)));
        if let Some(by) = bypass.covers(Some(&who), &kind) {
            self.audit_agent(&format!("gate screenshot bypass {by} (rule {rule})"));
            return Ok(false);
        }
        let answer = crate::host::gate_host::ask_shot_prompt(
            &self.opt.install_dir,
            rule,
            dest,
            img,
            &s.ui.theme,
            &s.ui.catppuccin_accent,
            &s.ui.language,
            cancel,
        );
        if answer == Ok(true) {
            bypass.note_approved(Some(&who), rule, kind);
        }
        answer
    }

    pub(super) fn gate_init(self: &Arc<Self>) {
        br_core::GateGuard::sweep_leftovers(&self.opt.home);
        let me = Arc::downgrade(self);
        let notify: crate::host::gate_host::NotifyFn = Arc::new(move |title: &str, text: &str| {
            if let Some(h) = me.upgrade() {
                h.notify_as_written(Notification::RecallGate, title, &h.lang().say_about_rules(title, text), None);
            }
        });
        let me_shot = Arc::downgrade(self);
        let me_confirm = Arc::downgrade(self);
        let shots = crate::host::gate_host::ShotHooks {
            take: Arc::new(move |_rule, req, cancel| {
                let Some(h) = me_shot.upgrade() else {
                    return Err("BetterRecall is stopping.".to_string());
                };
                h.take_gate_shot(req, cancel)
            }),
            confirm: Arc::new(move |rule, dest, img, cancel| {
                let Some(h) = me_confirm.upgrade() else {
                    return Err(crate::host::gate::shots::ERR_SHOT_CANCELLED.to_string());
                };
                h.confirm_gate_shot(rule, dest, img, cancel)
            }),
        };
        let rt = crate::host::gate_host::GateRuntime::new(self.core.clone(), notify, shots);
        let listeners = self.gate_event_listeners.clone();
        rt.set_public_sink(Some(Arc::new(move |line: &str| {
            let list: Vec<GateEventListener> = listeners
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .map(|(_, cb)| cb.clone())
                .collect();
            for cb in list {
                cb(line);
            }
        })));
        *self.gate_rt.lock().unwrap_or_else(|e| e.into_inner()) = Some(rt.clone());
        let notice = DataPaths::gate_stays_on_notice(&self.opt.home);
        if SettingsStore::gate_auto_enabled() {
            self.gate_stays_on_due.store(true, Ordering::Release);
            if let Err(e) = std::fs::write(&notice, b"") {
                AgentLog::warn_err("Recall Gate notice not kept for the next start", &e.to_string());
            }
        } else if notice.exists() {
            self.gate_stays_on_due.store(true, Ordering::Release);
        }
        let mut guards = Vec::new();
        {
            let rt = Arc::downgrade(&rt);
            guards.push(AgentControl::on_panicked(
                self.as_ref(),
                Arc::new(move || {
                    if let Some(rt) = rt.upgrade() {
                        rt.on_panic();
                    }
                }),
            ));
        }
        {
            let rt = Arc::downgrade(&rt);
            guards.push(AgentControl::on_capture_stored(
                self.as_ref(),
                Arc::new(move |m: &CaptureMeta| {
                    if let Some(rt) = rt.upgrade() {
                        rt.capture_event(m);
                    }
                }),
            ));
        }
        *self.gate_guards.lock().unwrap_or_else(|e| e.into_inner()) = guards;
    }

    pub(super) fn gate_start(&self) {
        if let Some(g) = self.gate_rt() {
            let s = self.core.settings().current();
            if self.gate.is_user_locked() {
                g.update_lock(true, true, s.ipc.work_while_locked);
            }
            g.set_enabled(s.gate.enabled);
            g.start();
        }
    }

    pub(super) fn is_unlocked_for_rules(&self, s: &Settings) -> bool {
        self.gate.is_open_for_rules(br_contracts::developer::effective_require_unlock(s))
    }

    pub(super) fn sync_gate_lock(&self, g: &crate::host::gate_host::GateRuntime, s: &Settings) {
        let stopped = self.gate.is_user_locked() || self.pause.has("keylocked") || self.pause.has("panic");
        g.update_lock(stopped, !self.is_unlocked_for_rules(s), s.ipc.work_while_locked);
    }

    // LOCK: rules learn of a lock at once; the status tick alone leaves up to a second in which a rule still starts.
    pub(super) fn gate_lock_now(&self) {
        if let Some(g) = self.gate_rt() {
            self.sync_gate_lock(&g, &self.settings());
        }
    }

    pub(super) fn gate_tick(&self, s: &Settings, store_open: bool) {
        let Some(g) = self.gate_rt() else {
            return;
        };
        g.set_enabled(s.gate.enabled);
        if !s.gate.enabled {
            if self.updater.result_for_gate().is_some() {
                self.updater.note_result_gate_told();
            }
            return;
        }
        let user_locked = self.gate.is_user_locked();
        // LOCK: rules stop on user Lock, panic and passphrase wait; after an automatic relock a rule follows its while_locked key, else ipc.workWhileLocked.
        let allowed = !user_locked && (s.ipc.work_while_locked || self.is_unlocked_for_rules(s));
        let needs_pass = self.core.keys().needs_passphrase();
        g.wait_check(store_open, needs_pass, allowed, user_locked);
        g.set_wait_reason(if !store_open && needs_pass {
            crate::host::gate_host::WaitReason::Passphrase
        } else if user_locked && self.pause.has("panic") {
            crate::host::gate_host::WaitReason::Panic
        } else if user_locked {
            crate::host::gate_host::WaitReason::UserLock
        } else if !allowed {
            crate::host::gate_host::WaitReason::TimedRelock
        } else {
            crate::host::gate_host::WaitReason::None
        });
        if !store_open {
            g.reset_watch();
            return;
        }
        g.restart_after_purge();
        self.sync_gate_lock(&g, s);
        let paused = self.pause.paused_by_request();
        {
            let mut f = self.gate_flags.lock().unwrap_or_else(|e| e.into_inner());
            if f.0 != paused {
                f.0 = paused;
                g.pause_changed(paused);
            }
        }
        g.idle_tick();
        g.process_tick();
        g.file_tick();
        g.model_tick();
        g.signal_tick();
        g.ha_tick();
        if g.has_engine()
            && let Some(r) = self.updater.result_for_gate()
        {
            g.tell_update(|| crate::host::update_news::of(&r.info));
            self.updater.note_result_gate_told();
        }
    }
}
