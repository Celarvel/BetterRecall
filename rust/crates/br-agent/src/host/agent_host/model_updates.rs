// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Model sets of the edition and of an update.

use super::*;

impl AgentHost {
    pub fn apply_setup_language(&self, code: &str) -> bool {
        if !br_contracts::settings::UI_LANGUAGES.contains(&code) {
            AgentLog::warn("setup language ignored");
            return true;
        }
        let patch = serde_json::json!({ "ui": { "language": code } });
        if let Some(err) = self.core.settings().try_update(&patch) {
            AgentLog::warn_err("setup language", &err);
            return false;
        }
        self.snapshot_without_listener();
        AgentLog::info(&format!("language {code} (from Setup)"));
        true
    }

    pub fn apply_setup_theme(&self, theme: &str) -> bool {
        if !br_contracts::settings::UI_THEMES.contains(&theme) || !self.core.settings().is_new() {
            AgentLog::info("setup theme ignored: not a new install or not a theme");
            return true;
        }
        let patch = serde_json::json!({ "ui": { "theme": theme } });
        if let Some(err) = self.core.settings().try_update(&patch) {
            AgentLog::warn_err("setup theme", &err);
            return false;
        }
        self.snapshot_without_listener();
        AgentLog::info(&format!("theme {theme} (from Setup)"));
        true
    }

    pub fn apply_setup_edition(&self, edition: &str) -> bool {
        if !br_contracts::edition::EDITIONS.contains(&edition) {
            AgentLog::warn(&format!("setup edition '{edition}' ignored"));
            return true;
        }
        let patch = serde_json::json!({ "inference": { "edition": edition } });
        let before = self.core.settings().current();
        if let Some(err) = self.core.settings().try_update(&patch) {
            AgentLog::warn_err("setup edition", &err);
            return false;
        }
        // PRIVACY: Lite drops name and address redaction. The choice made in Setup stands, but it is written to privacy.log and shown once the baseline is checked.
        let weakened = br_contracts::weakened_keys(&before, &self.core.settings().current());
        if !weakened.is_empty() && DataPaths::settings_guard_file(&self.opt.home).exists() {
            self.core.settings().approve_weaker(&weakened);
            self.setup_lowered.store(true, Ordering::Release);
            if let Err(e) = br_core::privacy_log::append(
                &self.opt.home,
                Utc::now(),
                "settings_weakened",
                &weakened,
            ) {
                AgentLog::warn_err("privacy.log append failed", &e.to_string());
            }
        }
        if before.inference.edition != edition {
            self.forget_models_later();
        }
        self.snapshot_without_listener();
        AgentLog::info(&format!("edition {edition} (from Setup)"));
        true
    }

    pub fn apply_setup_models_later(&self, later: bool) -> bool {
        let Ok((catalog, _)) = self.effective_catalog() else {
            return false;
        };
        let stored = self.core.settings().current();
        let edition = br_contracts::Edition::parse(&stored.inference.edition);
        let models_dir = DataPaths::models_dir(&self.opt.home, &stored);
        let missing = if later && self.is_edition_set_pending() {
            crate::host::models::edition_set_missing(&models_dir, &catalog, edition)
        } else {
            Vec::new()
        };
        let mark = (!missing.is_empty()).then(|| edition.as_str().to_string());
        if let Err(e) = br_contracts::ModelFileList::update(&DataPaths::models_needed(&self.opt.home), |l| {
            let mut changed = l.later != mark;
            if changed || mark.is_none() {
                changed |= l.drop_later(|_| true);
            }
            l.later.clone_from(&mark);
            for id in &missing {
                if l.add(id, &[]) {
                    l.later_added.insert(id.clone());
                    changed = true;
                }
            }
            changed
        }) {
            AgentLog::warn(&format!("models-needed.json: {e}"));
            return false;
        }
        if mark.is_some() {
            AgentLog::info(&format!(
                "edition {}: models later (from Setup), offered: {}",
                edition.as_str(),
                missing.join(", ")
            ));
        }
        true
    }

    pub(super) fn models_later(&self, edition: br_contracts::Edition) -> bool {
        br_contracts::ModelFileList::load(&DataPaths::models_needed(&self.opt.home)).later.as_deref()
            == Some(edition.as_str())
    }

    pub(super) fn forget_models_later(&self) {
        if let Err(e) = br_contracts::ModelFileList::update(&DataPaths::models_needed(&self.opt.home), |l| {
            let dropped = l.drop_later(|_| true);
            l.later.take().is_some() || dropped
        }) {
            AgentLog::warn(&format!("models-needed.json: {e}"));
        }
    }

    pub(super) fn settle_models_later(&self, models_dir: &std::path::Path, catalog: &br_fetch::Catalog) {
        let pending = self.is_edition_set_pending();
        let states = br_fetch::installed_state(models_dir, catalog);
        let complete =
            |id: &str| states.iter().any(|(c, st)| c == id && *st == br_fetch::ComponentState::Complete);
        if let Err(e) = br_contracts::ModelFileList::update(&DataPaths::models_needed(&self.opt.home), |l| {
            let dropped = l.drop_later(complete);
            (!pending && l.later.take().is_some()) || dropped
        }) {
            AgentLog::warn(&format!("models-needed.json: {e}"));
        }
    }

    pub fn audio_models_ready(&self) -> bool {
        let Ok((catalog, _)) = self.effective_catalog() else {
            return true;
        };
        let live = self.core.settings().effective();
        let models_dir = DataPaths::models_dir(&self.opt.home, &live);
        let states = br_fetch::installed_state(&models_dir, &catalog);
        let installed = |id: &str| {
            states
                .iter()
                .any(|(cid, st)| cid == id && *st == br_fetch::ComponentState::Complete)
        };
        let needed = crate::host::models::audio_components(&live, &installed);
        let ok = crate::host::models::audio_models_ready_in(&states, &needed);
        self.audio_models_ok.store(ok, Ordering::Release);
        self.audio_models_checked_at.store(tick_count64(), Ordering::Release);
        ok
    }

    pub(super) fn text_models_missing(&self) -> Vec<String> {
        let Ok((catalog, _)) = self.effective_catalog() else {
            return Vec::new();
        };
        let live = self.core.settings().effective();
        let models_dir = DataPaths::models_dir(&self.opt.home, &live);
        let entities = crate::privacy::RedactionOptions::from_privacy(&live.privacy).entities();
        let needs_ocr_model = !live.ocr.engine.eq_ignore_ascii_case("windows");
        br_fetch::installed_state(&models_dir, &catalog)
            .into_iter()
            .filter(|(id, state)| {
                ((id == "ocr" && needs_ocr_model) || (id == "ner" && entities))
                    && *state != br_fetch::ComponentState::Complete
            })
            .map(|(id, _)| id)
            .collect()
    }

    pub(super) fn queue_vectorless_screens_in_full(&self) {
        let edition = br_contracts::Edition::parse(&self.core.settings().current().inference.edition);
        if edition != br_contracts::Edition::Full {
            return;
        }
        let Some(st) = self.store() else { return };
        match st.queue_vectorless_screens() {
            Ok(0) => {}
            Ok(n) => {
                AgentLog::info(&format!(
                    "{n} screen{} without a vector queued for the image model",
                    if n == 1 { "" } else { "s" }
                ));
                if let Some(sc) = self.scheduler() {
                    sc.signal();
                }
            }
            Err(e) => AgentLog::warn(&format!("queueing screens without a vector failed: {e}")),
        }
    }

    pub(super) fn tell_setup_model_mode(&self, models_dir: &std::path::Path, catalog: &br_fetch::Catalog, lite: bool, target: &str) {
        use br_contracts::edition::SETUP_MODEL_MODE_VALUE;
        if !StartupRegistration::is_installed(&self.opt.install_dir, &self.opt.home) {
            return;
        }
        let stored = StartupRegistration::read_setup_value(SETUP_MODEL_MODE_VALUE);
        if let Some(mode) =
            crate::host::models::setup_mode_after_download(models_dir, catalog, lite, target, stored.as_deref())
            && stored.as_deref() != Some(mode)
            && let Err(e) = StartupRegistration::write_setup_value(SETUP_MODEL_MODE_VALUE, mode)
        {
            AgentLog::warn_err("model set for Setup not saved", &e);
        }
    }

    pub(super) fn finish_model_updates(&self) {
        let Ok((catalog, _)) = self.effective_catalog() else {
            return;
        };
        let models_dir = DataPaths::models_dir(&self.opt.home, &self.core.settings().current());
        match br_fetch::finish_model_updates(&models_dir, &catalog) {
            Ok(ids) if ids.is_empty() => {}
            Ok(ids) => AgentLog::info(&format!(
                "models: finished an update that had stopped halfway: {}",
                ids.join(", ")
            )),
            Err(e) => AgentLog::warn(&format!("models: finishing an update failed: {e}")),
        }
    }

    pub fn prune_stale_models(&self) {
        let Ok((catalog, _)) = self.effective_catalog() else {
            return;
        };
        let stored = self.core.settings().current();
        let edition = br_contracts::Edition::parse(&stored.inference.edition);
        let models_dir = DataPaths::models_dir(&self.opt.home, &stored);
        self.prune_after_bench(&models_dir, &catalog);
        let stale = crate::host::models::stale_components(&models_dir, &catalog, edition);
        if stale.is_empty() || self.models_downloading.load(Ordering::Acquire) {
            return;
        }
        let ids: Vec<&str> = stale.iter().map(String::as_str).collect();
        match self.remove_models_held(&models_dir, &catalog, &ids) {
            Ok(()) => AgentLog::info(&format!(
                "edition {}: removed models {}",
                edition.as_str(),
                stale.join(", ")
            )),
            Err(e) => AgentLog::warn(&format!(
                "edition {}: removing {} failed, retried at next start: {e}",
                edition.as_str(),
                stale.join(", ")
            )),
        }
    }

    pub(super) fn edition_download_target(&self) -> Option<&'static str> {
        let Ok((catalog, _)) = self.effective_catalog() else {
            return None;
        };
        let stored = self.core.settings().current();
        let edition = br_contracts::Edition::parse(&stored.inference.edition);
        let models_dir = DataPaths::models_dir(&self.opt.home, &stored);
        let cancelled = {
            let mut slot = self.edition_fetch_cancelled.lock().unwrap_or_else(|e| e.into_inner());
            *slot = slot.filter(|t| *t == edition.as_str());
            slot.is_some()
        };
        if cancelled
            || !crate::host::models::edition_set_pending(&models_dir, &catalog, edition)
            || self.models_later(edition)
        {
            return None;
        }
        let target = edition.as_str();
        let mut tried = self.edition_fetches.lock().unwrap_or_else(|e| e.into_inner());
        if tried.contains(&target) {
            return None;
        }
        tried.push(target);
        AgentLog::info(&format!("edition {target}: model set incomplete, fetching it"));
        Some(target)
    }

    pub(super) fn ui_leaving(&self) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SHUTTINGDOWN};
        self.quit_requested_at.load(Ordering::Acquire) != 0
            || self.loop_ended.load(Ordering::Acquire)
            || self.updater.is_applying()
            || crate::setup_running(&self.opt.home)
            // SAFETY: GetSystemMetrics takes only a constant index.
            || unsafe { GetSystemMetrics(SM_SHUTTINGDOWN) } != 0
    }

    pub(super) fn on_ui_ended(self: &Arc<Self>, pid: u32, code: u32) {
        use crate::host::ui_tether::{UiEndAction, ui_end_action};
        let leaving = self.ui_leaving();
        let action = {
            let mut at = self.ui_restarted_at.lock().unwrap_or_else(|e| e.into_inner());
            let now = tick_count64();
            let action = ui_end_action(code, leaving, *at, now);
            if action == UiEndAction::Restart {
                *at = Some(now);
            }
            action
        };
        if action == UiEndAction::Restart {
            AgentLog::warn(&format!(
                "UI pid {pid} crashed (exit code 0x{code:08X}); starting it again once"
            ));
            if self.restart_crashed_ui() {
                return;
            }
        }
        AgentLog::info(&format!(
            "UI pid {pid} ended (exit code 0x{code:08X}); quitting with it"
        ));
        self.request_quit_with_source("UI ended");
    }

    pub(super) fn restart_crashed_ui(self: &Arc<Self>) -> bool {
        use crate::host::ui_tether::{RestartedUi, UI_CONNECT_WAIT, wait_for_restarted_ui};
        // PRIVACY: the unlock belonged to the window that crashed; the new one asks again.
        if let Some(g) = self.gate_rt() {
            g.cancel_shots();
        }
        self.gate.close();
        self.gate_lock_now();
        self.thumbs.clear_cache();
        self.raise_status(true);
        let Some(mut child) = UiLauncher::spawn(&self.opt.install_dir, &["--hidden"]) else {
            return false;
        };
        let pid = child.id();
        self.ui_restart_pid.store(pid, Ordering::Release);
        if self.ui_tether.tracked() == pid {
            self.ui_restart_pid.store(0, Ordering::Release);
        }
        let weak = Arc::downgrade(self);
        let spawned = thread::Builder::new()
            .name("BetterRecall.UiRestart".to_string())
            .spawn(move || {
                let waits = || {
                    weak.upgrade()
                        .is_some_and(|h| h.ui_restart_pid.load(Ordering::Acquire) == pid)
                };
                let end = wait_for_restarted_ui(&mut child, UI_CONNECT_WAIT, &waits);
                let why = match end {
                    RestartedUi::Connected | RestartedUi::Ended(0) => return,
                    RestartedUi::Ended(code) => {
                        format!("ended before it connected (exit code 0x{code:08X})")
                    }
                    RestartedUi::Hung => {
                        format!("did not connect within {} s", UI_CONNECT_WAIT.as_secs())
                    }
                };
                let Some(h) = weak.upgrade() else { return };
                if h.ui_restart_pid
                    .compare_exchange(pid, 0, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
                {
                    return;
                }
                if end == RestartedUi::Hung {
                    let _ = child.kill();
                }
                AgentLog::warn(&format!("UI pid {pid} {why}; quitting with it"));
                h.request_quit_with_source("UI ended");
            });
        if spawned.is_err() {
            AgentLog::warn("UI restart: wait thread did not start");
        }
        true
    }

    pub(super) fn edition_model_set(&self) -> br_fetch::ModelSet {
        match br_contracts::Edition::parse(&self.core.settings().current().inference.edition) {
            br_contracts::Edition::Lite => br_fetch::ModelSet::Lite,
            br_contracts::Edition::Full => br_fetch::ModelSet::Full,
        }
    }

    #[doc(hidden)]
    pub fn settle_update_models(&self) -> bool {
        let Ok((catalog, _)) = self.effective_catalog() else {
            return true;
        };
        let models_dir = DataPaths::models_dir(&self.opt.home, &self.core.settings().current());
        let running = self.updater.running_version();
        match br_fetch::settle_staged(&models_dir, &catalog, self.edition_model_set(), &running, &|v| self.updater.is_offered(v)) {
            Ok(br_fetch::Leftover::Nothing) => {}
            Ok(br_fetch::Leftover::Switched(ids)) => {
                AgentLog::info(&format!("models: new ones from the update are in place: {}", ids.join(", ")));
            }
            Ok(br_fetch::Leftover::Unfinished(plan)) => {
                AgentLog::info("models: the update came without all of its new models; loading the rest");
                *self.models_to_finish.lock().unwrap_or_else(|e| e.into_inner()) = Some(plan);
            }
            Ok(other) => AgentLog::info(&format!("models: staged for an update: {other:?}")),
            Err(e) => {
                AgentLog::warn(&format!("models: the new ones from the update were not switched in: {e}"));
                return !models_dir.join(br_fetch::STAGED_DIR).exists();
            }
        }
        true
    }

    #[doc(hidden)]
    pub fn start_model_fetches_for_test(self: &Arc<Self>) {
        self.start_model_fetches();
    }

    #[doc(hidden)]
    pub fn finish_update_models(&self, mut plan: br_fetch::ModelPlan) -> bool {
        plan.install_bytes = 0;
        let ct = self.cts.token();
        let mut failures = 0;
        loop {
            let models_dir = DataPaths::models_dir(&self.opt.home, &self.core.settings().current());
            if br_fetch::staged_plan(&models_dir).is_none_or(|(p, _)| p.version != plan.version) {
                return true;
            }
            let Ok((catalog, _)) = self.effective_catalog() else {
                return true;
            };
            let (set, selection) = (self.edition_model_set(), br_fetch::Selection::load(&models_dir));
            plan.components.retain(|c| br_fetch::wants_staged(&catalog, set, &selection, &c.id));
            let Some(first) = plan.components.first().map(|c| c.id.clone()) else {
                self.drop_update_models(&models_dir);
                return true;
            };
            let metered = self.updater.metered();
            if metered.holds(&first) {
                if !metered.wait(&first, &ct) {
                    return true;
                }
                continue;
            }
            match self.load_update_models(&models_dir, &plan, &first) {
                Ok(loaded) => return loaded,
                Err(br_fetch::FetchError::Cancelled) if ct.is_cancelled() => return true,
                Err(br_fetch::FetchError::Cancelled) => {}
                Err(e) if e.may_pass() => {
                    AgentLog::warn(&format!("models: the update's new models were not loaded, trying again later: {e}"));
                    if !self.fetch_later(&first, &mut failures) {
                        return true;
                    }
                }
                Err(e) => {
                    AgentLog::warn(&format!("models: the update's new models were not loaded, the old ones stay: {e}"));
                    self.drop_update_models(&models_dir);
                    return true;
                }
            }
        }
    }

    #[doc(hidden)]
    pub fn leave_models_dir(&self, old_dir: &std::path::Path) {
        let is_current = || DataPaths::models_dir(&self.opt.home, &self.core.settings().current()) == old_dir;
        if std::fs::symlink_metadata(old_dir.join(br_fetch::STAGED_DIR)).is_err() {
            return;
        }
        let ct = self.cts.token();
        let dropped = br_fetch::ModelsDirLock::acquire(old_dir, None, &|| ct.is_cancelled() || is_current())
            .and_then(|lock| if is_current() { Ok(()) } else { br_fetch::discard_staged(old_dir, &lock) });
        match dropped {
            Ok(()) | Err(br_fetch::FetchError::Cancelled) => {}
            Err(e) => AgentLog::warn(&format!("models: the old folder's staging folder was not removed: {e}")),
        }
    }

    pub(super) fn drop_update_models(&self, models_dir: &std::path::Path) {
        let dropped = br_fetch::ModelsDirLock::try_acquire(models_dir)
            .and_then(|l| l.map_or(Err(br_fetch::FetchError::InUse), |l| br_fetch::discard_staged(models_dir, &l)));
        if let Err(e) = dropped {
            AgentLog::warn(&format!("models: the staging folder was not removed: {e}"));
        }
    }

    pub(super) fn load_update_models(
        &self,
        models_dir: &std::path::Path,
        plan: &br_fetch::ModelPlan,
        target: &str,
    ) -> Result<bool, br_fetch::FetchError> {
        use br_fetch::FetchError;
        let (catalog, is_test) = self.effective_catalog().map_err(|e| FetchError::Catalog(e.to_string()))?;
        let applying = || self.updater.is_applying();
        let ctx = crate::host::models::DownloadContext {
            models_dir,
            catalog: &catalog,
            fast_retries: is_test,
            downloading_flag: &self.models_downloading,
            update_downloading_flag: Some(&self.update_downloading),
            update_applying: Some(&applying),
            needed: None,
            audio: &[],
            worker: None,
        };
        let _claim = crate::host::models::claim_download(&ctx).map_err(|_| FetchError::InUse)?;
        let mut opts = plan.install_options();
        opts.base_url.clone_from(&catalog.base_url);
        let lock = br_fetch::ModelsDirLock::try_acquire(models_dir)?.ok_or(FetchError::InUse)?;
        let (res, stop) = self.run_agent_download(target, |note, ct| {
            let mut emit = |p: ModelsProgress| note(&p);
            let sink = crate::host::models::ThrottledSink::new(&mut emit);
            br_fetch::stage(models_dir, plan, &opts, &lock, &sink, &|| ct.is_cancelled())
        });
        if stop == AgentStop::User && res.is_err() {
            AgentLog::info("models: the user stopped the update's new models; the next start loads the rest");
            self.updater.metered().set_user_started(target, false);
            let edition = br_contracts::Edition::parse(&self.core.settings().current().inference.edition);
            *self.edition_fetch_cancelled.lock().unwrap_or_else(|e| e.into_inner()) = Some(edition.as_str());
            self.filter_download_cancelled.store(true, Ordering::Release);
            return Ok(false);
        }
        res?;
        let ids = {
            let _hold = self.supervisor.hold_stopped();
            let (set, selection) = (self.edition_model_set(), br_fetch::Selection::load(models_dir));
            let wanted = |id: &str| br_fetch::wants_staged(&catalog, set, &selection, id);
            br_fetch::switch_staged(models_dir, &catalog, &plan.version, &wanted, &lock)?
        };
        AgentLog::info(&format!("models: new ones from the update are in place: {}", ids.join(", ")));
        self.updater.metered().models_changed();
        self.settle_models_later(models_dir, &catalog);
        self.audio_models_checked_at.store(i64::MIN, Ordering::Release);
        self.refresh_ocr_installed();
        Ok(true)
    }

    pub(super) fn run_agent_download<T>(
        &self,
        target: &str,
        download: impl FnOnce(&dyn Fn(&ModelsProgress), &CancelToken) -> T,
    ) -> (T, AgentStop) {
        let slot = || self.agent_download.lock().unwrap_or_else(|e| e.into_inner());
        let cancel = Arc::new(CancelSource::linked(&self.cts.token()));
        let note = |p: &ModelsProgress| {
            *slot() = Some((
                br_contracts::AgentDownload { target: target.to_string(), progress: p.clone() },
                cancel.clone(),
            ));
        };
        let (out, metered) = self
            .updater
            .metered()
            .run_unmetered(target, &cancel.token(), |ct| download(&note, ct));
        let mut running = slot();
        if running.as_ref().is_some_and(|(_, c)| Arc::ptr_eq(c, &cancel)) {
            *running = None;
        }
        let stop = if metered {
            AgentStop::Metered
        } else if cancel.token().is_cancelled() && !self.cts.token().is_cancelled() {
            AgentStop::User
        } else {
            AgentStop::None
        };
        (out, stop)
    }

    pub(super) fn models_download_to_end(&self, target: &str) -> Result<(), AgentError> {
        self.models_download_part_to_end(target, target)
    }

    pub(super) fn models_download_part_to_end(&self, target: &str, part: &str) -> Result<(), AgentError> {
        let mut last = None;
        let (res, stop) = self.run_agent_download(target, |note, ct| {
            self.models_download_synced(
                part,
                &mut |p| {
                    note(&p);
                    last = Some(p);
                },
                ct,
            )
        });
        let stopped = stop == AgentStop::Metered;
        if stop == AgentStop::User && last.as_ref().is_none_or(|p| p.phase != "done") {
            AgentLog::info(&format!("models: the user stopped the download of {target}"));
            self.updater.metered().set_user_started(target, false);
            if Self::brings_filter(target) {
                self.filter_download_cancelled.store(true, Ordering::Release);
            }
            return Err(AgentError::InvalidOperation(STOPPED_BY_USER.to_string()));
        }
        res?;
        match last {
            Some(p) if stopped && p.phase == "cancelled" => {
                Err(AgentError::InvalidOperation(STOPPED_METERED.to_string()))
            }
            Some(p) if p.phase != "done" => {
                Err(AgentError::Other(p.error.unwrap_or(p.phase)))
            }
            _ => Ok(()),
        }
    }

    pub(super) fn fetch_later(&self, target: &str, failures: &mut usize) -> bool {
        let metered = self.updater.metered();
        metered.set_user_started(target, false);
        let pause = crate::host::metered::retry_pause(*failures);
        *failures += 1;
        metered.pause(target, pause, &self.cts.token())
    }

    pub(super) fn is_edition_set_pending(&self) -> bool {
        let Ok((catalog, _)) = self.effective_catalog() else {
            return false;
        };
        let stored = self.core.settings().current();
        crate::host::models::edition_set_pending(
            &DataPaths::models_dir(&self.opt.home, &stored),
            &catalog,
            br_contracts::Edition::parse(&stored.inference.edition),
        )
    }

    pub(super) fn download_edition_set(&self, target: &'static str) {
        self.fetch_edition_set(target);
        self.edition_fetches
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|t| *t != target);
    }

    pub(super) fn fetch_edition_set(&self, target: &'static str) {
        let ct = self.cts.token();
        let mut busy = 0;
        let mut failures = 0;
        loop {
            if self.updater.metered().holds(EDITION_SET_TARGET) {
                if !self.updater.metered().wait(EDITION_SET_TARGET, &ct)
                    || !self.is_edition_set_pending()
                {
                    return;
                }
                continue;
            }
            match self.models_download_to_end(EDITION_SET_TARGET) {
                Ok(()) => {
                    self.updater.metered().set_user_started(EDITION_SET_TARGET, false);
                    AgentLog::info(&format!("edition {target}: model set fetched"));
                    return;
                }
                Err(AgentError::InvalidOperation(ref m))
                    if m == br_core::CommandProcessor::ERR_MODELS_BUSY && busy < 30 =>
                {
                    busy += 1;
                    if !self.updater.metered().pause(EDITION_SET_TARGET, Duration::from_secs(10), &ct) {
                        return;
                    }
                    if !self.is_edition_set_pending() {
                        self.updater.metered().set_user_started(EDITION_SET_TARGET, false);
                        return;
                    }
                }
                Err(ref e) if stopped_metered(e) => {}
                Err(ref e) if stopped_by_user(e) => {
                    *self.edition_fetch_cancelled.lock().unwrap_or_else(|e| e.into_inner()) = Some(target);
                    return;
                }
                Err(e) => {
                    AgentLog::warn(&format!(
                        "edition {target}: model set not fetched, trying again later: {e}"
                    ));
                    busy = 0;
                    if !self.fetch_later(EDITION_SET_TARGET, &mut failures)
                        || !self.is_edition_set_pending()
                    {
                        return;
                    }
                }
            }
        }
    }
}
