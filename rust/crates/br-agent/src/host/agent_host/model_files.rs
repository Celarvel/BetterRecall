// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Which model files are kept, chosen and deleted.

use super::*;

impl AgentHost {
    pub(super) fn record_settings_needs(&self, s: &Settings) {
        let Some(needs) = self.settings_needs_now(s) else {
            return;
        };
        let path = DataPaths::models_needed(&self.opt.home);
        for (id, files) in &needs.components {
            let files: Vec<&str> = files.iter().map(String::as_str).collect();
            if let Err(e) = br_contracts::ModelFileList::record(&path, id, &files) {
                AgentLog::warn(&format!("models-needed.json: {e}"));
                return;
            }
        }
    }

    pub(super) fn ocr_keep(&self, models_dir: &std::path::Path, s: &Settings) -> Vec<&'static str> {
        let (intel_npu, intel_gpu) = Self::intel_npu_gpu();
        let lite = s.inference.edition.trim() == "lite";
        let wanted = br_contracts::ocr_models::wanted_files(
            &s.ocr.model,
            &s.ocr.precision,
            &s.ocr.device,
            lite,
            intel_npu,
            intel_gpu,
        );
        let dir = models_dir.join("ocr");
        let used = br_contracts::ModelFileList::load(&DataPaths::models_used(&self.opt.home));
        let loaded = used.components.get("ocr");
        let any_wanted_loaded = |l: &std::collections::BTreeSet<String>| {
            l.is_empty() || wanted.iter().any(|w| !br_contracts::ocr_models::DICTS.contains(w) && l.contains(*w))
        };
        let mut keep = br_contracts::ocr_models::keep_files(&s.ocr.model, lite, &wanted, |f| {
            let rec_wanted = wanted.contains(&f) && !br_contracts::ocr_models::DICTS.contains(&f);
            dir.join(f).is_file() && (!rec_wanted || loaded.is_some_and(any_wanted_loaded))
        });
        for f in br_contracts::ocr_models::choice_files() {
            let in_use = loaded.is_some_and(|l| l.contains(f));
            if in_use && dir.join(f).is_file() && !keep.contains(&f) {
                keep.push(f);
            }
        }
        keep
    }

    pub(super) fn ocr_manifest_present(&self, s: &Settings) -> bool {
        DataPaths::models_dir(&self.opt.home, s)
            .join("ocr")
            .join("manifest.json")
            .is_file()
    }

    pub(super) fn scan_installed_ocr(ocr_dir: &std::path::Path) -> (Vec<String>, Vec<String>) {
        let mut models = Vec::new();
        let mut precisions = Vec::new();
        for m in [
            br_contracts::ocr_models::OcrModel::Lite,
            br_contracts::ocr_models::OcrModel::Medium,
        ] {
            if m.precisions().iter().any(|&p| ocr_dir.join(m.file(p)).is_file()) {
                models.push(m.as_str().to_string());
            }
        }
        for p in [
            br_contracts::ocr_models::OcrPrecision::Int8,
            br_contracts::ocr_models::OcrPrecision::Fp16,
            br_contracts::ocr_models::OcrPrecision::Fp32,
        ] {
            let has_p = [
                br_contracts::ocr_models::OcrModel::Lite,
                br_contracts::ocr_models::OcrModel::Medium,
            ]
            .iter()
            .any(|m| ocr_dir.join(m.file(p)).is_file());
            if has_p {
                precisions.push(p.as_str().to_string());
            }
        }
        (models, precisions)
    }

    pub(super) fn refresh_ocr_installed(&self) {
        let s = self.core.settings().current();
        let ocr_dir = DataPaths::models_dir(&self.opt.home, &s).join("ocr");
        let present = ocr_dir.join("manifest.json").is_file();
        if let Some(kp) = self.keyframes() {
            kp.set_ocr_installed(present);
        }
        let (installed_ocr, installed_ocr_precisions) = Self::scan_installed_ocr(&ocr_dir);
        let mut ctx = self.core.settings().perf_context();
        ctx.installed_ocr = installed_ocr;
        ctx.installed_ocr_precisions = installed_ocr_precisions;
        if self.core.settings().set_perf_context(ctx)
            && let Some(me) = self
                .weak_self
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .upgrade()
        {
            me.reapply_settings();
        }
    }

    pub fn apply_ocr_choice(&self) {
        self.apply_model_choice(true, true);
    }

    pub(super) fn apply_model_choice(&self, ocr_by_user: bool, set_by_user: bool) {
        let gate = self
            .ocr_choice_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Ok((catalog, _)) = self.effective_catalog() else {
            return;
        };
        let s = self.core.settings().current();
        let models_dir = DataPaths::models_dir(&self.opt.home, &s);
        let keep = self.ocr_keep(&models_dir, &s);
        if s.inference.embedding_model.trim() == "siglip2"
            && let Err(e) = br_fetch::Selection::update(&models_dir, |sel| {
                sel.include(&catalog, br_fetch::selection::SIGLIP, None);
            })
        {
            AgentLog::warn(&format!("models: saving selection.json failed: {e}"));
            return;
        }
        AgentLog::info(&format!("model choice: ocr uses {}", keep.join(", ")));
        self.tidy_models(&models_dir, &catalog);
        let ocr_dir = models_dir.join("ocr");
        let missing: Vec<&str> =
            keep.iter().copied().filter(|f| !ocr_dir.join(f).is_file()).collect();
        if ocr_by_user || missing.is_empty() {
            self.updater.metered().set_user_started("ocr", !missing.is_empty());
        }
        let set_pending = self.is_edition_set_pending();
        if set_by_user || !set_pending {
            self.updater.metered().set_user_started(EDITION_SET_TARGET, set_pending);
        }
        drop(gate);
        if !missing.is_empty() && ocr_dir.join("manifest.json").is_file() {
            if self.updater.metered().holds("ocr") {
                self.refresh_ocr_installed();
                if self.updater.metered().wait("ocr", &self.cts.token()) {
                    self.apply_model_choice(false, false);
                }
                return;
            }
            AgentLog::info(&format!("models: fetching chosen OCR files: {}", missing.join(", ")));
            match self.models_download_to_end("ocr") {
                Ok(()) => {
                    self.updater.metered().set_user_started("ocr", false);
                    AgentLog::info("models: chosen OCR files fetched");
                }
                Err(ref e) if stopped_metered(e) => return self.apply_model_choice(false, false),
                Err(ref e) if stopped_by_user(e) => return self.refresh_ocr_installed(),
                Err(e) => {
                    self.updater.metered().set_user_started("ocr", false);
                    AgentLog::warn(&format!("models: chosen OCR files not fetched: {e}"));
                }
            }
        }
        if let Some(target) = self.edition_download_target() {
            self.refresh_ocr_installed();
            self.download_edition_set(target);
        }
        self.refresh_ocr_installed();
    }

    pub(super) fn tidy_models(&self, models_dir: &std::path::Path, catalog: &br_fetch::Catalog) {
        if self.models_downloading.load(Ordering::Acquire) {
            return;
        }
        let sel = br_fetch::Selection::load(models_dir);
        let old = br_fetch::remove_old_models(models_dir, catalog, true).unwrap_or_default();
        let unwanted =
            br_fetch::prune_unwanted(models_dir, catalog, &sel, true).unwrap_or_default();
        if old.is_empty() && unwanted.is_empty() {
            return;
        }
        let _hold = self.supervisor.hold_stopped();
        let _lock = match br_fetch::ModelsDirLock::try_acquire(models_dir) {
            Ok(Some(l)) => l,
            Ok(None) => {
                AgentLog::info("models: folder busy, tidying at the next start");
                return;
            }
            Err(e) => {
                AgentLog::warn(&format!("models: folder lock failed: {e}"));
                return;
            }
        };
        match br_fetch::remove_old_models(models_dir, catalog, false) {
            Ok(v) if !v.is_empty() => {
                AgentLog::info(&format!(
                    "models: removed from earlier versions: {}",
                    v.join(", ")
                ));
            }
            Ok(_) => {}
            Err(e) => AgentLog::warn(&format!("models: removing old models failed: {e}")),
        }
        match br_fetch::prune_unwanted(models_dir, catalog, &sel, false) {
            Ok(v) if !v.is_empty() => {
                AgentLog::info(&format!(
                    "models: removed what this PC does not use: {}",
                    v.join(", ")
                ));
            }
            Ok(_) => {}
            Err(e) => AgentLog::warn(&format!("models: pruning failed: {e}")),
        }
        drop(_lock);
        drop(_hold);
        self.refresh_ocr_installed();
    }

    pub(super) fn remove_models_held(
        &self,
        models_dir: &std::path::Path,
        catalog: &br_fetch::Catalog,
        ids: &[&str],
    ) -> Result<(), String> {
        let _hold = self.supervisor.hold_stopped();
        let _lock = match br_fetch::ModelsDirLock::try_acquire(models_dir) {
            Ok(Some(l)) => l,
            Ok(None) => return Err("the models folder is busy".to_string()),
            Err(e) => return Err(format!("models folder lock failed: {e}")),
        };
        let out = br_fetch::remove_components_from_catalog(models_dir, catalog, ids)
            .map_err(|e| e.to_string());
        self.refresh_ocr_installed();
        out
    }

    pub(super) fn effective_catalog(&self) -> Result<(br_fetch::Catalog, bool), AgentError> {
        if let Some(cat) = self
            .catalog_for_test
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            return Ok((cat, true));
        }
        br_fetch::Catalog::embedded()
            .map(|c| (c, false))
            .map_err(|e| AgentError::Other(e.to_string()))
    }
}
