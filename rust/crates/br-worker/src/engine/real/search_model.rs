// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Loads the search model: the placed device, or without a placement a fixed order of devices. The first one
//! that loads and answers like the processor is kept.

use super::*;

const COMPARE_TEXT: &str = "BetterRecall search model: quarterly sales spreadsheet, Tabelle mit Umsatzzahlen, bảng doanh thu.";

#[derive(Default)]
struct CpuAnswer {
    image: Vec<f32>,
    text: Vec<f32>,
}

fn is_cpu(d: &DeviceInfo) -> bool {
    d.kind == DeviceKind::Cpu
}

fn answer_of(e: &mut Embedder) -> Result<CpuAnswer, WorkerError> {
    let image = if e.has_vision() {
        e.embed_image(&RealEngine::test_image(), None)?
    } else {
        Vec::new()
    };
    let text = e.embed_text(COMPARE_TEXT, TextKind::Query)?;
    if VectorMath::has_non_finite(&image) || VectorMath::has_non_finite(&text) {
        return Err(WorkerError::DeviceFailed("output contains NaN".to_string()));
    }
    Ok(CpuAnswer { image, text })
}

impl RealState {
    pub(super) fn select_embedder(&mut self) -> Result<(), WorkerError> {
        let (primary, fallback, key) = self.models()?;
        let text_only = primary.as_ref().is_some_and(ModelManifest::is_text_only);
        let placed = self.placed_embedder(text_only)?;
        let saved = DeviceCache::read(&DataPaths::device_cache(&self.home), &key);
        if placed.is_none()
            && saved.as_ref().is_none_or(|f| f.key.as_ref() != Some(&key))
            && self.failed_devices.is_empty()
            && self.replan_model.is_none()
            && crate::hosting::prepare::run_in_helper()
        {
            return self.select_embedder();
        }
        let saved = saved.and_then(|f| f.chosen);
        let devices = match &placed {
            Some(p) => p.allowed(),
            None => self.search_devices(text_only)?,
        };
        let cpu = devices.iter().find(|d| is_cpu(d)).cloned();
        let last_model = self.replan_model.clone().or_else(|| saved.as_ref().map(|c| c.model.clone()));
        let no_stand_in = fallback.is_none() && self.s.embedding_model == "auto" && !text_only;
        let mut models: Vec<ModelManifest> = primary.into_iter().chain(fallback).collect();
        models.sort_by_key(|m| last_model.as_ref() != Some(&m.name));

        let mut errors: Vec<(String, String)> = Vec::new();
        for m in &models {
            let mut reference: Option<CpuAnswer> = None;
            for dev in &devices {
                let on_device = |c: &&DeviceChoice| c.device_id == dev.id && c.ep == dev.ep;
                let first = match self.s.embedding_precision.as_str() {
                    p @ ("fp16" | "int8") => Some(p.to_string()),
                    _ => match &placed {
                        Some(p) if p.device.as_ref().is_some_and(|d| d.id == dev.id && d.ep == dev.ep) => {
                            p.forced_precision().map(str::to_string)
                        }
                        _ => None,
                    }
                    .or_else(|| saved.as_ref().filter(on_device).and_then(|c| c.precision.clone())),
                };
                let precisions = self.search_precisions(m, dev, first.as_deref());
                for text_dev in self.text_places(m, dev, cpu.as_ref()) {
                    for precision in &precisions {
                        let started = Instant::now();
                        let res = self.try_embedder(m, dev, &text_dev, precision.as_deref(), &key, cpu.as_ref(), &mut reference);
                        let shown = precision.as_deref().map(|p| format!(" [{p}]")).unwrap_or_default();
                        match res {
                            Ok(()) => {
                                if first.is_some() && first != *precision && precision.is_some() {
                                    Log::warn(&format!(
                                        "{}: {} not usable on {}; {} is used",
                                        m.name,
                                        first.as_deref().unwrap_or(""),
                                        dev.id,
                                        precision.as_deref().unwrap_or("")
                                    ));
                                }
                                let choice = DeviceChoice {
                                    device: dev.label().to_string(),
                                    device_id: dev.id.clone(),
                                    ep: dev.ep.clone(),
                                    model: m.name.clone(),
                                    text_device_id: (text_dev.id != dev.id).then(|| text_dev.id.clone()),
                                    precision: precision.clone(),
                                };
                                Log::info(&format!(
                                    "device chosen: {} ({} {}) {}{shown}{}, load {} ms",
                                    choice.device,
                                    choice.device_id,
                                    dev.name,
                                    choice.model,
                                    choice.text_device_id.as_deref().map(|t| format!(" text on {t}")).unwrap_or_default(),
                                    started.elapsed().as_millis()
                                ));
                                self.remember_choice(&key, choice, placed.as_ref(), last_model.as_deref());
                                self.ensure_nsfw_head();
                                crate::memory::log_step("select_device");
                                crate::memory::trim_working_set("search model loaded");
                                return Ok(());
                            }
                            Err(e) => {
                                self.embedder = None;
                                let msg = match &e {
                                    WorkerError::DeviceFailed(detail) => WorkerErrors::clean(detail),
                                    other => other.wire_message(),
                                };
                                Log::warn(&format!("{} on {}{shown} failed: {msg}", m.name, dev.id));
                                errors.push((m.name.clone(), msg));
                            }
                        }
                    }
                }
            }
        }
        crate::memory::log_step("select_device");
        crate::memory::trim_working_set("no search model loaded");
        if let Some((model, _)) = errors.first()
            && errors.iter().all(|(_, e)| e.ends_with(crate::models::embedder::ABSENT_GRAPH))
        {
            return Err(WorkerError::ModelNotInstalled(model.clone()));
        }
        if no_stand_in {
            crate::models::needs::need_component(ModelCatalog::SIGLIP);
        }
        Err(WorkerError::DeviceFailed(
            errors.into_iter().next().map_or_else(|| "no device passed".to_string(), |(_, e)| e),
        ))
    }

    fn search_devices(&mut self, text_only: bool) -> Result<Vec<DeviceInfo>, WorkerError> {
        let gpu = if self.s.device == "gpu" { self.resolve_gpu() } else { None };
        if text_only {
            let list = self.text_only_devices(gpu.as_ref())?;
            return Ok(self.usable(KIND_EMBEDDER, list));
        }
        let main = self.main_backend()?;
        let main_devices = self.main_devices();
        let all_gpus = self.gpus();
        let mut pool = main_devices.clone();
        if matches!(self.s.runtime.as_str(), "directml" | "ort") {
            let ort_cpu = if main.is_openvino_backend() {
                self.cpu_ort_backend().ok().and_then(|b| b.devices().iter().find(|d| is_cpu(d)).cloned())
            } else {
                None
            };
            for d in all_gpus.iter().cloned().chain(ort_cpu) {
                if !pool.iter().any(|p| p.id == d.id && p.ep == d.ep) {
                    pool.push(d);
                }
            }
        }
        let setting = self.embedder_setting();
        let mut list = DevicePolicy::allowed_for_runtime(&self.s.runtime, &setting, &pool, gpu.as_ref(), &all_gpus);
        if list.is_empty() && self.s.runtime != "auto" {
            Log::warn(&format!(
                "runtime {} + device {} unavailable on this PC; falling back to auto",
                self.s.runtime, self.s.device
            ));
            let npu = self.has_npu();
            let auto = self.power.plan().embedder_device("auto", npu).to_string();
            list = DevicePolicy::allowed_for_runtime("auto", &auto, &main_devices, gpu.as_ref(), &all_gpus);
        }
        for d in &mut list {
            if d.ep == "DirectML"
                && let Some(g) = all_gpus.iter().find(|g| g.id == d.id)
            {
                *d = g.clone();
            }
        }
        Ok(self.usable(KIND_EMBEDDER, list))
    }

    fn search_precisions(&mut self, m: &ModelManifest, dev: &DeviceInfo, first: Option<&str>) -> Vec<Option<String>> {
        if !m.has_precisions() {
            return vec![None];
        }
        if let Some(p) = first.filter(|p| !m.precision_present(p)) {
            let missing: Vec<String> = m
                .text
                .iter()
                .map(|t| t.file.as_str())
                .chain(m.vision.iter().map(|v| v.file.as_str()))
                .map(|f| br_contracts::embedding_models::precision_file(f, p))
                .filter(|f| m.is_absent(f))
                .collect();
            if !missing.is_empty() {
                let refs: Vec<&str> = missing.iter().map(String::as_str).collect();
                crate::models::needs::need(m, &refs);
            }
        }
        let mut list = m.available_precisions();
        if list.is_empty() {
            list = m.precisions.clone();
        }
        let usual = if is_cpu(dev) || self.s.lite_edition { "int8" } else { "fp16" };
        list.sort_by_key(|p| (Some(p.as_str()) != first, p != usual));
        list.retain(|p| self.precision_allowed_on(dev, p));
        list.into_iter().map(Some).collect()
    }

    fn text_places(&mut self, m: &ModelManifest, dev: &DeviceInfo, cpu: Option<&DeviceInfo>) -> Vec<DeviceInfo> {
        let mut list = vec![dev.clone()];
        let splits = m.vision.iter().any(|v| v.fusion.as_ref().is_some_and(|f| f.inputs_embeds.is_some()));
        if let Some(c) = cpu.filter(|_| splits && !is_cpu(dev))
            && let (Ok(a), Ok(b)) = (self.backend_for(dev), self.backend_for(c))
            && Arc::ptr_eq(&a, &b)
        {
            list.push(c.clone());
        }
        list
    }

    fn open_embedder(
        &mut self,
        m: &ModelManifest,
        dev: &DeviceInfo,
        text_dev: &DeviceInfo,
        precision: Option<&str>,
        key: &DeviceCacheKey,
    ) -> Result<Embedder, WorkerError> {
        let backend = self.embedder_backend(dev, m.is_text_only(), precision)?;
        let copies = self.compiled_dir(m, key);
        let mut e = Embedder::with_precision(
            backend,
            dev.clone(),
            m.clone(),
            self.s.image_tokens,
            Some(copies),
            Some(text_dev.clone()),
            precision.map(str::to_string),
        )?;
        e.load_all(true, true)?;
        Ok(e)
    }

    // PRIVACY: the filter head reads these vectors, so a device whose answers were never checked against the processor is not used.
    #[allow(clippy::too_many_arguments)]
    fn try_embedder(
        &mut self,
        m: &ModelManifest,
        dev: &DeviceInfo,
        text_dev: &DeviceInfo,
        precision: Option<&str>,
        key: &DeviceCacheKey,
        cpu: Option<&DeviceInfo>,
        reference: &mut Option<CpuAnswer>,
    ) -> Result<(), WorkerError> {
        self.embedder = Some(self.open_embedder(m, dev, text_dev, precision, key)?);
        if is_cpu(dev) || self.has_known_answer(KIND_EMBEDDER) {
            return Ok(());
        }
        let got = self.embedder.as_mut().map(answer_of).transpose()?.unwrap_or_default();
        if reference.is_none() {
            let c = cpu.ok_or_else(|| WorkerError::DeviceFailed("no CPU to check against".to_string()))?;
            let p = if m.has_precisions() && m.precision_present("fp16") { Some("fp16") } else { precision };
            *reference = Some(answer_of(&mut self.open_embedder(m, c, c, p, key)?)?);
        }
        let Some(want) = reference.as_ref() else {
            return Err(WorkerError::DeviceFailed("no CPU reference".to_string()));
        };
        let cosine = |a: &[f32], b: &[f32]| VectorMath::cosine(a, b).unwrap_or(f64::NAN);
        let image = if got.image.is_empty() { 1.0 } else { cosine(&got.image, &want.image) };
        let text = cosine(&got.text, &want.text);
        let min = if m.has_precisions() { DevicePolicy::PRECISION_MIN_COSINE } else { DevicePolicy::MIN_COSINE };
        if image >= min && text >= min {
            Log::info(&format!("{} on {}: agrees with the processor ({:.4})", m.name, dev.id, image.min(text)));
            return Ok(());
        }
        Err(WorkerError::DeviceFailed(format!("cosine {:.4} below {min}", image.min(text))))
    }

    fn remember_choice(
        &mut self,
        key: &DeviceCacheKey,
        choice: DeviceChoice,
        placed: Option<&placed::PlacedEmbedder>,
        last_model: Option<&str>,
    ) {
        let switched = last_model.is_some_and(|m| m != choice.model);
        if switched {
            Log::warn(&format!("search model changed: {} -> {}", last_model.unwrap_or(""), choice.model));
        }
        let as_wanted = self.failed_devices.is_empty() && placed.is_none_or(|p| p.is_choice(&choice));
        let path = DataPaths::device_cache(&self.home);
        let known = DeviceCache::read(&path, key).is_some_and(|f| f.key.as_ref() == Some(key) && f.chosen.as_ref() == Some(&choice));
        if (as_wanted || switched) && !known {
            let file = DeviceCacheFile {
                key: Some(key.clone()),
                chosen: Some(choice.clone()),
                written_utc: Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true),
            };
            if let Err(e) = DeviceCache::write(&path, &file) {
                Log::warn(&format!("device.json write failed: {}", e.kind()));
            }
        }
        if self.replan_model.is_some() {
            self.replan_model = Some(choice.model.clone());
        }
        self.choice = Some(choice);
    }
}
