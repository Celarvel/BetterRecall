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
        let pick = br_contracts::model_pick::read_pick_of_kind(
            &DataPaths::ocr_cache(&self.opt.home),
            br_contracts::model_pick::KIND_OCR,
        );
        if let Some(files) = pick.and_then(|p| {
            br_contracts::ocr_models::pick_files(&s.ocr.model, &s.ocr.precision, &s.ocr.device, lite, &p)
        }) {
            for f in files {
                if dir.join(f).is_file() && !keep.contains(&f) {
                    keep.push(f);
                }
            }
        }
        for f in crate::host::models::ocr_pick_files(&self.opt.home, lite) {
            if dir.join(f).is_file() && !keep.contains(&f) {
                keep.push(f);
            }
        }
        keep
    }

    pub(super) fn measured_kinds(&self, models_dir: &std::path::Path) -> Vec<String> {
        crate::host::models::benchmarked_kinds(&self.opt.home, models_dir)
    }

    pub(super) fn ner_keep(
        &self,
        models_dir: &std::path::Path,
        catalog: &br_fetch::Catalog,
        s: &Settings,
    ) -> Vec<&'static str> {
        let on_cpu = br_contracts::ner_models::uses_cpu_file(
            &s.ocr.device,
            &s.inference.device,
            &s.inference.ner_precision,
        );
        let dir = models_dir.join("ner");
        let comp = catalog.component("ner");
        let on_disk = |f: &str| {
            let Some(expected) = comp
                .and_then(|c| c.files.iter().find(|cf| cf.path == f))
                .map(|cf| cf.size)
            else {
                return false;
            };
            std::fs::metadata(dir.join(f))
                .map(|m| m.is_file() && m.len() == expected)
                .unwrap_or(false)
        };
        let mut keep = br_contracts::ner_models::keep_files(on_cpu, on_disk);
        let pick = br_contracts::model_pick::read_pick_of_kind(
            &DataPaths::ner_cache(&self.opt.home),
            br_contracts::model_pick::KIND_NER,
        );
        if let Some(f) = pick.and_then(|p| br_contracts::ner_models::pick_file(&s.inference.ner_precision, &p))
            && on_disk(f)
            && !keep.contains(&f)
        {
            keep.push(f);
        }
        keep
    }

    pub(super) fn benchmarked_embedding_precision(
        &self,
        models_dir: &std::path::Path,
        comp_id: &str,
    ) -> Option<br_contracts::embedding_models::EmbeddingPrecision> {
        let cache = DataPaths::device_cache(&self.opt.home);
        let mtime = |p: &std::path::Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&cache).ok()?).ok()?;
        let entry = std::iter::once(&v)
            .chain(v["others"].as_array().into_iter().flatten())
            .find(|e| e["chosen"]["model"].as_str() == Some(comp_id))?;
        let measured_at = entry["writtenUtc"]
            .as_str()
            .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
            .map(std::time::SystemTime::from)
            .or_else(|| mtime(&cache))?;
        if measured_at < mtime(&models_dir.join(comp_id).join("manifest.json"))? {
            return None;
        }
        br_contracts::embedding_models::EmbeddingPrecision::parse(
            entry["chosen"]["precision"].as_str()?,
        )
    }

    pub(super) fn embedding_keep(
        &self,
        models_dir: &std::path::Path,
        catalog: &br_fetch::Catalog,
        s: &Settings,
        lite: bool,
    ) -> Option<(&'static str, Vec<&'static str>)> {
        let comp_id = if lite {
            br_contracts::embedding_models::COMPONENT_LITE
        } else {
            br_contracts::embedding_models::COMPONENT_FULL
        };
        let comp = catalog.component(comp_id)?;
        let has_precisions = comp.files.iter().any(|f| f.path == "text.fp16.onnx");
        if !has_precisions {
            return None;
        }
        let dir = models_dir.join(comp_id);
        let keep = br_contracts::embedding_models::keep_files(
            &s.inference.embedding_precision,
            lite,
            self.benchmarked_embedding_precision(models_dir, comp_id),
            |f| {
                comp.files
                    .iter()
                    .find(|cf| cf.path == f)
                    .is_some_and(|cf| {
                        std::fs::metadata(dir.join(f))
                            .map(|m| m.is_file() && m.len() == cf.size)
                            .unwrap_or(false)
                    })
            },
        );
        Some((comp_id, keep))
    }

    pub(super) fn keep_measured_files(
        &self,
        sel: &mut br_fetch::Selection,
        models_dir: &std::path::Path,
        catalog: &br_fetch::Catalog,
        s: &Settings,
    ) {
        let measured = self.measured_kinds(models_dir);
        let was_measured = |kind: &str| measured.iter().any(|k| k == kind);
        if was_measured(br_contracts::model_pick::KIND_OCR) {
            sel.keep_only_in(
                "ocr",
                &br_contracts::ocr_models::choice_files(),
                &self.ocr_keep(models_dir, s),
            );
        }
        if was_measured(br_contracts::model_pick::KIND_NER) {
            sel.keep_only_in(
                "ner",
                &br_contracts::ner_models::choice_files(),
                &self.ner_keep(models_dir, catalog, s),
            );
        }
        let lite = s.inference.edition.trim() == "lite";
        if was_measured(br_contracts::model_pick::KIND_EMBEDDER)
            && let Some((cid, ref files)) =
                self.embedding_keep(models_dir, catalog, s, lite)
        {
            sel.keep_only_in(
                cid,
                &br_contracts::embedding_models::choice_files(lite),
                files,
            );
        }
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
        let measured = self.measured_kinds(&models_dir);
        let was_measured = |kind: &str| measured.iter().any(|k| k == kind);
        let keep = self.ocr_keep(&models_dir, &s);
        let ner_keep = self.ner_keep(&models_dir, &catalog, &s);
        let lite = s.inference.edition.trim() == "lite";
        let emb_keep = self
            .embedding_keep(&models_dir, &catalog, &s, lite)
            .filter(|_| was_measured(br_contracts::model_pick::KIND_EMBEDDER));
        if let Err(e) = br_fetch::Selection::update(&models_dir, |sel| {
            if was_measured(br_contracts::model_pick::KIND_OCR) {
                sel.keep_only_in("ocr", &br_contracts::ocr_models::choice_files(), &keep);
            }
            if was_measured(br_contracts::model_pick::KIND_NER) {
                sel.keep_only_in("ner", &br_contracts::ner_models::choice_files(), &ner_keep);
            }
            if let Some((cid, ref files)) = emb_keep {
                sel.keep_only_in(
                    cid,
                    &br_contracts::embedding_models::choice_files(lite),
                    files,
                );
            }
            if s.inference.embedding_model.trim() == "siglip2" {
                sel.include(&catalog, br_fetch::selection::SIGLIP, None);
            }
        }) {
            AgentLog::warn(&format!("models: saving selection.json failed: {e}"));
            return;
        }
        AgentLog::info(&format!(
            "model choice: ocr keeps {}, ner keeps {}",
            keep.join(", "),
            ner_keep.join(", ")
        ));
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

    pub fn ensure_ner_choice(&self) {
        let _gate = self
            .ocr_choice_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Ok((catalog, _)) = self.effective_catalog() else {
            return;
        };
        if catalog.component("ner").is_none() {
            return;
        }
        let s = self.core.settings().current();
        let models_dir = DataPaths::models_dir(&self.opt.home, &s);
        if br_fetch::Selection::load(&models_dir)
            .exclude_files
            .contains_key("ner")
        {
            return;
        }
        if !crate::host::models::benchmarked_kinds(&self.opt.home, &models_dir)
            .iter()
            .any(|k| k == br_contracts::model_pick::KIND_NER)
        {
            return;
        }
        let ner_keep = self.ner_keep(&models_dir, &catalog, &s);
        if let Err(e) = br_fetch::Selection::update(&models_dir, |sel| {
            sel.keep_only_in("ner", &br_contracts::ner_models::choice_files(), &ner_keep);
        }) {
            AgentLog::warn(&format!("models: saving selection.json failed: {e}"));
            return;
        }
        AgentLog::info(&format!("model choice at start: ner keeps {}", ner_keep.join(", ")));
    }

    pub(super) fn prune_after_bench(&self, models_dir: &std::path::Path, catalog: &br_fetch::Catalog) {
        if self.models_downloading.load(Ordering::Acquire) {
            return;
        }
        let home = &self.opt.home;
        let measured = crate::host::models::benchmarked_kinds(home, models_dir);
        if measured.is_empty() {
            return;
        }
        let was_measured = |kind: &str| measured.iter().any(|k| k == kind);
        let device_cache = DataPaths::device_cache(home);
        let chosen = std::fs::read_to_string(&device_cache)
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .and_then(|v| v["chosen"]["model"].as_str().map(str::to_string));
        let siglip_manifest = models_dir
            .join(br_fetch::selection::SIGLIP)
            .join("manifest.json");
        let mtime = |p: &std::path::Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
        let bench_saw_siglip = match (mtime(&device_cache), mtime(&siglip_manifest)) {
            (Some(bench), Some(installed)) => bench >= installed,
            _ => true,
        };
        let chosen = chosen.filter(|_| bench_saw_siglip);
        let used = br_contracts::ModelFileList::load(&DataPaths::models_used(home));
        let cur = self.core.settings().current();
        let ocr_keep = self.ocr_keep(models_dir, &cur);
        let ner_keep = self.ner_keep(models_dir, catalog, &cur);
        let lite = cur.inference.edition.trim() == "lite";
        let emb_keep = self.embedding_keep(models_dir, catalog, &cur, lite);
        let whisper_keep = crate::host::models::whisper_keep(home, catalog);
        let res = br_fetch::Selection::update(models_dir, |sel| {
            if was_measured(br_contracts::model_pick::KIND_OCR) {
                sel.keep_only_in(
                    "ocr",
                    &br_contracts::ocr_models::choice_files(),
                    &ocr_keep,
                );
            }
            if was_measured(br_contracts::model_pick::KIND_NER) {
                sel.keep_only_in(
                    "ner",
                    &br_contracts::ner_models::choice_files(),
                    &ner_keep,
                );
            }
            if was_measured(br_contracts::model_pick::KIND_WHISPER)
                && let Some(ref keep) = whisper_keep
            {
                for c in catalog.components.iter().filter(|c| c.id.starts_with("whisper-")) {
                    if !keep.contains(&c.id) && models_dir.join(&c.id).is_dir() {
                        sel.exclude(&c.id, None);
                    }
                }
            }
            if was_measured(br_contracts::model_pick::KIND_EMBEDDER)
                && let Some((cid, ref files)) = emb_keep
            {
                sel.keep_only_in(
                    cid,
                    &br_contracts::embedding_models::choice_files(lite),
                    files,
                );
            }
            if cur.inference.embedding_model.trim() != "siglip2"
                && let Some(model) = chosen
                && !model.is_empty()
                && model != br_fetch::selection::SIGLIP
                && models_dir.join(br_fetch::selection::SIGLIP).is_dir()
            {
                sel.exclude(br_fetch::selection::SIGLIP, None);
            }
            let nsfw_want = cur.privacy.nsfw_precision.trim();
            let nsfw_pending = !was_measured(br_contracts::model_pick::KIND_NSFW)
                || matches!(nsfw_want, "fp32" | "fp16" | "int8")
                && !models_dir
                    .join(br_contracts::nsfw::FILTER_COMPONENT)
                    .join(br_contracts::nsfw::filter_file(nsfw_want))
                    .is_file();
            if !nsfw_pending {
                for id in [br_contracts::nsfw::FILTER_COMPONENT] {
                    let (Some(files), Some(comp)) = (used.components.get(id), catalog.component(id))
                    else {
                        continue;
                    };
                    if files.is_empty() {
                        continue;
                    }
                    let picked = crate::host::models::nsfw_pick_file(home);
                    let for_npu = br_contracts::nsfw::filter_file(br_contracts::nsfw::NPU_PRECISION);
                    let drop: Vec<String> = comp
                        .files
                        .iter()
                        .map(|f| f.path.clone())
                        .filter(|p| {
                            let fname = std::path::Path::new(p)
                                .file_name()
                                .and_then(|s| s.to_str())
                                .unwrap_or(p.as_str());
                            fname.starts_with("model.")
                                && p.ends_with(".onnx")
                                && !files.contains(p)
                                && fname != for_npu
                                && picked.as_deref() != Some(fname)
                                && picked.as_deref() != Some(p.as_str())
                        })
                        .collect();
                    if !drop.is_empty() {
                        sel.exclude(id, Some(&drop));
                    }
                }
            }
        });
        if let Err(e) = res {
            AgentLog::warn(&format!("models: saving selection.json failed: {e}"));
            return;
        }
        self.record_settings_needs(&self.core.settings().effective());
        self.tidy_models(models_dir, catalog);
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
