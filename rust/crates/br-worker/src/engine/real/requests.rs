// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! The requests the worker answers.

use br_contracts::model_pick::KIND_WHISPER;

use super::*;

impl IWorkerEngine for RealEngine {
    fn fallbacks(&self) -> Option<br_contracts::WorkerFallbacks> {
        let st = self.state.lock().expect("real engine lock");
        Some(br_contracts::WorkerFallbacks {
            generation: st.fallback_gen,
            active: crate::hosting::hardening::failed_protections()
                .into_iter()
                .chain(st.fallbacks.values().cloned())
                .collect(),
        })
    }

    fn set_placement(&self, placement: &br_contracts::Placement) -> Result<(), WorkerError> {
        self.state.lock().expect("real engine lock").apply_placement(placement);
        self.start_moves();
        Ok(())
    }

    fn placement_report(&self, with_runs: bool) -> Option<br_contracts::PlacementReport> {
        Some(self.state.lock().expect("real engine lock").placement_report(with_runs))
    }

    fn hello(&self, dim: i32) -> Result<WorkerHello, WorkerError> {
        let mut st = self.state.lock().expect("real engine lock");
        let missing = st.missing();
        let backend_ep = match st.main_backend() {
            Ok(b) if b.name() == "OpenVINO" => "OpenVINO".to_string(),
            Ok(_) => "CPU".to_string(),
            Err(_) => "CPU".to_string(),
        };
        let steps = if st.preload_started {
            Vec::new()
        } else {
            st.preload_started = true;
            let windows_reads = st.ocr_prefers_windows() && {
                match st.ensure_windows_ocr() {
                    Ok(()) => true,
                    Err(e) => {
                        st.win_ocr_missing = true;
                        Log::info(&format!(
                            "ocr: Windows OCR cannot read for power ({}): BetterRecall OCR reads",
                            e.wire_message()
                        ));
                        false
                    }
                }
            };
            st.paddle_deferred = windows_reads;
            let image_off = st.image_models_off();
            st.preload_plan(&missing, windows_reads, image_off)
        };
        for &step in &steps {
            st.preload.set(step, true);
        }
        if st.s.ocr_enabled
            && st.s.ocr_engine == "windows"
            && let Err(e) = st.ensure_windows_ocr()
        {
            Log::warn(&format!("hello: ocr not loaded: {}", e.wire_message()));
        }
        drop(st);
        if !steps.is_empty() {
            if self.background {
                let order: Vec<&str> = steps.iter().map(|s| s.name()).collect();
                Log::info(&format!("hello: loading [{}] in the background", order.join(", ")));
                self.spawn_preload(steps);
            } else {
                preload_run(&self.state, &self.loaded, &self.idle, &steps);
            }
        }

        let mut st = self.state.lock().expect("real engine lock");
        let mut device = "CPU".to_string();
        let mut ep = backend_ep;
        let mut model = br_contracts::embedding_models::MODEL_ID_BETTERRECALL_1_0.to_string();
        let mut rev = String::new();
        let mut text_revision: Option<String> = None;
        let mut index_version: Option<i32> = None;
        let mut embedding_model: Option<String> = None;
        if let (Some(c), Some(e)) = (&st.choice, &st.embedder) {
            device = c.shown_device();
            ep = c.ep.clone();
            model = e.manifest.id.clone();
            rev = e.manifest.revision.clone();
            text_revision = e.manifest.text_revision.clone();
            index_version = e.manifest.index_version;
            embedding_model = if !e.has_vision() {
                Some("text".to_string())
            } else {
                br_contracts::embedding_models::family_of_component(&e.manifest.name)
                    .map(str::to_string)
            };
        } else if st.preload.embedder {
            device = "none".to_string();
            if let Some(m) = st.expected_embedder() {
                model = m.model;
                rev = m.revision;
                text_revision = m.text_revision;
                index_version = m.index_version;
                if let Some(e) = m.ep {
                    ep = e;
                }
            }
            embedding_model = st.expected_family();
        }
        let nsfw_device = st.nsfw.as_ref().map(|g| g.device_label.clone());
        let nsfw_level = if st.s.nsfw_filter {
            let head_avail = st.head_available();
            Some(br_contracts::nsfw::effective_level(&st.s.nsfw_level, head_avail).to_string())
        } else {
            None
        };
        let nsfw_precision = st.nsfw.as_ref().map(|g| g.filter.precision.clone());
        let nsfw_head = Some(st.head_available());
        let vad = ModelCatalog::vad_path(&st.s.model_dir).is_some();
        let asr = ModelCatalog::whisper_present(&st.s.model_dir) && WhisperGenAi::runtime_present();
        let ocr_device = if !st.s.ocr_enabled {
            None
        } else if st.s.ocr_engine == "windows" || (st.ocr.is_none() && st.paddle_deferred) {
            st.win_ocr.as_ref().map(|w| format!("windows {}", w.language))
        } else {
            st.ocr
                .as_ref()
                .map(|o| format!("onnx {}", NsfwDevicePlan::label(&o.device)))
        };
        let image_embedding = (st.effective_text_only()
            || st.embedder.as_ref().is_some_and(|e| !e.has_vision()))
        .then_some(false);
        let ocr_model = if !st.s.ocr_enabled
            || st.s.ocr_engine == "windows"
            || (st.ocr.is_none() && st.paddle_deferred)
        {
            None
        } else {
            let model = st.ocr_model_in_use();
            ModelCatalog::load(&st.s.model_dir, ModelCatalog::OCR)
                .and_then(|m| m.ocr_model_id(model.manifest_model()))
        };
        Ok(WorkerHello {
            protocol: 1,
            device,
            ep,
            model,
            revision: rev,
            dim,
            asr,
            vad,
            missing,
            nsfw_device,
            ocr_device,
            image_embedding,
            ocr_model,
            text_revision,
            nsfw_level,
            nsfw_precision,
            embedding_model,
            nsfw_head,
            lanes: None,
            index_version,
        })
    }

    fn loading(&self) -> bool {
        self.state
            .lock()
            .expect("real engine lock")
            .preload
            .pending()
    }

    fn embed_image(
        &self,
        image: &ImageInput<'_>,
        nsfw_threshold: Option<f64>,
    ) -> Result<ImageEmbedding, WorkerError> {
        let _req = self.idle.begin_request();
        let nsfw = nsfw_threshold.is_some();
        let blocked = |scores| ImageEmbedding {
            vector: None,
            dropped: Some("nsfw".to_string()),
            nsfw_scores: Some(scores),
        };
        self.state.lock().expect("real engine lock").check_embed_image(nsfw)?;
        let rgb = crate::ZeroOnDrop::new(ImagePipeline::decode(image)?);
        let mut st = self.state.lock().expect("real engine lock");
        let pre_level = st.check_embed_image(nsfw)?;
        let mut scores = NsfwScores::default();
        if nsfw {
            st.refuse_if_head_missing()?;
            if br_contracts::nsfw::runs_filter(pre_level) {
                let (guard, hit) = self.run_cnn_gate(st, &rgb, &mut scores);
                st = guard;
                if hit? {
                    log_nsfw_drop(&scores, pre_level, 0, st.nsfw_precision());
                    return Ok(blocked(scores));
                }
            }
        }
        let (guard, ready) = self.embedder_ready(st, nsfw);
        st = guard;
        ready?;
        if nsfw {
            let (guard, hit) = self.cnn_gate_after_fallback(st, pre_level, &rgb, &mut scores);
            st = guard;
            if let Some(level) = hit? {
                log_nsfw_drop(&scores, level, 0, st.nsfw_precision());
                return Ok(blocked(scores));
            }
        }
        let (guard, res) = self.run_image_embedder(st, &rgb);
        st = guard;
        let (mut vector, tokens) = res?;
        if let Some(t) = nsfw_threshold {
            let head_avail = st.head_available();
            let level = br_contracts::nsfw::effective_level(&st.s.nsfw_level, head_avail);
            if matches!(level, "fast" | "strongest")
                && st.run_head_gate(&vector, tokens, t, &mut scores)?
            {
                log_nsfw_drop(&scores, level, tokens, st.nsfw_precision());
                return Ok(blocked(scores));
            }
        }
        Ok(ImageEmbedding {
            vector: Some(std::mem::take(&mut *vector)),
            dropped: None,
            nsfw_scores: nsfw_threshold.map(|_| scores),
        })
    }

    fn nsfw_check(
        &self,
        image: &ImageInput<'_>,
        threshold: f64,
    ) -> Result<NsfwVerdict, WorkerError> {
        let _req = self.idle.begin_request();
        let blocked = |scores| NsfwVerdict {
            dropped: true,
            scores: Some(scores),
        };
        let rgb = crate::ZeroOnDrop::new(ImagePipeline::decode(image)?);
        let mut st = self.state.lock().expect("real engine lock");
        let can_embed = !st.s.lite_edition
            && !st.image_models_off()
            && !ModelCatalog::text_only_for(&st.s.model_dir, st.s.lite_edition);
        if can_embed && st.preload.embedder {
            return Err(WorkerError::Loading(EMBEDDER_LOADING.to_string()));
        }
        let head_avail = can_embed && st.head_available();
        if can_embed {
            st.refuse_if_head_missing()?;
        }
        let pre_level = br_contracts::nsfw::effective_level(&st.s.nsfw_level, head_avail);
        let mut scores = NsfwScores::default();
        if br_contracts::nsfw::runs_filter(pre_level) {
            let (guard, hit) = self.run_cnn_gate(st, &rgb, &mut scores);
            st = guard;
            if hit? {
                log_nsfw_drop(&scores, pre_level, 0, st.nsfw_precision());
                return Ok(blocked(scores));
            }
        }
        if can_embed && matches!(st.s.nsfw_level.as_str(), "fast" | "strongest") {
            let (guard, ready) = self.embedder_ready(st, true);
            st = guard;
            ready?;
            let (guard, hit) = self.cnn_gate_after_fallback(st, pre_level, &rgb, &mut scores);
            st = guard;
            if let Some(level) = hit? {
                log_nsfw_drop(&scores, level, 0, st.nsfw_precision());
                return Ok(blocked(scores));
            }
            let head_avail = st.head_available();
            let level = br_contracts::nsfw::effective_level(&st.s.nsfw_level, head_avail);
            if matches!(level, "fast" | "strongest") {
                let (guard, res) = self.run_image_embedder(st, &rgb);
                st = guard;
                let (vector, tokens) = res?;
                if st.run_head_gate(&vector, tokens, threshold, &mut scores)? {
                    log_nsfw_drop(&scores, level, tokens, st.nsfw_precision());
                    return Ok(blocked(scores));
                }
            }
        }
        Ok(NsfwVerdict {
            dropped: false,
            scores: Some(scores),
        })
    }

    fn embed_text(&self, text: &str, kind: TextKind) -> Result<Vec<f32>, WorkerError> {
        let _req = self.idle.begin_request();
        let st = self.state.lock().expect("real engine lock");
        if st.preload.embedder {
            return Err(WorkerError::Loading(EMBEDDER_LOADING.to_string()));
        }
        let (st, ready) = self.embedder_ready(st, false);
        ready?;
        self.run_embedder(st, false, |emb| emb.embed_text(text, kind)).1
    }

    fn embed_words_if_loaded(&self, text: &str) -> Result<Option<Vec<f32>>, WorkerError> {
        let st = self.state.lock().expect("real engine lock");
        if st.preload.embedder {
            return Ok(None);
        }
        let st = self.wait_slot_back(st, Slot::TextTower);
        if st.embedder.is_none() {
            return Ok(None);
        }
        if text.is_empty() {
            return Ok(Some(Vec::new()));
        }
        let _req = self.idle.begin_request();
        self.run_embedder(st, false, |emb| emb.embed_text(text, TextKind::Query)).1.map(Some)
    }

    fn transcribe(
        &self,
        pcm_16k_mono: &[f32],
        _source: &str,
        language: &str,
    ) -> Result<TranscribeResult, WorkerError> {
        let _req = self.idle.begin_request();
        let started = Instant::now();
        let mut st = self.state.lock().expect("real engine lock");
        if st.vad.is_none() {
            let (_, p0) = crate::memory::process_memory_mb();
            if ModelCatalog::vad_path(&st.s.model_dir).is_some() {
                st.make_room_for(Slot::Vad);
            }
            let vad_res = (|| -> Result<SileroVad, WorkerError> {
                let vad_path = ModelCatalog::vad_path(&st.s.model_dir)
                    .ok_or_else(|| WorkerError::ModelNotInstalled(ModelCatalog::VAD.to_string()))?;
                let cpu = st.cpu_ort_backend()?;
                SileroVad::new(cpu.as_ref(), &vad_path)
            })();
            match vad_res {
                Ok(v) => {
                    st.vad = Some(v);
                    crate::memory::log_step("load_vad");
                    st.note_residency_load(Slot::Vad, p0);
                }
                Err(e) => {
                    crate::memory::log_step("load_vad");
                    return Err(e);
                }
            }
        }
        st.residency.touch(Slot::Vad, Instant::now());
        let segs = run_usage("vad", ModelCatalog::VAD, "CPU", || {
            st.vad.as_ref().expect("vad").segments(pcm_16k_mono)
        })?;
        let speech_ms = SileroVad::speech_ms(&segs);
        if !SileroVad::whisper_needed(speech_ms) {
            return Ok(TranscribeResult {
                speech: false,
                text: String::new(),
                language: if language == "auto" {
                    "und".to_string()
                } else {
                    language.to_string()
                },
                segments: Vec::new(),
                ms: started.elapsed().as_millis() as i64,
                speech_ms,
            });
        }
        if st.whisper.is_none() && self.background {
            if !ModelCatalog::whisper_present(&st.s.model_dir) {
                return Err(WorkerError::ModelNotInstalled(
                    ModelCatalog::WHISPER.to_string(),
                ));
            }
            if let Some((at, msg)) = &st.whisper_failed
                && at.elapsed() < WHISPER_RETRY_AFTER
            {
                return Err(WorkerError::DeviceFailed(msg.clone()));
            }
            let label = st.whisper_loading_label();
            if !st.preload.whisper {
                st.preload.set(PreloadStep::Whisper, true);
                Log::info("whisper: loading in the background");
                drop(st);
                self.spawn_preload(vec![PreloadStep::Whisper]);
            }
            return Err(WorkerError::Loading(label));
        }
        st.load_whisper()?;
        st.residency.touch(Slot::Whisper, Instant::now());
        let whisper_label = st
            .whisper_device
            .as_ref()
            .map_or("CPU", DeviceInfo::label);
        let whisper_comp = st
            .whisper_model
            .map_or(ModelCatalog::WHISPER, WhisperModel::component_id);
        let whisper_key = st.whisper_device.as_ref().map_or_else(|| "cpu".to_string(), DeviceGate::key);
        let Some(mut whisper) = st.whisper.take() else {
            return Err(WorkerError::Loading(st.whisper_loading_label()));
        };
        st.out.push(Slot::Whisper);
        drop(st);
        let (res, ms) = {
            let _turn = self.devices.enter(whisper_key.clone(), true);
            run_timed("whisper", whisper_comp, whisper_label, || {
                whisper.transcribe(pcm_16k_mono, language, started)
            })
        };
        let mut st = self.state.lock().expect("real engine lock");
        st.out.retain(|s| *s != Slot::Whisper);
        let first = !whisper.ran;
        whisper.ran |= res.is_ok();
        if !st.keep_returned(Slot::Whisper) {
            if res.is_err() && whisper_key != "cpu" {
                std::mem::forget(whisper);
            }
        } else if st.whisper.is_none() {
            st.whisper = Some(whisper);
        }
        let res = match res {
            Ok(mut r) => {
                st.run_failures.remove("whisper");
                st.count_run(KIND_WHISPER, ms, first, pcm_16k_mono.len() as u64 / 16);
                r.speech_ms = speech_ms;
                Ok(r)
            }
            Err(e) => {
                let devs: Vec<DeviceInfo> = st.whisper_device.clone().into_iter().collect();
                Err(st.record_failure("whisper", e, &devs))
            }
        };
        st.evict_over_budget(Slot::Whisper);
        res
    }

    fn bench(&self) -> Result<BenchResult, WorkerError> {
        self.bench_with_options(false, None)
    }

    fn bench_with_options(
        &self,
        setup: bool,
        mut on_partial: Option<&mut dyn FnMut(&BenchResult)>,
    ) -> Result<BenchResult, WorkerError> {
        let st = self.state.lock().expect("real engine lock");
        let (mut st, waited) = self
            .loaded
            .wait_timeout_while(st, Duration::from_secs(300), |st| st.preload.pending())
            .expect("real engine lock");
        if waited.timed_out() {
            Log::warn("bench skipped: models still loading");
            return Err(WorkerError::Loading("bench".to_string()));
        }
        st.placement.models.clear();
        st.embedder = None;
        st.choice = None;
        for slot in [Slot::Ocr, Slot::Nsfw, Slot::Whisper, Slot::Ner] {
            st.unload(slot);
        }
        crate::memory::log_step("drop_models_for_bench");
        crate::memory::reset_other_ops();
        crate::engine::balance::BalanceStore::defer_writes(&st.home);
        let base_mb = crate::memory::process_memory_mb().1;
        if base_mb > 0 {
            let main = st.main_devices();
            crate::engine::balance::BalanceStore::record_base(&st.home, &crate::engine::balance::store_key(&main), base_mb as f64);
        }
        st.residency.unloaded(Slot::TextTower);
        st.residency.unloaded(Slot::VisionTower);
        st.replan_model = None;
        st.pending_picks.clear();
        st.deferred_writes = Some(Vec::new());
        let res = st.select_device_with_options(true, setup, &mut |r| {
            if let Some(cb) = on_partial.as_deref_mut() {
                cb(r);
            }
        });
        let mut res = match res {
            Ok(r) => r,
            Err(e) => {
                st.deferred_writes = None;
                crate::engine::balance::BalanceStore::end_deferred(&st.home, false);
                return Err(e);
            }
        };
        let embedder_dropped = st.embedder.take().is_some();
        if embedder_dropped {
            st.residency.unloaded(Slot::TextTower);
            st.residency.unloaded(Slot::VisionTower);
            crate::memory::log_step("drop_embedder_for_model_bench");
            crate::memory::trim_working_set("drop embedder for model bench");
        }
        if res.nsfw.is_none() {
            res.nsfw = st.bench_isolated(RealState::bench_nsfw);
        }
        if res.ocr.is_none() {
            res.ocr = st.bench_isolated(RealState::bench_ocr);
        }
        if res.whisper.is_none() {
            res.whisper = st.bench_isolated(RealState::bench_whisper);
        }
        if res.ner.is_none() {
            res.ner = st.bench_isolated(RealState::bench_ner);
        }
        for write in st.deferred_writes.take().unwrap_or_default() {
            write();
        }
        crate::engine::balance::BalanceStore::end_deferred(&st.home, true);
        for (path, pick) in std::mem::take(&mut st.pending_picks) {
            if let Err(e) = br_contracts::model_pick::write_pick(&path, &pick) {
                Log::warn(&format!("{} pick write failed: {e}", pick.kind));
            }
        }
        for slot in [Slot::Ocr, Slot::Nsfw, Slot::Whisper, Slot::Ner] {
            st.unload(slot);
        }
        if embedder_dropped && let Err(e) = st.ensure_embedder() {
            Log::warn(&format!("bench: embedder not reloaded ({})", e.wire_message()));
        }
        Ok(res)
    }

    fn bench_threads(&self) -> Result<Option<CpuThreadsBench>, WorkerError> {
        let st = self.state.lock().expect("real engine lock");
        let (mut st, waited) = self
            .loaded
            .wait_timeout_while(st, Duration::from_secs(300), |st| st.preload.pending())
            .expect("real engine lock");
        if waited.timed_out() {
            Log::warn("cpu threads bench skipped: models still loading");
            return Ok(None);
        }
        st.bench_threads()
    }

    fn ocr(&self, image: &ImageInput<'_>, entities: bool) -> Result<OcrResult, WorkerError> {
        let _req = self.idle.begin_request();
        let started = Instant::now();
        let mut paddle_id = None;
        let (lines, engine) = {
            let guard = crate::ZeroOnDrop::new(ImagePipeline::decode(image)?);
            let rgb = &*guard;
            let mut st = self.state.lock().expect("real engine lock");
            let wait_until = Instant::now() + OCR_LOAD_WAIT;
            let res = loop {
                let prefer_windows = st.ocr_prefers_windows();
                let route = Self::ocr_route_for_power(
                    &st.s.ocr_engine,
                    prefer_windows,
                    st.ocr.is_some(),
                    st.preload.ocr,
                    st.windows_ocr_state(),
                );
                match route {
                    OcrRoute::Windows => {
                        st.ensure_windows_ocr()?;
                    }
                    OcrRoute::WindowsForPower => {
                        if let Err(e) = st.ensure_windows_ocr() {
                            st.win_ocr_missing = true;
                            Log::info(&format!(
                                "ocr: Windows OCR cannot read for power ({}): BetterRecall OCR reads",
                                e.wire_message()
                            ));
                            continue;
                        }
                    }
                    OcrRoute::Paddle
                        if st.paddle_deferred
                            && st.ocr.is_none()
                            && self.background
                            && st.windows_ocr_state() == Some(true) =>
                    {
                        st.paddle_deferred = false;
                        st.preload.set(PreloadStep::Ocr, true);
                        Log::info("ocr: BetterRecall OCR wanted again: loading it in the background");
                        // LOCK: release self.state before spawning background preload to avoid holding the engine lock across thread setup.
                        drop(st);
                        self.spawn_preload(vec![PreloadStep::Ocr]);
                        st = self.state.lock().expect("real engine lock");
                        continue;
                    }
                    OcrRoute::Paddle => {
                        let (guard, read) = self.paddle_read(st, rgb);
                        st = guard;
                        match read {
                            Ok(l) => {
                                paddle_id = st.paddle_model_id();
                                break Ok((l, "onnx"));
                            }
                            Err(e) if !prefer_windows && st.ocr_prefers_windows() => {
                                Log::info(&format!(
                                    "ocr: BetterRecall OCR unavailable on NPU ({}): falling back to Windows OCR",
                                    e.wire_message()
                                ));
                                continue;
                            }
                            Err(e) => break Err(e),
                        }
                    }
                    OcrRoute::WaitForPaddle => {
                        let left = wait_until.saturating_duration_since(Instant::now());
                        if left.is_zero() {
                            return Err(WorkerError::Loading(ModelCatalog::OCR.to_string()));
                        }
                        st = self
                            .loaded
                            .wait_timeout(st, left)
                            .expect("real engine lock")
                            .0;
                        continue;
                    }
                }
                let (_guard, read) = self.windows_read(st, rgb);
                break read.map(|l| (l, "windows"));
            };
            res?
        };
        let (lines, entities_missing) = if entities && !lines.is_empty() {
            let mut gate = self.ner_gate.lock().expect("ner gate lock");
            gate.apply(lines, |texts| {
                let mut st = self.state.lock().expect("real engine lock");
                st.run_ner(texts)
            })
        } else {
            (lines, false)
        };
        Ok(OcrResult {
            lines,
            engine: engine.to_string(),
            ms: round_dp(started.elapsed().as_secs_f64() * 1000.0, 2),
            entities_missing,
            model: paddle_id,
        })
    }

    fn embedder(&self) -> Option<EmbedderIdentity> {
        let st = self.state.lock().expect("real engine lock");
        let (e, c) = (st.embedder.as_ref()?, st.choice.as_ref()?);
        Some(EmbedderIdentity {
            model: e.manifest.id.clone(),
            revision: e.manifest.revision.clone(),
            index_version: e.manifest.index_version,
            device: c.shown_device(),
        })
    }
}
