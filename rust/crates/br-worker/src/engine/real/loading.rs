// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Loading of text recognition, names, sound and the filter.

use br_contracts::model_pick::KIND_WHISPER;

use super::*;

impl RealState {
    pub(super) fn load_nsfw(&mut self) -> Result<(), WorkerError> {
        if self.nsfw.is_some() {
            return Ok(());
        }
        let (_, p0) = crate::memory::process_memory_mb();
        let res = self.ensure_nsfw_inner();
        crate::memory::log_step("load_nsfw");
        if res.is_ok() {
            self.note_residency_load(Slot::Nsfw, p0);
        }
        res
    }

    pub(super) fn nsfw_cache_key(&mut self, model_hash: &str) -> Result<NsfwCacheKey, WorkerError> {
        let main = self.main_backend()?;
        Ok(NsfwCacheKey {
            runtime: main.name().to_string(),
            runtime_version: main.version().to_string(),
            npu_driver: main.npu_driver_version().to_string(),
            model_hash: model_hash.to_string(),
            setting: lite_tagged(
                amd_tagged(
                    NsfwCacheKey::setting_of(
                        &self.s.nsfw_device,
                        &self.s.nsfw_gpu_adapter,
                        &self.s.nsfw_precision,
                    ),
                    self.s.amd_experimental,
                ),
                self.s.lite_edition,
            ),
        })
    }

    pub(super) fn nsfw_candidates(&mut self, model_hash: &str) -> Result<Vec<NsfwCandidate>, WorkerError> {
        let setting = self.s.nsfw_device.clone();
        let gpu_adapter = self.s.nsfw_gpu_adapter.clone();
        let cands = self.candidates(&setting, &gpu_adapter, "nsfw", model_hash, true, true)?;
        Ok(cands
            .into_iter()
            .map(|c| NsfwCandidate {
                device: c.device,
                backend: c.backend,
                cache_dir: c.cache_dir,
                precision: c.precision,
            })
            .collect())
    }

    pub(super) fn ensure_nsfw_inner(&mut self) -> Result<(), WorkerError> {
        let m = ModelCatalog::load(&self.s.model_dir, ModelCatalog::NSFW_FILTER)
            .ok_or_else(|| WorkerError::ModelNotInstalled(ModelCatalog::NSFW_FILTER.to_string()))?;
        self.make_room_for(Slot::Nsfw);
        if self.nsfw.take().is_some() {
            crate::memory::log_step("drop_nsfw");
            crate::memory::trim_working_set("drop nsfw");
        }
        let key = self.nsfw_cache_key(&m.hash)?;
        let cache_path = DataPaths::nsfw_cache(&self.home);
        let nsfw_cands = self.nsfw_candidates(&m.hash)?;
        let placed = self.placed(br_contracts::model_pick::KIND_NSFW).is_some();
        let cached = if self.s.nsfw_precision == "auto" {
            NsfwCache::read(&cache_path, &key)
                .and_then(|f| f.chosen)
                .filter(|c| !placed || Self::is_first_choice(&nsfw_cands, c))
        } else {
            None
        };
        let bench_img = RealEngine::bench_image();
        let fp32_ref = if self.s.nsfw_precision == "auto" && cached.is_none() {
            let cpu_cand = nsfw_cands.iter().find(|c| c.device.kind == DeviceKind::Cpu);
            NsfwGate::fp32_cpu_reference(cpu_cand, &m, &bench_img)
        } else {
            None
        };
        let loaded = NsfwGate::load(
            &nsfw_cands,
            &m,
            &self.s.nsfw_precision,
            cached.as_ref(),
            &bench_img,
            fp32_ref,
        )?;
        if let Some((chosen, rows)) = loaded.probed.filter(|_| !placed) {
            let pick = self.nsfw_pick(&chosen, &m.hash);
            let f = NsfwCacheFile {
                key: Some(key),
                chosen: Some(chosen),
                rows,
                pick,
                written_utc: Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true),
            };
            if let Err(e) = NsfwCache::write(&cache_path, &f) {
                Log::warn(&format!("nsfw cache write failed: {e}"));
            }
        }
        self.record_used(&m, &[&loaded.gate.filter.file]);
        if self.s.nsfw_precision == "auto" {
            crate::models::needs::not_needed(&m);
        }
        self.nsfw = Some(loaded.gate);
        Ok(())
    }

    pub(super) fn candidates(
        &mut self,
        setting: &str,
        gpu_adapter: &str,
        tag: &str,
        model_hash: &str,
        allow_npu: bool,
        auto_discrete: bool,
    ) -> Result<Vec<BackendCandidate>, WorkerError> {
        if let Some(p) = self.placed(tag) {
            return self.placed_candidates(tag, model_hash, &p);
        }
        let mut available: Vec<DeviceInfo> = Vec::new();
        let mut backend_map: HashMap<String, Arc<dyn IInferenceBackend>> = HashMap::new();
        if matches!(setting, "auto" | "npu" | "igpu")
            && let Ok(main) = self.main_backend()
            && main.is_openvino_backend()
        {
            for d in main
                .devices()
                .iter()
                .filter(|d| d.kind != DeviceKind::Cpu && (allow_npu || d.kind != DeviceKind::Npu))
            {
                backend_map.insert(d.id.clone(), Arc::clone(&main));
                available.push(d.clone());
            }
        }
        let cpu_ort = self.cpu_ort_backend()?;
        if self.probe_dml
            && (setting == "gpu" || (setting == "auto" && auto_discrete))
            && let Some(dml) = dml_device(gpu_adapter, tag)
        {
            backend_map.insert(dml.id.clone(), Arc::clone(&cpu_ort));
            available.push(dml);
        }
        if tag == "nsfw" && setting != "cpu" {
            let amd = self.amd_devices();
            if let Some(b) = self.amd_backend() {
                for d in amd {
                    backend_map.insert(d.id.clone(), Arc::clone(&b));
                    available.push(d);
                }
            }
        }
        if matches!(tag, "ocr" | "ner") && setting != "cpu" {
            let amd = self.amd_devices();
            if !amd.is_empty()
                && let Some(b) = self.amd_backend()
            {
                let checked = (self.amd_bench_kind != Some(tag)).then(|| {
                    crate::inference::amd_checked::AmdChecked::load(&DataPaths::amd_checked(&self.home))
                });
                for d in amd {
                    if checked.as_ref().is_none_or(|c| c.passed(tag, model_hash, &d.id)) {
                        backend_map.insert(d.id.clone(), Arc::clone(&b));
                        available.push(d);
                    }
                }
            }
        }
        if let Some(cpu) = cpu_ort
            .devices()
            .iter()
            .find(|d| d.kind == DeviceKind::Cpu)
            .cloned()
        {
            backend_map.insert(cpu.id.clone(), Arc::clone(&cpu_ort));
            available.push(cpu);
        }

        let mut order = self.without_failed(&NsfwDevicePlan::order(setting, &available));
        if setting == "auto" {
            let plan = self.power.plan();
            let npu_only = match tag {
                "nsfw" => false,
                "ocr" => plan.paddle_npu_only && !self.windows_ocr_lacks_language(),
                _ => false,
            };
            order.retain(|d| {
                (!npu_only || d.kind == DeviceKind::Npu)
                    && (plan.igpu_allowed || d.kind != DeviceKind::Gpu)
            });
            if matches!(tag, "ocr" | "nsfw") {
                let main: Vec<DeviceInfo> = self
                    .main_backend()
                    .map(|b| b.devices().to_vec())
                    .unwrap_or_default();
                crate::engine::balance::order_unmeasured(&self.home, &main, &self.s, tag, &mut order);
            }
        }
        let ov_cache = if order.iter().any(|d| d.ep == "OpenVINO") {
            Some(self.openvino_copies_dir(tag, model_hash)?)
        } else {
            None
        };
        let order_log: Vec<String> = order
            .iter()
            .map(|d| format!("{} {} {}", NsfwDevicePlan::label(d), d.ep, d.id))
            .collect();
        Log::info(&format!(
            "{tag} device order ({setting}): {}",
            order_log.join(", ")
        ));

        Ok(order
            .into_iter()
            .map(|d| {
                let cache_dir = if d.ep == "OpenVINO" {
                    ov_cache.clone()
                } else {
                    None
                };
                let backend = Arc::clone(&backend_map[&d.id]);
                BackendCandidate {
                    device: d,
                    backend,
                    cache_dir,
                    precision: None,
                }
            })
            .collect())
    }

    pub(super) fn openvino_copies_dir(&mut self, tag: &str, model_hash: &str) -> Result<PathBuf, WorkerError> {
        let main = self.main_backend()?;
        let gdrv = main.gpu_driver_version();
        let drv = if gdrv.is_empty() {
            main.npu_driver_version().to_string()
        } else {
            format!("{}|gpu={gdrv}", main.npu_driver_version())
        };
        let cache_id = DeviceCacheKey {
            runtime: main.name().to_string(),
            runtime_version: main.version().to_string(),
            npu_driver: drv,
            model_hash: model_hash.to_string(),
            setting: String::new(),
            image_tokens: 0,
            policy: 0,
        }
        .compiled_id();
        Ok(DeviceCache::compiled_dir(
            &DataPaths::compiled_cache(&self.home),
            tag,
            &cache_id,
        ))
    }

    pub(super) fn ocr_language_codes(&self) -> Vec<String> {
        if !self.s.ocr_languages.eq_ignore_ascii_case("auto") && !self.s.ocr_languages.trim().is_empty() {
            return self
                .s
                .ocr_languages
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect();
        }
        let mut list = match user_profile_languages() {
            Ok(v) => v,
            Err(e) => {
                Log::warn(&format!("user profile languages: {e}"));
                Vec::new()
            }
        };
        if !list
            .iter()
            .any(|l| l.get(..2).is_some_and(|p| p.eq_ignore_ascii_case("en")))
        {
            list.push("en-US".to_string());
        }
        list
    }

    pub(super) fn ensure_windows_ocr(&mut self) -> Result<(), WorkerError> {
        if self.win_ocr.is_some() {
            return Ok(());
        }
        let codes = self.ocr_language_codes();
        let ocr = WindowsOcr::try_create(&codes)
            .ok_or_else(|| WorkerError::ModelNotInstalled(ModelCatalog::WINDOWS_OCR.to_string()))?;
        Log::info(&format!("windows ocr ready ({})", ocr.language));
        self.win_ocr = Some(ocr);
        Ok(())
    }

    pub(super) fn load_ocr(&mut self) -> Result<(), WorkerError> {
        if self.ocr.is_some() {
            return Ok(());
        }
        let (_, p0) = crate::memory::process_memory_mb();
        let saved = (
            self.s.ocr_model.clone(),
            self.s.ocr_precision.clone(),
            self.s.ocr_device.clone(),
        );
        let auto = saved.0 == "auto" || saved.1 == "auto" || saved.2 == "auto";
        let pick = if auto { self.ocr_pick() } else { None };
        let (m, p, d, used) =
            br_contracts::ocr_models::apply_pick(&saved.0, &saved.1, &saved.2, pick.as_ref());
        self.s.ocr_model = m;
        self.s.ocr_precision = p;
        self.s.ocr_device = d;
        let res = self.ensure_ocr_inner();
        if res.is_ok() {
            match pick.as_ref().filter(|_| used == br_contracts::model_pick::PickSource::Auto) {
                Some(p) => Log::info(&p.diag_line(used)),
                None => Log::info(&format!(
                    "diag pick ocr: {} {} {} - - ({})",
                    self.ocr_loaded_model.map_or("-", |m| m.as_str()),
                    self.s.ocr_precision,
                    self.s.ocr_device,
                    used.as_str()
                )),
            }
        }
        (self.s.ocr_model, self.s.ocr_precision, self.s.ocr_device) = saved;
        match &res {
            Ok(()) => {
                self.last_ocr_err = None;
                crate::memory::log_step("load_ocr");
                self.note_residency_load(Slot::Ocr, p0);
            }
            Err(e) => {
                let msg = e.to_string();
                if self.last_ocr_err.as_deref() != Some(msg.as_str()) {
                    Log::warn(&format!("ocr not loaded: {msg}"));
                    self.last_ocr_err = Some(msg);
                }
            }
        }
        res
    }

    pub(super) fn ensure_ocr_inner(&mut self) -> Result<(), WorkerError> {
        let m = ModelCatalog::load(&self.s.model_dir, ModelCatalog::OCR)
            .ok_or_else(|| WorkerError::ModelNotInstalled(ModelCatalog::OCR.to_string()))?;
        let spec = m
            .ocr
            .as_ref()
            .ok_or_else(|| WorkerError::Internal("ocr manifest lacks ocr".into()))?;
        let codes = self.ocr_language_codes();
        let lite = self.s.lite_edition;
        let chosen = OcrModel::resolve(&self.s.ocr_model, lite);
        let keep = chosen.manifest_model();
        let mut rec_all: Vec<OcrRecSpec> = spec
            .rec
            .iter()
            .filter(|r| !r.model.is_empty() && r.model == keep)
            .take(1)
            .cloned()
            .collect();
        let br_wanted = !rec_all.is_empty();
        let mut active_model = chosen;
        let mut active_rec_absent = false;
        let mut fallback_from: Option<OcrModel> = None;
        if let Some(r) = rec_all.iter_mut().find(|r| !r.model.is_empty()) {
            if let Some(f) = chosen
                .precisions()
                .iter()
                .map(|&p| chosen.file(p))
                .find(|f| m.has_file(f) && !m.is_absent(&r.dict))
            {
                r.file = f.to_string();
            } else {
                let fb_rec = chosen.fallback_order().iter().copied().find_map(|fb| {
                    let spec_fb = spec.rec.iter().find(|cand| cand.model == fb.manifest_model())?;
                    let file = fb
                        .precisions()
                        .iter()
                        .map(|&p| fb.file(p))
                        .find(|f| m.has_file(f) && !m.is_absent(&spec_fb.dict))?;
                    Some((fb, spec_fb, file))
                });
                if let Some((fb, spec_fb, file)) = fb_rec {
                    *r = spec_fb.clone();
                    r.file = file.to_string();
                    active_model = fb;
                    fallback_from = Some(fb);
                } else {
                    active_rec_absent = true;
                }
            }
        }
        let chosen_absent = fallback_from.is_some() || active_rec_absent;
        let absent: Vec<&str> = rec_all
            .iter()
            .map(|r| r.dict.as_str())
            .filter(|f| m.is_absent(f))
            .collect();
        if !absent.is_empty() {
            crate::models::needs::need(&m, &absent);
        }
        let recs: Vec<OcrRecSpec> = rec_all
            .iter()
            .filter(|r| !active_rec_absent && !m.is_absent(&r.dict))
            .cloned()
            .collect();
        if recs.is_empty() || m.is_absent(&spec.det.file) {
            if active_rec_absent {
                let setting = self.s.ocr_device.clone();
                let class = self
                    .candidates(&setting, "auto", "ocr", &m.hash, true, false)
                    .ok()
                    .and_then(|c| c.first().map(|c| ocr_device_class(&c.device)))
                    .unwrap_or(OcrDeviceClass::Cpu);
                let p = OcrPrecision::resolve(&self.s.ocr_precision, class, lite);
                crate::models::needs::need(&m, &[chosen.file(p)]);
            }
            return Err(WorkerError::ModelNotInstalled(
                ModelCatalog::OCR.to_string(),
            ));
        }
        let rec_names: Vec<&str> = recs.iter().map(|r| r.name.as_str()).collect();
        Log::info(&format!(
            "ocr languages [{}] -> recognisers [{}]",
            codes.join(", "),
            rec_names.join(", ")
        ));
        let setting = self.s.ocr_device.clone();
        let cands = self.candidates(&setting, "auto", "ocr", &m.hash, true, false)?;
        if br_wanted && chosen_absent
            && let Some(c) = cands.first()
        {
            let want = c.precision.as_deref().unwrap_or(&self.s.ocr_precision);
            let p = OcrPrecision::resolve(want, ocr_device_class(&c.device), lite);
            if fallback_from.is_some() && m.is_absent(chosen.dict()) {
                crate::models::needs::need(&m, &[chosen.file(p), chosen.dict()]);
            } else {
                crate::models::needs::need(&m, &[chosen.file(p)]);
            }
        }
        self.make_room_for(Slot::Ocr);
        match self.try_build_ocr(&m, spec, &recs[0], &cands, chosen, active_model) {
            Ok((o, npu_failed, used)) => {
                let used: Vec<&str> = used.iter().map(String::as_str).collect();
                self.record_used(&m, &used);
                if let Some(fb) = fallback_from {
                    if self.ocr_fallback_logged != Some((chosen, fb)) {
                        Log::info(&format!(
                            "ocr: {} not on disk, reading with {} until it is",
                            chosen.as_str(),
                            fb.as_str()
                        ));
                        self.ocr_fallback_logged = Some((chosen, fb));
                    }
                } else {
                    self.ocr_fallback_logged = None;
                }
                self.ocr_loaded_model = Some(active_model);
                self.ocr_precision_loaded = [OcrPrecision::Fp32, OcrPrecision::Fp16, OcrPrecision::Int8]
                    .into_iter()
                    .find(|&p| used.contains(&active_model.file(p)))
                    .map(OcrPrecision::as_str);
                self.paddle_npu_failed |= npu_failed;
                self.ocr = Some(o);
                Ok(())
            }
            Err((err, npu_failed)) => {
                self.paddle_npu_failed |= npu_failed;
                Err(err)
            }
        }
    }

    pub(super) fn try_build_ocr(
        &self,
        m: &ModelManifest,
        spec: &OcrSpec,
        rec: &OcrRecSpec,
        cands: &[BackendCandidate],
        chosen: OcrModel,
        active_model: OcrModel,
    ) -> Result<(PaddleOcr, bool, Vec<String>), (WorkerError, bool)> {
        let lite = self.s.lite_edition;
        let mut last: Option<String> = None;
        let mut npu_failed = false;
        for c in cands {
            let started = Instant::now();
            let mut rec = rec.clone();
            if !rec.model.is_empty() {
                let class = ocr_device_class(&c.device);
                let (want, pick) = if self.s.ocr_precision_best {
                    let order: &[OcrPrecision] = match class {
                        OcrDeviceClass::Cpu => &[
                            OcrPrecision::Fp32,
                            OcrPrecision::Fp16,
                            OcrPrecision::Int8,
                        ],
                        OcrDeviceClass::OpenVino | OcrDeviceClass::DirectMl => {
                            &[OcrPrecision::Fp16, OcrPrecision::Fp32]
                        }
                    };
                    (
                        order[0],
                        order
                            .iter()
                            .map(|&p| active_model.file(p))
                            .find(|f| m.has_file(f)),
                    )
                } else {
                    let setting = c.precision.as_deref().unwrap_or(&self.s.ocr_precision);
                    let want = OcrPrecision::resolve(setting, class, lite);
                    let pick = std::iter::once(want)
                        .chain(want.fallbacks())
                        .filter(|p| class == OcrDeviceClass::Cpu || !p.cpu_only())
                        .map(|p| active_model.file(p))
                        .find(|f| m.has_file(f));
                    let wanted_ok = class == OcrDeviceClass::Cpu || !want.cpu_only();
                    if active_model == chosen && pick != Some(active_model.file(want)) && wanted_ok
                    {
                        crate::models::needs::need(m, &[active_model.file(want)]);
                    }
                    (want, pick)
                };
                match pick {
                    Some(f) => rec.file = f.to_string(),
                    None => {
                        Log::info(&format!(
                            "ocr: {} {} has no file for {}; next device",
                            active_model.as_str(),
                            want.as_str(),
                            NsfwDevicePlan::label(&c.device)
                        ));
                        if c.device.kind == DeviceKind::Npu {
                            npu_failed = true;
                        }
                        continue;
                    }
                }
            }
            let used = vec![spec.det.file.clone(), rec.file.clone(), rec.dict.clone()];
            match PaddleOcr::new(
                Arc::clone(&c.backend),
                c.device.clone(),
                m,
                &rec,
                c.cache_dir.as_deref(),
                None,
            )
            .and_then(|mut o| {
                o.warm_up()?;
                Ok(o)
            }) {
                Ok(o) => {
                    let label = NsfwDevicePlan::label(&c.device);
                    Log::info(&format!(
                        "ocr on {label} ({} {}): [{}] main {}, load {} ms",
                        c.device.ep,
                        c.device.id,
                        rec.name,
                        rec.file,
                        started.elapsed().as_millis()
                    ));
                    return Ok((o, npu_failed, used));
                }
                Err(WorkerError::DeviceFailed(detail)) => {
                    let msg = WorkerErrors::clean(&detail);
                    Log::warn(&format!(
                        "ocr on {} ({} {}) failed: {msg}",
                        NsfwDevicePlan::label(&c.device),
                        c.device.ep,
                        c.device.id
                    ));
                    if c.device.kind == DeviceKind::Npu {
                        npu_failed = true;
                    }
                    last = Some(msg);
                }
                Err(e) => {
                    return Err((e, npu_failed));
                }
            }
        }
        Err((
            WorkerError::DeviceFailed(match last {
                None => "ocr has no device".to_string(),
                Some(l) => format!("ocr failed on every device ({l})"),
            }),
            npu_failed,
        ))
    }

    pub(super) fn ocr_onnx(&mut self, rgb: &RgbImage) -> Result<Vec<OcrLine>, WorkerError> {
        self.ensure_ocr()?;
        self.residency.touch(Slot::Ocr, Instant::now());
        let dev = self.ocr.as_ref().expect("ocr").device.clone();
        let dev_label = NsfwDevicePlan::label(&dev);
        let (res, ms) = run_timed("ocr", ModelCatalog::OCR, &dev_label, || {
            self.ocr.as_mut().expect("ocr").read(rgb)
        });
        match res {
            Ok(lines) => {
                self.run_failures.remove("ocr");
                let first = !std::mem::replace(&mut self.ocr.as_mut().expect("ocr").ran, true);
                self.count_run(KIND_OCR, ms, first, 0);
                Ok(lines)
            }
            Err(e) => Err(self.record_failure("ocr", e, &[dev])),
        }
    }

    pub(super) fn load_ner(&mut self) -> Result<(), WorkerError> {
        if self.ner.is_some() {
            return Ok(());
        }
        let (_, p0) = crate::memory::process_memory_mb();
        let res = self.ensure_ner_inner();
        if matches!(res, Err(WorkerError::ModelNotInstalled(_))) {
            if !self.ner_missing_noted {
                self.ner_missing_noted = true;
                Log::info("ner: model not installed; pattern redaction still runs, checked again every minute");
            }
            return res;
        }
        crate::memory::log_step("load_ner");
        if res.is_ok() {
            self.note_residency_load(Slot::Ner, p0);
        }
        res
    }

    pub(super) fn ensure_ner_inner(&mut self) -> Result<(), WorkerError> {
        let m = ModelCatalog::load(&self.s.model_dir, ModelCatalog::NER)
            .ok_or_else(|| WorkerError::ModelNotInstalled(ModelCatalog::NER.to_string()))?;
        let spec = m
            .ner
            .as_ref()
            .ok_or_else(|| WorkerError::Internal("ner manifest lacks ner".into()))?;
        if !spec.tokenizer.is_empty() && m.is_absent(&spec.tokenizer) {
            crate::models::needs::need(&m, &[spec.tokenizer.as_str()]);
            return Err(WorkerError::ModelNotInstalled(ModelCatalog::NER.to_string()));
        }
        self.make_room_for(Slot::Ner);
        let ner_pick = if self.s.ner_precision.trim() == "auto" {
            self.pick_key(&m.hash).and_then(|key| {
                br_contracts::model_pick::read_pick(
                    &DataPaths::ner_cache(&self.home),
                    br_contracts::model_pick::KIND_NER,
                    &key,
                )
            })
        } else {
            None
        };
        let (setting, cpu_file_allowed, source) = br_contracts::ner_models::apply_pick(
            &self.s.ner_precision,
            &self.s.ocr_device,
            &self.s.device,
            ner_pick.as_ref(),
        );
        let gpu_adapter = self.s.gpu_adapter.clone();
        let cands = self.candidates(&setting, &gpu_adapter, "ner", &m.hash, false, false)?;
        let had_cands = !cands.is_empty();
        let mut any_file = false;
        let mut last: Option<String> = None;
        for c in cands {
            let on_cpu = c.device.kind == DeviceKind::Cpu;
            let on_cpu = on_cpu
                && match c.precision.as_deref() {
                    Some("int8") => true,
                    Some("full") => false,
                    _ => cpu_file_allowed,
                };
            let want = if on_cpu && !spec.cpu_file.is_empty() {
                spec.cpu_file.as_str()
            } else {
                spec.file.as_str()
            };
            let pick = if on_cpu && !spec.cpu_file.is_empty() && m.has_file(&spec.cpu_file) {
                Some(spec.cpu_file.as_str())
            } else if m.has_file(&spec.file) {
                Some(spec.file.as_str())
            } else {
                None
            };
            if pick != Some(want) && !want.is_empty() {
                crate::models::needs::need(&m, &[want]);
            }
            let Some(file) = pick else {
                Log::info(&format!(
                    "ner: {want} not on disk for {}; next device",
                    NsfwDevicePlan::label(&c.device)
                ));
                continue;
            };
            any_file = true;
            let started = Instant::now();
            match PiiNer::new_with_file(
                c.backend.as_ref(),
                &c.device,
                &m,
                file,
                c.cache_dir.as_deref(),
            ) {
                Ok(n) => {
                    let label = NsfwDevicePlan::label(&c.device);
                    Log::info(&format!(
                        "ner on {label} ({} {}): {file}, load {} ms",
                        c.device.ep,
                        c.device.id,
                        started.elapsed().as_millis()
                    ));
                    let precision = br_contracts::ner_models::bench_precision(file == spec.cpu_file);
                    match ner_pick.as_ref().filter(|p| {
                        p.device == setting
                            && (p.precision.as_deref() == Some("int8")) == (precision == "int8")
                    }) {
                        Some(p) => Log::info(&p.diag_line(source)),
                        None => Log::info(&format!(
                            "diag pick ner: ner {precision} {setting} - - ({})",
                            source.as_str()
                        )),
                    }
                    if spec.tokenizer.is_empty() {
                        self.record_used(&m, &[file]);
                    } else {
                        self.record_used(&m, &[file, spec.tokenizer.as_str()]);
                    }
                    self.ner = Some(n);
                    self.ner_precision_loaded = Some(precision);
                    return Ok(());
                }
                Err(e) => {
                    let msg = match &e {
                        WorkerError::DeviceFailed(detail) => WorkerErrors::clean(detail),
                        other => other.wire_message(),
                    };
                    Log::warn(&format!(
                        "ner on {} ({} {}) failed: {msg}",
                        NsfwDevicePlan::label(&c.device),
                        c.device.ep,
                        c.device.id
                    ));
                    last = Some(msg);
                }
            }
        }
        if !any_file && had_cands {
            return Err(WorkerError::ModelNotInstalled(ModelCatalog::NER.to_string()));
        }
        Err(WorkerError::DeviceFailed(match last {
            None => "ner has no device".to_string(),
            Some(l) => format!("ner failed on every device ({l})"),
        }))
    }

    pub(super) fn load_whisper_model(&mut self) -> Result<(), WorkerError> {
        if self.whisper.is_some() {
            return Ok(());
        }
        let (_, p0) = crate::memory::process_memory_mb();
        let res = self.load_whisper_inner();
        *self.whisper_loading.lock().unwrap_or_else(|e| e.into_inner()) = None;
        crate::memory::log_step("load_whisper");
        if res.is_ok() {
            self.note_residency_load(Slot::Whisper, p0);
        }
        res
    }

    pub(super) fn load_whisper_inner(&mut self) -> Result<(), WorkerError> {
        let installed = WhisperModel::installed(&self.s.model_dir);
        if installed.is_empty() {
            return Err(WorkerError::ModelNotInstalled(
                ModelCatalog::WHISPER.to_string(),
            ));
        }
        if !WhisperGenAi::runtime_present() {
            return Err(WorkerError::DeviceFailed(
                "OpenVINO GenAI runtime not found".to_string(),
            ));
        }
        self.make_room_for(Slot::Whisper);
        let main = self.main_backend()?;
        let ov_devs = whisper_ov_devices(main.as_ref());
        let mut devices = self.without_failed(&DevicePolicy::whisper_allowed(&self.s.device, &ov_devs));
        let pick = self.whisper_pick(&installed);
        let placed = self.placed(br_contracts::model_pick::KIND_WHISPER);
        if let Some(p) = &placed {
            devices = self.placed_order(KIND_WHISPER, p, &ov_devs);
        }
        let (model, pick_dev, source) =
            br_contracts::whisper_models::apply_pick(&self.s.whisper_model, self.s.whisper_cap, pick.as_ref());
        let pick_dev = pick_dev.filter(|id| placed.is_none() || devices.first().is_some_and(|d| d.id == *id));
        if self.s.device.trim() == "auto"
            && placed.is_none()
            && let Some(id) = pick_dev.as_deref()
            && !devices.iter().any(|d| d.id == id)
            && let Some(d) = self.without_failed(&ov_devs).into_iter().find(|d| d.id == id)
        {
            devices.insert(0, d);
        }
        let pick_dev_usable = pick_dev
            .as_deref()
            .is_some_and(|id| devices.iter().any(|d| d.id == id));
        let setting = match model {
            Some(m) if source != br_contracts::model_pick::PickSource::Auto || pick_dev_usable => m,
            _ => self.s.whisper_model.clone(),
        };
        let capped: Vec<WhisperModel> = installed
            .iter()
            .copied()
            .filter(|m| {
                source == br_contracts::model_pick::PickSource::User
                    || br_contracts::whisper_models::cap_allows(self.s.whisper_cap, m.setting_name())
            })
            .collect();
        let usable = if capped.is_empty() { installed.clone() } else { capped };
        let mut attempts: Vec<(DeviceInfo, WhisperModel)> = Vec::new();
        if let Some(id) = pick_dev.as_deref()
            && let Some(dev) = devices.iter().find(|d| d.id == id)
            && let Some(wm) = WhisperModel::from_setting(&setting).filter(|m| usable.contains(m))
        {
            attempts.push((dev.clone(), wm));
        }
        for dev in &devices {
            if let Some(wm) = WhisperModel::pick(&setting, dev.kind, &usable)
                && !attempts.iter().any(|(d, m)| d.id == dev.id && *m == wm)
            {
                attempts.push((dev.clone(), wm));
            }
        }
        let _fast = FullSpeed::begin("whisper load");
        let mut last: Option<WorkerError> = None;
        for (dev, wm) in attempts {
            let comp = wm.component_id();
            let model_dir = ModelCatalog::dir(&self.s.model_dir, comp);
            let cache_dir = self.whisper_cache_dir(main.as_ref(), comp, &model_dir);
            *self.whisper_loading.lock().unwrap_or_else(|e| e.into_inner()) = Some(comp);
            match WhisperGenAi::new(&model_dir, &dev.id, Some(&cache_dir)) {
                Ok(w) => {
                    Log::info(&format!("whisper {comp} on {} ({})", dev.label(), dev.id));
                    match pick.as_ref().filter(|p| {
                        source == br_contracts::model_pick::PickSource::Auto
                            && p.class == wm.setting_name()
                            && p.device == dev.id
                    }) {
                        Some(p) => Log::info(&p.diag_line(source)),
                        None => Log::info(&format!(
                            "diag pick whisper: {} {} {} - - ({})",
                            wm.setting_name(),
                            br_contracts::whisper_models::SHIPPED_PRECISION,
                            dev.id,
                            source.as_str()
                        )),
                    }
                    self.whisper = Some(w);
                    self.whisper_device = Some(dev.clone());
                    self.whisper_model = Some(wm);
                    return Ok(());
                }
                Err(e) => {
                    Log::warn(&format!(
                        "whisper {comp} on {} ({}) failed: {}",
                        dev.label(),
                        dev.id,
                        e.wire_message()
                    ));
                    last = Some(e);
                }
            }
        }
        Err(last.unwrap_or_else(|| {
            WorkerError::DeviceFailed("Whisper failed on every device".to_string())
        }))
    }
}
