// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Downloads of models: filter, text recognition, by the user.

use super::*;

impl AgentHost {
    pub fn fetch_nsfw_models(&self) -> bool {
        let Ok((catalog, _)) = self.effective_catalog() else {
            return true;
        };
        let live = self.core.settings().current();
        let eff = br_contracts::edition::effective_settings(&live, br_core::win32::windows_build());
        if !eff.privacy.nsfw_filter {
            return true;
        }
        let models_dir = DataPaths::models_dir(&self.opt.home, &live);
        let states: std::collections::HashMap<String, br_fetch::ComponentState> =
            br_fetch::installed_state(&models_dir, &catalog)
                .into_iter()
                .collect();
        let mut targets: Vec<&'static str> = Vec::new();
        if catalog.component(br_contracts::nsfw::FILTER_COMPONENT).is_some()
            && self.filter_wanted_now(&eff)
            && !self.filter_download_cancelled.load(Ordering::Acquire)
            && !crate::host::models::filter_removed(&models_dir, &catalog)
            && !self.models_later(br_contracts::Edition::parse(&live.inference.edition))
            && states.get(br_contracts::nsfw::FILTER_COMPONENT)
                != Some(&br_fetch::ComponentState::Complete)
        {
            targets.push(br_contracts::nsfw::FILTER_COMPONENT);
        }
        if states.get("embeddinggemma-2") == Some(&br_fetch::ComponentState::Partial)
            && br_contracts::Edition::parse(&live.inference.edition) != br_contracts::Edition::Lite
            && crate::host::models::head_update(&models_dir, &catalog).is_some()
        {
            targets.push("embeddinggemma-2");
        }
        if targets.is_empty() {
            return true;
        }
        if self.updater.metered().holds(targets[0]) {
            return self.updater.metered().wait(targets[0], &self.cts.token())
                && self.fetch_nsfw_models();
        }
        AgentLog::info(&format!(
            "models: fetching explicit-image filter models: {}",
            targets.join(", ")
        ));
        let mut all_ok = true;
        for id in targets {
            let part = if id == br_contracts::embedding_models::COMPONENT_FULL { HEAD_UPDATE_TARGET } else { id };
            match self.models_download_part_to_end(id, part) {
                Ok(()) => AgentLog::info(&format!("models: {id} fetched")),
                Err(ref e) if stopped_metered(e) => return self.fetch_nsfw_models(),
                Err(ref e) if stopped_by_user(e) => return true,
                Err(e) => {
                    AgentLog::warn(&format!("models: {id} not fetched: {e}"));
                    all_ok = false;
                }
            }
        }
        all_ok
    }

    pub fn nsfw_fetch_wanted(&self) -> bool {
        let Ok((catalog, _)) = self.effective_catalog() else {
            return false;
        };
        let models_dir = DataPaths::models_dir(&self.opt.home, &self.core.settings().current());
        crate::host::models::any_model_here(&models_dir, &catalog)
            && (!crate::host::models::filter_removed(&models_dir, &catalog)
                || crate::host::models::head_update(&models_dir, &catalog).is_some())
    }

    pub(super) fn filter_model_lacking(self: &Arc<Self>) {
        let s = self.core.settings().effective();
        let models_dir = DataPaths::models_dir(&self.opt.home, &s);
        let filter = br_contracts::nsfw::FILTER_COMPONENT;
        if models_dir.join(filter).join("manifest.json").is_file()
            || !(br_contracts::nsfw::filter_model_wanted(&s)
                || crate::host::models::search_model_without_head(&models_dir, &s))
        {
            return;
        }
        let path = DataPaths::models_needed(&self.opt.home);
        if !br_contracts::ModelFileList::load(&path).components.contains_key(filter) {
            AgentLog::info("models: the search model cannot check images here, so the image filter model is needed");
            if let Err(e) = br_contracts::ModelFileList::record(&path, filter, &[]) {
                AgentLog::warn(&format!("models-needed.json: {e}"));
            }
        }
        self.sync_filter_selection(false);
        if !self.filter_download_cancelled.load(Ordering::Acquire)
            && !self.filter_fetch_running.load(Ordering::Acquire)
        {
            self.start_filter_fetch();
        }
    }

    pub(super) fn filter_model_spare(&self) {
        let needed = br_contracts::ModelFileList::load(&DataPaths::models_needed(&self.opt.home));
        if needed.components.contains_key(br_contracts::nsfw::FILTER_COMPONENT)
            && !br_contracts::nsfw::filter_model_wanted(&self.core.settings().effective())
        {
            self.sync_filter_selection(true);
        }
    }

    #[doc(hidden)]
    pub fn filter_model_spare_for_test(&self) {
        self.filter_model_spare();
    }

    pub(super) fn brings_filter(target: &str) -> bool {
        let (target, _) = br_contracts::nsfw::level_after_download(target);
        [br_contracts::nsfw::FILTER_COMPONENT, EDITION_SET_TARGET, "needed", "full", "minimal", "lite"]
            .iter()
            .any(|t| target.eq_ignore_ascii_case(t))
    }

    #[doc(hidden)]
    pub fn settings_changed_for_test(self: &Arc<Self>) {
        self.on_settings_changed(self.core.settings().current());
    }

    #[doc(hidden)]
    pub fn filter_model_lacking_for_test(self: &Arc<Self>) {
        self.filter_model_lacking();
    }

    pub(super) fn start_filter_fetch(self: &Arc<Self>) {
        self.filter_fetch_seq.fetch_add(1, Ordering::AcqRel);
        if self.filter_fetch_running.swap(true, Ordering::AcqRel) {
            return;
        }
        let me = Arc::clone(self);
        let run = move || {
            loop {
                let seq = me.filter_fetch_seq.load(Ordering::Acquire);
                me.run_nsfw_model_fetch(seq);
                me.filter_fetch_running.store(false, Ordering::Release);
                if me.cts.token().is_cancelled()
                    || me.filter_fetch_seq.load(Ordering::Acquire) == seq
                    || me.filter_fetch_running.swap(true, Ordering::AcqRel)
                {
                    return;
                }
            }
        };
        if thread::Builder::new().name("nsfw-models".into()).spawn(run).is_err() {
            self.filter_fetch_running.store(false, Ordering::Release);
        }
    }

    pub(super) fn filter_fetch_pause(&self, seq: u64, mins: u64) -> bool {
        const LOOK: Duration = Duration::from_secs(2);
        let until = Instant::now() + Duration::from_secs(mins * 60);
        while Instant::now() < until {
            if self.cts.token().wait_timeout(LOOK) || self.filter_fetch_seq.load(Ordering::Acquire) != seq {
                return true;
            }
        }
        false
    }

    pub(super) fn run_nsfw_model_fetch(&self, seq: u64) {
        let ct = self.cts.token();
        self.sync_filter_selection(false);
        if ct.is_cancelled() || !self.nsfw_fetch_wanted() || self.fetch_nsfw_models() {
            return;
        }
        for mins in [1u64, 5, 15, 60].into_iter().chain(std::iter::repeat(360)) {
            if self.filter_fetch_pause(seq, mins) {
                return;
            }
            if !self.core.settings().current().capture.enabled {
                continue;
            }
            if !self.nsfw_fetch_wanted() {
                return;
            }
            if self.fetch_nsfw_models() {
                return;
            }
        }
    }

    pub(super) fn missing_ocr_scripts(&self) -> Vec<String> {
        let Ok((catalog, _)) = self.effective_catalog() else {
            return Vec::new();
        };
        let live = self.core.settings().current();
        let ocr_dir = DataPaths::models_dir(&self.opt.home, &live).join("ocr");
        let Some(comp) = catalog.component("ocr") else {
            return Vec::new();
        };
        if !ocr_dir.join("manifest.json").is_file() {
            return Vec::new();
        }
        comp.files
            .iter()
            .map(|f| f.path.clone())
            .filter(|p| !ocr_dir.join(p).is_file())
            .collect()
    }

    pub fn fetch_missing_ocr_scripts(&self) {
        let mut failures = 0;
        loop {
            let missing = self.missing_ocr_scripts();
            let edition = br_contracts::Edition::parse(&self.core.settings().current().inference.edition);
            if missing.is_empty() || self.models_later(edition) {
                return;
            }
            if self.updater.metered().holds("ocr") {
                if !self.updater.metered().wait("ocr", &self.cts.token()) {
                    return;
                }
                continue;
            }
            AgentLog::info(&format!("models: fetching OCR recognisers: {}", missing.join(", ")));
            match self.models_download_to_end("ocr") {
                Ok(()) => {
                    AgentLog::info("models: OCR recognisers fetched");
                    return;
                }
                Err(ref e) if stopped_metered(e) => {}
                Err(ref e) if stopped_by_user(e) => return,
                Err(e) => {
                    AgentLog::warn(&format!(
                        "models: OCR recognisers not fetched, trying again later: {e}"
                    ));
                    if !self.fetch_later("ocr", &mut failures) {
                        return;
                    }
                }
            }
        }
    }

    pub(super) fn plan_auto_fetch_ocr(&self) -> Option<Vec<String>> {
        let needed_path = DataPaths::models_needed(&self.opt.home);
        use crate::host::metered::{NEEDED, OCR};
        let metered = self.updater.metered();
        if !needed_path.is_file() {
            metered.set_waiting(NEEDED, false);
            return None;
        }
        let Ok((catalog, _)) = self.effective_catalog() else {
            return None;
        };
        let live_settings = self.core.settings().current();
        let models_dir = DataPaths::models_dir(&self.opt.home, &live_settings);
        if !models_dir.join("ocr").join("manifest.json").is_file() {
            return None;
        }
        let raw_needed = br_contracts::ModelFileList::load(&needed_path);
        let lite = br_contracts::Edition::parse(&live_settings.inference.edition)
            == br_contracts::Edition::Lite;
        let downloading = self.models_downloading.load(Ordering::Acquire)
            || self.update_downloading.load(Ordering::Acquire)
            || br_fetch::models_download_running(&models_dir);
        let applying = self.updater.is_applying();
        let mut tried = self
            .ocr_auto_fetch_tried
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(ref f) = *self
            .ocr_auto_fetch_failed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            && tick_count64() >= f.again_at
        {
            tried.remove(&f.files);
        }
        let Some(files) = crate::host::models::auto_fetch_ocr(
            &raw_needed,
            &catalog,
            lite,
            downloading,
            applying,
            &tried,
        ) else {
            metered.set_waiting(NEEDED, false);
            return None;
        };
        let mut ocr_only = br_contracts::ModelFileList::default();
        let refs: Vec<&str> = files.iter().map(String::as_str).collect();
        ocr_only.add("ocr", &refs);
        if crate::host::models::needed_models(&models_dir, &catalog, &ocr_only).is_empty() {
            metered.set_waiting(NEEDED, false);
            return None;
        }
        let waits = metered.holds(OCR);
        metered.set_waiting(NEEDED, waits);
        if waits {
            return None;
        }
        tried.insert(files.clone());
        Some(files)
    }

    pub(super) fn ocr_fetch_failed(&self, files: &[String]) {
        self.updater.metered().set_user_started("ocr", false);
        let mut slot = self
            .ocr_auto_fetch_failed
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let failures = slot
            .take()
            .filter(|f| f.files == files)
            .map_or(0, |f| f.failures + 1);
        let pause = crate::host::metered::retry_pause(failures);
        *slot = Some(OcrFetchFailed {
            files: files.to_vec(),
            failures,
            again_at: tick_count64() + pause.as_millis() as i64,
        });
    }

    pub(super) fn download_needed_ocr(&self, files: &[String]) {
        if self.update_downloading.load(Ordering::Acquire) || self.updater.is_applying() {
            return;
        }
        let Ok((catalog, is_test)) = self.effective_catalog() else {
            return;
        };
        let live_settings = self.core.settings().current();
        let models_dir = DataPaths::models_dir(&self.opt.home, &live_settings);
        let needed_path = DataPaths::models_needed(&self.opt.home);

        AgentLog::info(&format!(
            "models: auto-downloading needed ocr files: {}",
            files.join(", ")
        ));

        if let Err(e) = br_fetch::Selection::update(&models_dir, |sel| {
            sel.include(&catalog, "ocr", Some(files));
        }) {
            AgentLog::warn(&format!(
                "models: auto-download ocr selection.json failed: {e}"
            ));
            return;
        }
        if let Err(e) = br_contracts::ModelFileList::update(&DataPaths::models_used(&self.opt.home), |used| {
            used.components.remove("ocr").is_some()
        }) {
            AgentLog::warn(&format!("models-used.json: {e}"));
        }

        let needed_ids = vec!["ocr".to_string()];
        let ctx = crate::host::models::DownloadContext {
            models_dir: &models_dir,
            catalog: &catalog,
            fast_retries: is_test,
            downloading_flag: &self.models_downloading,
            update_downloading_flag: Some(&self.update_downloading),
            update_applying: Some(&|| self.updater.is_applying()),
            needed: Some(&needed_ids),
            audio: &[],
            worker: Some(&self.supervisor),
        };
        let mut last_phase = String::new();
        let (res, stop) = self.run_agent_download("ocr", |note, ct| {
            let mut emit = |p: ModelsProgress| {
                note(&p);
                last_phase = p.phase;
            };
            crate::host::models::download_models(&ctx, "needed", &mut emit, ct, || {
                if let Some(ref hook) = *self
                    .on_worker_restart_for_test
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                {
                    hook("models");
                }
                self.supervisor.request_restart("models");
            })
        });
        if stop == AgentStop::User && last_phase != "done" {
            AgentLog::info("models: the user stopped the download of ocr");
            *self
                .ocr_auto_fetch_failed
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = None;
            return;
        }
        let stopped = stop == AgentStop::Metered;
        if stopped {
            self.ocr_auto_fetch_tried
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(files);
        }
        if let Err(e) = res {
            AgentLog::warn(&format!("models: auto-download ocr failed: {e}"));
            self.ocr_fetch_failed(files);
            return;
        }
        if !stopped && last_phase != "done" {
            self.ocr_fetch_failed(files);
        }

        let mut ocr_only = br_contracts::ModelFileList::default();
        let refs: Vec<&str> = files.iter().map(String::as_str).collect();
        ocr_only.add("ocr", &refs);
        if crate::host::models::needed_models(&models_dir, &catalog, &ocr_only).is_empty() {
            self.updater.metered().set_user_started("ocr", false);
            *self
                .ocr_auto_fetch_failed
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = None;
            if let Err(e) = br_contracts::ModelFileList::update(&needed_path, |current| {
                let Some(set) = current.components.get_mut("ocr") else {
                    return false;
                };
                set.retain(|f| !files.contains(f));
                if set.is_empty() {
                    current.components.remove("ocr");
                }
                true
            }) {
                AgentLog::warn(&format!("models-needed.json: {e}"));
            }
        }
    }

    pub(super) fn maybe_auto_fetch_ocr(self: &Arc<Self>) {
        let Some(files) = self.plan_auto_fetch_ocr() else {
            return;
        };
        let me = Arc::clone(self);
        let _ = thread::Builder::new()
            .name("BetterRecall.OcrAutoFetch".to_string())
            .spawn(move || me.download_needed_ocr(&files));
    }

    #[doc(hidden)]
    pub fn record_settings_needs_for_test(&self) {
        self.record_settings_needs(&self.core.settings().effective());
    }

    pub fn auto_fetch_ocr_now_for_test(&self) -> bool {
        let Some(files) = self.plan_auto_fetch_ocr() else {
            return false;
        };
        self.download_needed_ocr(&files);
        true
    }

    pub(super) fn intel_npu_gpu() -> (bool, bool) {
        static HW: std::sync::OnceLock<(bool, bool)> = std::sync::OnceLock::new();
        *HW.get_or_init(|| {
            let gpu = crate::host::hardware_probe::HardwareProbe::probe_gpus()
                .iter()
                .any(|g| g.vendor.eq_ignore_ascii_case("intel"));
            (crate::host::hardware_probe::HardwareProbe::probe_npu().is_some(), gpu)
        })
    }

    pub(super) fn settings_needs_now(&self, s: &Settings) -> Option<br_contracts::ModelFileList> {
        let (catalog, _) = self.effective_catalog().ok()?;
        let models_dir = DataPaths::models_dir(&self.opt.home, s);
        let for_text = s.ocr.enabled && s.ocr.model.trim() != "auto";
        let (intel_npu, intel_gpu) = if for_text || br_contracts::nsfw::filter_model_wanted(s) {
            Self::intel_npu_gpu()
        } else {
            (false, false)
        };
        let mut out = crate::host::models::settings_needs(&models_dir, &catalog, s);
        let runtime = crate::host::models::runtime_setting_needs(
            &models_dir,
            &catalog,
            s,
            intel_npu,
            intel_gpu,
        );
        for (id, files) in &runtime.components {
            let files: Vec<&str> = files.iter().map(String::as_str).collect();
            out.add(id, &files);
        }
        Some(out)
    }

    pub(super) fn filter_wanted_now(&self, s: &Settings) -> bool {
        let filter = br_contracts::nsfw::FILTER_COMPONENT;
        let asked_for = || {
            let needed = br_contracts::ModelFileList::load(&DataPaths::models_needed(&self.opt.home));
            needed.components.contains_key(filter) && !crate::host::models::put_off(&needed, filter)
        };
        br_contracts::nsfw::filter_model_wanted(s) || (s.privacy.nsfw_filter && asked_for())
    }

    pub(super) fn head_reported_lost(&self, s: &Settings, models_dir: &std::path::Path) -> bool {
        self.supervisor.hello().and_then(|h| h.nsfw_head) == Some(false)
            && crate::host::models::search_model_without_head(models_dir, s)
    }

    pub(super) fn sync_filter_selection(&self, level_changed: bool) {
        let Ok((catalog, _)) = self.effective_catalog() else {
            return;
        };
        let s = self.core.settings().effective();
        let models_dir = DataPaths::models_dir(&self.opt.home, &s);
        if !models_dir.is_dir() {
            return;
        }
        if level_changed {
            self.filter_sync_missed.store(true, Ordering::Release);
        }
        if self.models_downloading.load(Ordering::Acquire) {
            return;
        }
        let level_changed = self.filter_sync_missed.swap(false, Ordering::AcqRel);
        let filter = br_contracts::nsfw::FILTER_COMPONENT;
        if level_changed
            && !br_contracts::nsfw::filter_model_wanted(&s)
            && !self.head_reported_lost(&s, &models_dir)
            && let Err(e) = br_contracts::ModelFileList::update(&DataPaths::models_needed(&self.opt.home), |l| {
                l.components.remove(filter).is_some()
            })
        {
            AgentLog::warn(&format!("models-needed.json: {e}"));
        }
        let wanted = self.filter_wanted_now(&s);
        if let Err(e) = br_fetch::Selection::update(&models_dir, |sel| {
            sel.set_wanted_if_absent(&models_dir, &catalog, filter, wanted);
        }) {
            AgentLog::warn(&format!("models: saving selection.json failed: {e}"));
        }
    }

    pub(super) fn models_download_synced(
        &self,
        target: &str,
        emit: &mut dyn FnMut(ModelsProgress),
        ct: &CancelToken,
    ) -> Result<(), AgentError> {
        let res = self.models_download_claimed(target, emit, ct);
        let level_asked = br_contracts::nsfw::level_after_download(target).1.is_some();
        if level_asked || self.filter_sync_missed.load(Ordering::Acquire) {
            self.sync_filter_selection(false);
        }
        res
    }

    pub(super) fn models_download_claimed(
        &self,
        target: &str,
        emit: &mut dyn FnMut(ModelsProgress),
        ct: &CancelToken,
    ) -> Result<(), AgentError> {
        if self.update_downloading.load(Ordering::Acquire) {
            return Err(AgentError::InvalidOperation(
                br_core::CommandProcessor::ERR_UPDATE_RUNNING_FOR_MODELS.to_string(),
            ));
        }
        if self.updater.is_applying() {
            return Err(AgentError::InvalidOperation(
                br_core::CommandProcessor::ERR_UPDATE_APPLYING_FOR_MODELS.to_string(),
            ));
        }
        let (target, level_after) = br_contracts::nsfw::level_after_download(target);
        let filter_seq = self.filter_choice_seq.load(Ordering::Acquire);
        let (catalog, is_test) = self.effective_catalog()?;
        let _ocr_gate = if !target.eq_ignore_ascii_case("needed")
            && !self.models_downloading.load(Ordering::Acquire)
        {
            Some(
                self.ocr_choice_gate
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()),
            )
        } else {
            None
        };
        let live_settings = self.core.settings().current();
        if level_after.is_some_and(|a| !Self::still_chosen(a, &live_settings)) {
            AgentLog::info("models: the filter setting changed before the download started, so it is not started");
            return Err(AgentError::Cancelled);
        }
        let edition = br_contracts::Edition::parse(&live_settings.inference.edition);
        let lite_edition = edition == br_contracts::Edition::Lite;
        let automatic = target == EDITION_SET_TARGET;
        let head_only = target == HEAD_UPDATE_TARGET;
        let target = match target {
            EDITION_SET_TARGET => edition.as_str(),
            HEAD_UPDATE_TARGET => br_contracts::embedding_models::COMPONENT_FULL,
            other => other,
        };
        let not_lite = |id: &str| {
            catalog
                .component(id)
                .is_some_and(|c| !c.sets.iter().any(|s| s == br_fetch::ModelSet::Lite.as_str()))
        };
        if lite_edition && (target.eq_ignore_ascii_case("audio") || not_lite(target)) {
            return Err(AgentError::InvalidOperation(
                "Not in BetterRecall Lite.".to_string(),
            ));
        }
        let models_dir = DataPaths::models_dir(&self.opt.home, &live_settings);
        let audio_ids = {
            let eff = self.core.settings().effective();
            let states = br_fetch::installed_state(&models_dir, &catalog);
            let installed = |id: &str| {
                states
                    .iter()
                    .any(|(cid, st)| cid == id && *st == br_fetch::ComponentState::Complete)
            };
            crate::host::models::audio_components(&eff, &installed)
        };
        let needed_path = DataPaths::models_needed(&self.opt.home);
        let mut needed_list = crate::host::models::needed_for_edition(
            br_contracts::ModelFileList::load(&needed_path),
            &catalog,
            lite_edition,
        );
        if target.eq_ignore_ascii_case("needed")
            && let Some(from_settings) = self.settings_needs_now(&self.core.settings().effective())
        {
            for (id, files) in &from_settings.components {
                let files: Vec<&str> = files.iter().map(String::as_str).collect();
                needed_list.add(id, &files);
            }
        }
        let needed_ids: Vec<String> = if target.eq_ignore_ascii_case("needed") {
            crate::host::models::needed_models(&models_dir, &catalog, &needed_list)
                .into_iter()
                .map(|n| n.id)
                .collect()
        } else {
            Vec::new()
        };
        if target.eq_ignore_ascii_case("needed") && needed_ids.is_empty() {
            let _ = br_contracts::ModelFileList::update(&needed_path, |l| !std::mem::take(l).is_empty());
            emit(ModelsProgress {
                phase: "done".to_string(),
                done_bytes: 0,
                total_bytes: 0,
                file: None,
                error: None,
            });
            return Ok(());
        }
        let ctx = crate::host::models::DownloadContext {
            models_dir: &models_dir,
            catalog: &catalog,
            fast_retries: is_test,
            downloading_flag: &self.models_downloading,
            update_downloading_flag: Some(&self.update_downloading),
            update_applying: Some(&|| self.updater.is_applying()),
            needed: Some(&needed_ids),
            audio: &audio_ids,
            worker: Some(&self.supervisor),
        };
        let variants = target.eq_ignore_ascii_case("variants");
        let head = if head_only { crate::host::models::head_update(&models_dir, &catalog) } else { None };
        if head_only && head.is_none() {
            emit(ModelsProgress {
                phase: "done".to_string(),
                done_bytes: 0,
                total_bytes: 0,
                file: None,
                error: None,
            });
            return Ok(());
        }
        let mut components = if let Some(part) = &head {
            vec![part]
        } else if variants {
            crate::host::models::variant_components(&models_dir, &catalog, lite_edition)
        } else {
            crate::host::models::resolve_download(&ctx, target)?
        };
        // PRIVACY: A model the user removed stays removed when the download starts on its own.
        if automatic {
            let removed = br_fetch::Selection::load(&models_dir).removed_components;
            components.retain(|c| !removed.contains(&c.id));
        }
        let claim = crate::host::models::claim_download(&ctx)?;
        br_fetch::Selection::update(&models_dir, |sel| {
            for c in &components {
                sel.removed_components.remove(&c.id);
            }
            if head_only {
                return;
            }
            let filter = br_contracts::nsfw::FILTER_COMPONENT;
            sel.set_wanted_if_absent(&models_dir, &catalog, filter, self.filter_wanted_now(&live_settings));
            if variants {
                for c in &components {
                    sel.include(&catalog, &c.id, None);
                }
                return;
            }
            if target.eq_ignore_ascii_case("needed") {
                for id in needed_ids.iter().filter(|id| !crate::host::models::put_off(&needed_list, id)) {
                    let files: Vec<String> = needed_list
                        .components
                        .get(id)
                        .map(|s| s.iter().cloned().collect())
                        .unwrap_or_default();
                    let whole =
                        files.is_empty() || !models_dir.join(id).join("manifest.json").is_file();
                    sel.include(&catalog, id, if whole { None } else { Some(&files) });
                }
            } else if target.eq_ignore_ascii_case("audio") {
                for id in &audio_ids {
                    sel.include(&catalog, id, None);
                }
            } else if catalog.component(target).is_some() {
                sel.include(&catalog, target, None);
            }
            if !target.eq_ignore_ascii_case("needed")
                || needed_ids.iter().any(|id| crate::host::models::put_off(&needed_list, id))
            {
                self.keep_measured_files(sel, &models_dir, &catalog, &live_settings);
            }
        })
        .map_err(|e| AgentError::Other(format!("selection.json: {e}")))?;
        if let Err(e) = br_contracts::ModelFileList::update(&DataPaths::models_used(&self.opt.home), |used| {
            let before = used.components.len();
            used.components.retain(|id, _| !components.iter().any(|c| c.id == *id));
            used.components.len() != before
        }) {
            AgentLog::warn(&format!("models-used.json: {e}"));
        }
        let mut held_done: Option<ModelsProgress> = None;
        let res = {
            let mut relay = |p: ModelsProgress| {
                if p.phase == "done" {
                    held_done = Some(p);
                } else {
                    emit(p);
                }
            };
            crate::host::models::download_claimed(&ctx, target, &components, claim, &mut relay, ct, || {
                if let Some(ref hook) = *self
                    .on_worker_restart_for_test
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                {
                    hook("models");
                }
                self.supervisor.request_restart("models");
            })
        };
        if target.eq_ignore_ascii_case("needed")
            && crate::host::models::needed_models(&models_dir, &catalog, &needed_list).is_empty()
        {
            let _ = br_contracts::ModelFileList::update(&needed_path, |l| !std::mem::take(l).is_empty());
        }
        if held_done.is_some() {
            self.updater.metered().models_changed();
            self.settle_models_later(&models_dir, &catalog);
            self.tell_setup_model_mode(&models_dir, &catalog, lite_edition, target);
        }
        if res.is_ok()
            && held_done.is_some()
            && let Some(after) = level_after
        {
            self.raise_filter_level(after, filter_seq, &models_dir, &catalog);
        }
        if res.is_ok() {
            if ["lite", "full"].iter().any(|t| target.eq_ignore_ascii_case(t)) {
                self.prune_stale_models();
            } else if target.eq_ignore_ascii_case("ocr")
                && self.measured_kinds(&models_dir).iter().any(|k| k == br_contracts::model_pick::KIND_OCR)
            {
                let cur = self.core.settings().current();
                let keep = self.ocr_keep(&models_dir, &cur);
                if let Err(e) = br_fetch::Selection::update(&models_dir, |sel| {
                    sel.keep_only_in("ocr", &br_contracts::ocr_models::choice_files(), &keep);
                }) {
                    AgentLog::warn(&format!("models: saving selection.json failed: {e}"));
                }
                self.tidy_models(&models_dir, &catalog);
            } else if target.eq_ignore_ascii_case("ner")
                && self.measured_kinds(&models_dir).iter().any(|k| k == br_contracts::model_pick::KIND_NER)
            {
                let cur = self.core.settings().current();
                let keep = self.ner_keep(&models_dir, &catalog, &cur);
                if let Err(e) = br_fetch::Selection::update(&models_dir, |sel| {
                    sel.keep_only_in("ner", &br_contracts::ner_models::choice_files(), &keep);
                }) {
                    AgentLog::warn(&format!("models: saving selection.json failed: {e}"));
                }
                self.tidy_models(&models_dir, &catalog);
            } else if (target.eq_ignore_ascii_case(br_contracts::embedding_models::COMPONENT_FULL)
                || target.eq_ignore_ascii_case(br_contracts::embedding_models::COMPONENT_LITE))
                && self
                    .measured_kinds(&models_dir)
                    .iter()
                    .any(|k| k == br_contracts::model_pick::KIND_EMBEDDER)
            {
                let cur = self.core.settings().current();
                let lite = target.eq_ignore_ascii_case(br_contracts::embedding_models::COMPONENT_LITE);
                if let Some((cid, ref keep)) =
                    self.embedding_keep(&models_dir, &catalog, &cur, lite)
                {
                    if let Err(e) = br_fetch::Selection::update(&models_dir, |sel| {
                        sel.keep_only_in(
                            cid,
                            &br_contracts::embedding_models::choice_files(lite),
                            keep,
                        );
                    }) {
                        AgentLog::warn(&format!("models: saving selection.json failed: {e}"));
                    }
                    self.tidy_models(&models_dir, &catalog);
                }
            }
            if target.eq_ignore_ascii_case("full") {
                self.queue_vectorless_screens_in_full();
            }
        }
        if let Some(p) = held_done {
            emit(p);
        }
        self.audio_models_checked_at.store(i64::MIN, Ordering::Release);
        res?;
        self.refresh_ocr_installed();
        Ok(())
    }

    pub(super) fn raise_filter_level(
        &self,
        after: br_contracts::nsfw::LevelAfter<'_>,
        seq: u64,
        models_dir: &std::path::Path,
        catalog: &br_fetch::Catalog,
    ) {
        let filter = br_contracts::nsfw::FILTER_COMPONENT;
        if !models_dir.join(filter).join("manifest.json").is_file() {
            return;
        }
        let _ = br_fetch::Selection::update(models_dir, |sel| {
            sel.set_wanted_if_absent(models_dir, catalog, filter, true);
        });
        let level = after.level;
        let now = self.core.settings().current();
        let same = self.filter_choice_seq.load(Ordering::Acquire) == seq && Self::still_chosen(after, &now);
        // PRIVACY: Only a stronger check is set here; a weaker one needs the user's confirmation.
        let stronger = !now.privacy.nsfw_filter
            || br_contracts::nsfw::level_rank(level) > br_contracts::nsfw::level_rank(&now.privacy.nsfw_level);
        if !same || !stronger {
            AgentLog::info("models: the filter level changed during the download and stays as it is");
            return;
        }
        let partial = serde_json::json!({"privacy": {"nsfwFilter": true, "nsfwLevel": level}});
        match self.core.settings().try_update(&partial) {
            None => AgentLog::info(&format!("models: explicit-image filter level is now {level}")),
            Some(e) => AgentLog::warn(&format!("models: the filter level could not be saved: {e}")),
        }
    }

    pub(super) fn still_chosen(after: br_contracts::nsfw::LevelAfter<'_>, now: &Settings) -> bool {
        after.chosen_at == br_contracts::nsfw::filter_state(&now.privacy)
    }

    #[doc(hidden)]
    pub fn sync_filter_selection_for_test(&self) {
        self.sync_filter_selection(true);
        self.record_settings_needs(&self.core.settings().effective());
    }
}
