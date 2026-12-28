// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! The benchmark of every model kind.

use super::*;

impl RealState {
    pub(super) fn bench_threads(&mut self) -> Result<Option<CpuThreadsBench>, WorkerError> {
        let cpu = *CpuTopology::current();
        if cpu.hybrid() {
            Log::info("cpu threads bench: hybrid CPU, Auto uses the efficiency cores");
            return Ok(None);
        }
        let counts = CpuThreadsBench::candidates(cpu.logical);
        if counts.is_empty() {
            return Ok(None);
        }
        let (primary, fallback, _key) = self.models()?;
        let use_fallback = self
            .choice
            .as_ref()
            .is_some_and(|c| c.model == ModelCatalog::SIGLIP);
        let Some(m) = (if use_fallback {
            fallback.or(primary)
        } else {
            primary.or(fallback)
        }) else {
            return Ok(None);
        };
        let text_only = m.is_text_only();
        let precision = self
            .choice
            .as_ref()
            .and_then(|c| c.precision.clone())
            .or_else(|| m.available_precisions().into_iter().next());
        let backend = if text_only || precision.as_deref() == Some("int8") {
            self.cpu_ort_backend()?
        } else {
            self.main_backend()?
        };
        let Some(dev) = backend
            .devices()
            .iter()
            .find(|d| d.kind == DeviceKind::Cpu)
            .cloned()
        else {
            return Ok(None);
        };
        let image = RealEngine::bench_image();
        let before = cpu.session_threads();
        let mut runs: Vec<(usize, f64)> = Vec::new();
        for n in counts {
            CpuTopology::set_session_threads(n);
            let timed = (|| -> Result<f64, WorkerError> {
                let mut e = Embedder::with_precision(
                    Arc::clone(&backend),
                    dev.clone(),
                    m.clone(),
                    self.s.image_tokens,
                    None,
                    Some(dev.clone()),
                    precision.clone(),
                )?;
                e.load_all(true, true)?;
                let (_, ms) = if text_only {
                    time_fn(|| e.embed_text(BENCH_TEXT, TextKind::Query), 3)?
                } else {
                    time_fn(|| e.embed_image(&image, None), 3)?
                };
                Ok(ms)
            })();
            match timed {
                Ok(ms) => {
                    Log::info(&format!("cpu threads bench: {n} threads {ms:.1} ms"));
                    runs.push((n, ms));
                }
                Err(e) => Log::warn(&format!(
                    "cpu threads bench: {n} threads failed ({})",
                    e.wire_message()
                )),
            }
        }
        CpuTopology::set_session_threads(before);
        let Some(bench) = CpuThreadsBench::from_runs(&runs, cpu.logical) else {
            return Ok(None);
        };
        if let Err(e) = crate::hosting::cpu_topology::write_bench(&self.home, &bench) {
            Log::warn(&format!("cpu threads bench not stored: {}", e.kind()));
        }
        Log::info(&format!(
            "cpu threads bench: {} logical, recommended {}",
            bench.logical, bench.recommended
        ));
        if self.s.cpu_threads == 0 {
            let (auto_n, source) =
                cpu.resolve_threads(self.s.cpu_threads, Some(bench.recommended as usize));
            let n = br_contracts::performance::threads(self.s.cpu_threads_rule, auto_n, cpu.logical);
            CpuTopology::set_session_threads(n);
            Log::info(&CpuTopology::threads_log_line(n, source));
        }
        Ok(Some(bench))
    }

    pub(super) fn select_device(&mut self, force: bool) -> Result<BenchResult, WorkerError> {
        self.select_device_with_options(force, false, &mut |_| {})
    }

    pub(super) fn select_device_with_options(
        &mut self,
        force: bool,
        setup: bool,
        on_partial: &mut dyn FnMut(&BenchResult),
    ) -> Result<BenchResult, WorkerError> {
        let precision = self.s.embedding_precision.clone();
        let res = self.select_device_inner(force, setup, on_partial);
        self.s.embedding_precision = precision;
        crate::memory::log_step("select_device");
        crate::memory::trim_working_set("bench done");
        res
    }

    pub(super) fn select_device_inner(
        &mut self,
        force: bool,
        setup: bool,
        on_partial: &mut dyn FnMut(&BenchResult),
    ) -> Result<BenchResult, WorkerError> {
        let (primary, fallback, key) = self.models()?;
        let text_only = primary.as_ref().is_some_and(ModelManifest::is_text_only);
        let placed = if force { None } else { self.placed_embedder(text_only)? };
        let primary_name = primary
            .as_ref()
            .map_or(ModelCatalog::EMBEDDING_GEMMA.to_string(), |m| {
                m.name.clone()
            });
        let cache_path = DataPaths::device_cache(&self.home);
        let main_devs = self.main_devices();
        let budget_mb = crate::engine::balance::model_budget_mb(&self.home, &main_devs, self.s.lite_edition);
        let gpu = if self.s.device == "gpu" && placed.is_none() {
            self.resolve_gpu()
        } else {
            None
        };

        if !force
            && let Some(cached) = match &placed {
                None => DeviceCache::read(&cache_path, &key),
                Some(p) => [key.clone(), p.key(&key)]
                    .iter()
                    .filter_map(|k| DeviceCache::read(&cache_path, k))
                    .find(|f| f.chosen.as_ref().is_some_and(|c| p.is_choice(c))),
            }
            && let Some(cc) = cached.chosen
        {
            if let Some(p) = &cached.pick {
                Log::info(&p.diag_line(br_contracts::model_pick::PickSource::Auto));
            }
            let lite_devices = if let Some(p) = placed.as_ref().filter(|_| text_only) {
                p.pool.clone()
            } else if text_only {
                self.text_only_devices(gpu.as_ref())?
            } else {
                Vec::new()
            };
            let find = |st: &mut Self, id: &str| {
                if text_only {
                    lite_devices.iter().find(|d| d.id == id).cloned()
                } else {
                    st.find_device_ep(id, Some(&cc.ep))
                }
            };
            let mut dev = find(self, &cc.device_id);
            let text_dev = match cc.text_device_id.as_deref() {
                Some(tid) => find(self, tid),
                None => dev.clone(),
            };
            let m = if cc.model == ModelCatalog::SIGLIP {
                fallback.as_ref()
            } else {
                primary.as_ref()
            };
            if let Some(ref d) = dev
                && d.kind == DeviceKind::Gpu
                && let Some(ref g) = gpu
                && d.id != g.id
            {
                dev = None;
            }
            if dev
                .as_ref()
                .is_some_and(|d| self.failed_devices.contains(&d.id))
                || text_dev
                    .as_ref()
                    .is_some_and(|td| self.failed_devices.contains(&td.id))
            {
                dev = None;
            }
            if let (Some(d), Some(td), Some(manifest)) = (dev, text_dev, m) {
                let started = Instant::now();
                let compiled = self.compiled_dir(manifest, &key);
                let backend = self.embedder_backend(&d, text_only, cc.precision.as_deref())?;
                let mut e = Embedder::with_precision(
                    backend,
                    d,
                    manifest.clone(),
                    self.s.image_tokens,
                    Some(compiled),
                    Some(td),
                    cc.precision.clone(),
                )?;
                match e.load_all(true, true) {
                    Ok(()) => {
                        let ms = started.elapsed().as_millis();
                        let prec_note = cc
                            .precision
                            .as_deref()
                            .map(|p| format!(" [{p}]"))
                            .unwrap_or_default();
                        Log::info(&format!(
                            "device from cache: {} {} {}{prec_note}, load {ms} ms",
                            cc.device, cc.ep, cc.model
                        ));
                        self.embedder = Some(e);
                        self.choice = Some(cc.clone());
                        self.ensure_nsfw_head();
                        return Ok(cached.bench.unwrap_or(BenchResult {
                            chosen: cc.device,
                            devices: Vec::new(),
                            tokens: None,
                            chosen_adapter: None,
                            nsfw: None,
                            ocr: None,
                            whisper: None,
                            ner: None,
                        }));
                    }
                    Err(ex) => {
                        drop(e);
                        crate::memory::log_step("drop_cached_embedder");
                        Log::warn(&format!(
                            "cached device failed to load ({}); benchmarking again",
                            ex.wire_message()
                        ));
                    }
                }
            }
        }

        if !force
            && self.failed_devices.is_empty()
            && self.replan_model.is_none()
            && placed.is_none()
            && crate::hosting::prepare::run_in_helper()
        {
            return self.select_device_inner(force, setup, on_partial);
        }

        let main = self.main_backend()?;
        let main_devices = main.devices().to_vec();
        let main_is_ov = main.is_openvino_backend();
        let all_gpus = self.gpus();
        let ort_cpu = if main_is_ov {
            self.cpu_ort_backend()
                .ok()
                .and_then(|b| b.devices().iter().find(|d| d.kind == DeviceKind::Cpu).cloned())
        } else {
            None
        };
        let mut outcomes: Vec<BenchOutcome> = Vec::new();
        let mut keep: HashMap<OutcomeKey, Embedder> = HashMap::new();
        let mut tokens: Option<Vec<TokenRow>> = if force { Some(Vec::new()) } else { None };
        let base_allowed = if let Some(p) = &placed {
            p.allowed()
        } else if text_only {
            self.text_only_devices(gpu.as_ref())?
        } else {
            let mut pool = main_devices.clone();
            if matches!(self.s.runtime.as_str(), "directml" | "ort") {
                for g in &all_gpus {
                    if !pool.iter().any(|d| d.id == g.id && d.ep == g.ep) {
                        pool.push(g.clone());
                    }
                }
                if let Some(ref oc) = ort_cpu
                    && !pool.iter().any(|d| d.id == oc.id && d.ep == oc.ep)
                {
                    pool.push(oc.clone());
                }
            }
            let setting = self.embedder_setting();
            let picked =
                DevicePolicy::allowed_for_runtime(&self.s.runtime, &setting, &pool, gpu.as_ref(), &all_gpus);
            if picked.is_empty() && self.s.runtime != "auto" {
                Log::warn(&format!(
                    "runtime {} + device {} unavailable on this PC; falling back to auto",
                    self.s.runtime, self.s.device
                ));
                let auto_setting = {
                    let plan = self.power.plan();
                    let npu = self.has_npu();
                    plan.embedder_device("auto", npu).to_string()
                };
                DevicePolicy::allowed_for_runtime("auto", &auto_setting, &main_devices, gpu.as_ref(), &all_gpus)
            } else {
                picked
            }
        };
        let mut allowed = if force {
            base_allowed
        } else {
            self.without_failed(&base_allowed)
        };
        if !text_only && allowed.iter().any(|d| d.ep == "DirectML") {
            allowed = allowed
                .into_iter()
                .map(|d| {
                    all_gpus
                        .iter()
                        .find(|g| g.id == d.id)
                        .cloned()
                        .unwrap_or(d)
                })
                .collect();
        }
        let allowed_keys: HashSet<(String, String)> =
            allowed.iter().map(|d| (d.id.clone(), d.ep.clone())).collect();
        let keep_none: HashSet<String> = HashSet::new();
        let mut measured = if force && !text_only && !setup {
            DevicePolicy::bench_devices(&allowed, &all_gpus)
        } else {
            allowed.clone()
        };
        if force
            && !text_only
            && main_is_ov
            && let Some(ref oc) = ort_cpu
            && !measured.iter().any(|d| d.id == oc.id && d.ep == oc.ep)
        {
            measured.push(oc.clone());
        }

        let mut bal_rows: Vec<br_contracts::hw_balance::BalanceOption> = Vec::new();
        let mut fp16_cpu_ref: Option<PrecisionRef> = primary
            .as_ref()
            .and_then(|p| DeviceCache::read_fp16_ref(&cache_path, &p.hash));

        let preferred = if text_only || placed.is_some() {
            None
        } else {
            DevicePolicy::preference(&self.embedder_setting(), self.keyframes_per_second())
        };
        let stages = match &placed {
            Some(p) => {
                let mut s = vec![measured.clone()];
                if p.forced_precision().is_some() && measured.iter().any(|d| d.kind != DeviceKind::Cpu) {
                    s.push(vec![p.cpu.clone()]);
                }
                s
            }
            None => DevicePolicy::preferred_stages(&measured, preferred.filter(|_| !force).map(|p| p.kind)),
        };
        let user_precision = self.s.embedding_precision.clone();
        if let Some(ref p) = primary {
            for (i, stage) in stages.iter().enumerate() {
                if let Some(pl) = &placed {
                    if i > 0 && pl.pick(&outcomes, None).is_some_and(|o| o.device.kind != DeviceKind::Cpu) {
                        break;
                    }
                    self.s.embedding_precision = match pl.forced_precision() {
                        Some(want) if i == 0 => want.to_string(),
                        _ => user_precision.clone(),
                    };
                }
                if i > 0 && DevicePolicy::preferred_pick(&outcomes, &primary_name, preferred).is_some() {
                    break;
                }
                self.bench_model(
                    p,
                    stage,
                    &key,
                    &mut outcomes,
                    &mut keep,
                    &keep_none,
                    &mut fp16_cpu_ref,
                    &mut bal_rows,
                    &mut |partial_outcomes| {
                        let (_, partial) = Self::build_bench_result(
                            partial_outcomes,
                            &allowed_keys,
                            &primary_name,
                            None,
                            &main_devices,
                            &all_gpus,
                            None,
                            budget_mb,
                            None,
                            preferred,
                        );
                        on_partial(&partial);
                    },
                )?;
            }
        }
        let npu_primary_failed = outcomes
            .iter()
            .any(|o| o.model == primary_name && o.device.kind == DeviceKind::Npu && !o.ok);
        let primary_all_failed = primary.is_none()
            || !outcomes.iter().any(|o| {
                o.model == primary_name
                    && o.ok
                    && allowed_keys.contains(&(o.device.id.clone(), o.device.ep.clone()))
            });
        if fallback.is_none()
            && self.s.embedding_model == "auto"
            && npu_primary_failed
            && primary.as_ref().is_some_and(|p| !p.is_text_only())
        {
            crate::models::needs::need_component(ModelCatalog::SIGLIP);
        }
        self.s.embedding_precision = user_precision;
        let keep_model = self.replan_model.clone().or_else(|| {
            placed.as_ref()?;
            DeviceCache::read(&cache_path, &key)?.chosen.map(|c| c.model)
        });
        let keep_fallback = !force && keep_model.as_deref() == Some(ModelCatalog::SIGLIP);
        if let Some(ref fb) = fallback
            && ((npu_primary_failed && placed.is_none()) || primary_all_failed || keep_fallback)
        {
            let fb_devices: Vec<DeviceInfo> = if npu_primary_failed {
                allowed
                    .iter()
                    .filter(|d| matches!(d.kind, DeviceKind::Npu | DeviceKind::Cpu))
                    .cloned()
                    .collect()
            } else {
                allowed.clone()
            };
            let mut no_ref: Option<PrecisionRef> = None;
            self.bench_model(
                fb,
                &fb_devices,
                &key,
                &mut outcomes,
                &mut keep,
                &keep_none,
                &mut no_ref,
                &mut bal_rows,
                &mut |partial_outcomes| {
                    let (_, partial) = Self::build_bench_result(
                        partial_outcomes,
                        &allowed_keys,
                        &primary_name,
                        None,
                        &main_devices,
                        &all_gpus,
                        None,
                        budget_mb,
                        None,
                        preferred,
                    );
                    on_partial(&partial);
                },
            )?;
        }

        let replan_keep = if !force {
            self.replan_model.as_deref()
        } else {
            None
        };
        let bal_home = self.home.clone();
        let bal_settings = self.s.clone();
        let bal_kps = self.keyframes_per_second();
        let bal_primary = primary_name.clone();
        let bal_main = main_devices.clone();
        let balance_pick = move |c: &[BenchOutcome]| {
            crate::engine::balance::pick_embedder(&bal_home, &bal_main, &bal_settings, bal_kps, c, &bal_primary)
        };
        let forced_precision = matches!(self.s.embedding_precision.as_str(), "fp16" | "int8");
        let (chosen, mut result) = Self::build_bench_result(
            &outcomes,
            &allowed_keys,
            &primary_name,
            replan_keep,
            &main_devices,
            &all_gpus,
            None,
            budget_mb,
            (!forced_precision).then_some(&balance_pick as &BalancePickFn),
            preferred,
        );
        let chosen = match &placed {
            Some(p) => {
                let first = primary.as_ref().or(fallback.as_ref()).map(|m| m.name.as_str());
                let pick = p.pick(&outcomes, keep_model.as_deref().or(first)).cloned();
                result.chosen = pick.as_ref().map_or("none", |c| c.device.label()).to_string();
                pick
            }
            None => chosen,
        };
        let used_model = chosen.as_ref().map_or(primary_name.as_str(), |c| c.model.as_str());
        bal_rows.retain(|r| r.variant == used_model);
        crate::engine::balance::BalanceStore::record(
            &self.home,
            &crate::engine::balance::store_key(&main_devices),
            br_contracts::model_pick::KIND_EMBEDDER,
            bal_rows,
        );

        let mut chosen_embedder = chosen.as_ref().and_then(|c| keep.remove(&outcome_key(c)));
        if chosen_embedder.is_none()
            && let Some(c) = chosen.as_ref()
        {
            chosen_embedder = self.load_chosen_embedder(c, primary.as_ref(), fallback.as_ref(), &key);
        }
        drop(keep);
        crate::memory::log_step("drop_bench_embedders");

        if let (Some(tok_rows), Some(c), Some(emb)) =
            (tokens.as_mut(), chosen.as_ref(), chosen_embedder.as_mut())
        {
            bench_budgets(emb, c, tok_rows);
        }

        result.tokens = tokens
            .map(|rows| {
                rows.into_iter()
                    .filter(|t| chosen.as_ref().is_some_and(|c| c.model == t.model))
                    .map(|t| t.row)
                    .collect::<Vec<_>>()
            })
            .filter(|v| !v.is_empty());

        let Some(chosen) = chosen else {
            let why = outcomes
                .iter()
                .find_map(|o| o.error.clone())
                .unwrap_or_else(|| "no device passed".to_string());
            if !outcomes.is_empty()
                && outcomes.iter().all(|o| {
                    o.error
                        .as_deref()
                        .is_some_and(|e| e.ends_with(crate::models::embedder::ABSENT_GRAPH))
                })
            {
                let model = outcomes
                    .first()
                    .map(|o| o.model.clone())
                    .unwrap_or_default();
                return Err(WorkerError::ModelNotInstalled(model));
            }
            return Err(WorkerError::DeviceFailed(why));
        };
        let Some(chosen_embedder) = chosen_embedder else {
            return Err(WorkerError::DeviceFailed(format!(
                "{}: the chosen device {} did not load after the bench",
                chosen.model,
                chosen.device.label()
            )));
        };
        let new_choice = DeviceChoice {
            device: chosen.device.label().to_string(),
            device_id: chosen.device.id.clone(),
            ep: chosen.device.ep.clone(),
            model: chosen.model.clone(),
            text_device_id: if chosen.split() {
                chosen.text_device.as_ref().map(|d| d.id.clone())
            } else {
                None
            },
            precision: chosen.precision.clone(),
        };
        if force {
            self.failed_devices.remove(&new_choice.device_id);
            if let Some(ref tid) = new_choice.text_device_id {
                self.failed_devices.remove(tid);
            }
            self.sync_device_fallbacks();
        }
        let model_switched = !force
            && self
                .replan_model
                .as_ref()
                .is_some_and(|was| was != &new_choice.model);
        if model_switched {
            Log::warn(&format!(
                "replan switched the embedding model {} -> {}; device.json keeps it",
                self.replan_model.as_deref().unwrap_or(""),
                new_choice.model
            ));
        }
        let key = match &placed {
            Some(p) => p.key(&key),
            None => key,
        };
        if force
            || (self.failed_devices.is_empty() && placed.as_ref().is_none_or(|p| p.is_choice(&new_choice)))
            || model_switched
        {
            let pick = self.embedder_pick(&new_choice, &result, &key.model_hash);
            if let Some(p) = &pick {
                Log::info(&p.diag_line(br_contracts::model_pick::PickSource::Auto));
            }
            let file = DeviceCacheFile {
                key: Some(key),
                chosen: Some(new_choice.clone()),
                bench: Some(result.clone()),
                fp16_cpu_ref,
                pick,
                written_utc: Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true),
                others: Vec::new(),
            };
            let path = cache_path.clone();
            self.write_or_defer(Box::new(move || {
                if let Err(e) = DeviceCache::write(&path, &file) {
                    Log::warn(&format!("device cache write failed: {e}"));
                }
            }));
        }
        if model_switched {
            self.replan_model = Some(new_choice.model.clone());
        }
        let text_note = new_choice
            .text_device_id
            .as_deref()
            .map(|t| format!(" text on {t}"))
            .unwrap_or_default();
        Log::info(&format!(
            "device chosen: {} ({} {}) {}{}",
            new_choice.device,
            new_choice.device_id,
            chosen.device.name,
            new_choice.model,
            text_note
        ));
        self.embedder = Some(chosen_embedder);
        self.choice = Some(new_choice);
        self.ensure_nsfw_head();
        Ok(result)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn build_bench_result(
        outcomes: &[BenchOutcome],
        allowed_keys: &HashSet<(String, String)>,
        primary_name: &str,
        replan_keep: Option<&str>,
        main_devices: &[DeviceInfo],
        all_gpus: &[DeviceInfo],
        tokens: Option<Vec<TokenRow>>,
        budget_mb: f64,
        balanced: Option<&BalancePickFn>,
        preferred: Option<DevicePreference>,
    ) -> (Option<BenchOutcome>, BenchResult) {
        let mut candidates: Vec<BenchOutcome> = outcomes
            .iter()
            .filter(|o| allowed_keys.contains(&(o.device.id.clone(), o.device.ep.clone())))
            .cloned()
            .collect();
        if let Some(km) = replan_keep
            && candidates.iter().any(|o| o.ok && o.model == km)
        {
            candidates.retain(|o| o.model == km);
        }
        let chosen = DevicePolicy::preferred_pick(&candidates, primary_name, preferred)
            .or_else(|| {
                DevicePolicy::npu_fallback_pick(&candidates, primary_name, ModelCatalog::SIGLIP, budget_mb)
            })
            .or_else(|| balanced.and_then(|f| f(&candidates)))
            .and_then(|i| candidates.get(i).cloned())
            .or_else(|| {
                DevicePolicy::choose_in_budget(&candidates, primary_name, ModelCatalog::SIGLIP, budget_mb)
                    .cloned()
            });
        let token_rows: Option<Vec<TokenBench>> = tokens.map(|rows| {
            rows.into_iter()
                .filter(|t| chosen.as_ref().is_some_and(|c| c.model == t.model))
                .map(|t| t.row)
                .collect()
        });
        let gpus_for_report: Vec<DeviceInfo> =
            if outcomes.iter().any(|o| o.device.kind == DeviceKind::Gpu) {
                all_gpus.to_vec()
            } else {
                Vec::new()
            };
        let auto_gpu = GpuSelection::auto(main_devices);
        let devices_out: Vec<BenchDevice> = outcomes
            .iter()
            .map(|o| RealEngine::to_bench_device(o, &gpus_for_report, auto_gpu.as_ref()))
            .collect();
        let result = BenchResult {
            chosen: chosen
                .as_ref()
                .map(|c| c.device.label().to_string())
                .unwrap_or_else(|| "none".to_string()),
            devices: devices_out,
            tokens: token_rows.filter(|v| !v.is_empty()),
            chosen_adapter: chosen.as_ref().and_then(|c| {
                if c.device.kind == DeviceKind::Gpu && gpus_for_report.len() > 1 {
                    Some(c.device.name.clone())
                } else {
                    None
                }
            }),
            nsfw: None,
            ocr: None,
            whisper: None,
            ner: None,
        };
        (chosen, result)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn bench_model(
        &mut self,
        m: &ModelManifest,
        devices: &[DeviceInfo],
        key: &DeviceCacheKey,
        outcomes: &mut Vec<BenchOutcome>,
        keep: &mut HashMap<OutcomeKey, Embedder>,
        keep_ids: &HashSet<String>,
        fp16_cpu_ref: &mut Option<PrecisionRef>,
        bal_rows: &mut Vec<br_contracts::hw_balance::BalanceOption>,
        on_outcome: &mut dyn FnMut(&[BenchOutcome]),
    ) -> Result<(), WorkerError> {
        let image = RealEngine::bench_image();
        let mut ref_img: Option<Vec<f32>> = None;
        let mut ref_txt: Option<Vec<f32>> = None;
        let mut order: Vec<DeviceInfo> = devices
            .iter()
            .filter(|d| d.kind == DeviceKind::Cpu)
            .cloned()
            .collect();
        order.extend(
            devices
                .iter()
                .filter(|d| d.kind != DeviceKind::Cpu)
                .cloned(),
        );
        let cpu = devices.iter().find(|d| d.kind == DeviceKind::Cpu).cloned();

        if m.has_precisions() {
            if fp16_cpu_ref
                .as_ref()
                .is_none_or(|r| r.model_hash != m.hash)
                && m.precision_present("fp16")
                && let Some(ref c) = cpu
            {
                let mut tmp_img = None;
                let mut tmp_txt = None;
                let _ = self.bench_one_precision(
                    m,
                    c,
                    c,
                    key,
                    &image,
                    Some("fp16"),
                    true,
                    &mut tmp_img,
                    &mut tmp_txt,
                    None,
                );
                if let Some(rt) = tmp_txt {
                    *fp16_cpu_ref = Some(PrecisionRef {
                        model_hash: m.hash.clone(),
                        image: tmp_img.unwrap_or_default(),
                        text: rt,
                    });
                }
            }
            if let Some(ref r) = *fp16_cpu_ref
                && r.model_hash == m.hash
            {
                if !r.image.is_empty() {
                    ref_img = Some(r.image.clone());
                }
                if !r.text.is_empty() {
                    ref_txt = Some(r.text.clone());
                }
            }

            let pref = self.s.embedding_precision.clone();
            let forced = matches!(pref.as_str(), "fp16" | "int8");
            let mut try_precisions: Vec<String> = if forced {
                let mut v = Vec::new();
                if m.precision_present(&pref) {
                    v.push(pref.clone());
                } else {
                    let missing_files: Vec<String> = m
                        .text
                        .iter()
                        .map(|t| t.file.as_str())
                        .chain(m.vision.iter().map(|v| v.file.as_str()))
                        .map(|f| br_contracts::embedding_models::precision_file(f, &pref))
                        .filter(|f| m.is_absent(f))
                        .collect();
                    if !missing_files.is_empty() {
                        let refs: Vec<&str> = missing_files.iter().map(String::as_str).collect();
                        crate::models::needs::need(m, &refs);
                    }
                    Log::warn(&format!(
                        "{}: forced precision {pref} is not on disk; trying fallback",
                        m.name
                    ));
                }
                for p in m.available_precisions() {
                    if p != pref {
                        v.push(p);
                    }
                }
                v
            } else {
                m.available_precisions()
            };
            if try_precisions.is_empty() {
                try_precisions = m.precisions.clone();
            }

            let lite_target_ms = br_contracts::model_pick::duty_target_ms(
                br_contracts::model_pick::EMBEDDER_DUTY,
                self.keyframes_per_second(),
            );
            let mut lite_cpu_enough = false;
            let bal_main: Vec<DeviceInfo> = self
                .main_backend()
                .map(|b| b.devices().to_vec())
                .unwrap_or_default();
            let bal_kps = self.keyframes_per_second();
            for dev in order {
                if lite_cpu_enough && self.placed(br_contracts::model_pick::KIND_EMBEDDER).is_none() {
                    Log::info(&format!(
                        "{}: Lite, CPU meets the speed target; {} not probed",
                        m.name, dev.id
                    ));
                    continue;
                }
                let should_keep = keep_ids.contains(&dev.id);
                let mut dev_outcomes: Vec<BenchOutcome> = Vec::new();
                for prec in &try_precisions {
                    if !self.precision_allowed_on(&dev, prec) {
                        continue;
                    }
                    let o = self.bench_one_precision(
                        m,
                        &dev,
                        &dev,
                        key,
                        &image,
                        Some(prec.as_str()),
                        false,
                        &mut ref_img,
                        &mut ref_txt,
                        if should_keep { Some(keep) } else { None },
                    );
                    let passed = o.ok;
                    dev_outcomes.push(o);
                    if forced && prec == &pref && passed {
                        break;
                    }
                }
                let candidates: Vec<PrecisionCandidate> = dev_outcomes
                    .iter()
                    .map(|o| PrecisionCandidate {
                        precision: o.precision.clone().unwrap_or_default(),
                        ok: o.ok,
                        total_ms: o.image_ms + o.text_ms,
                        cosine: o.cosine,
                        error: o.error.clone(),
                        mem_mb: o.mem_mb,
                    })
                    .collect();
                let main_devs = self.main_devices();
                let budget_mb = crate::engine::balance::model_budget_mb(&self.home, &main_devs, self.s.lite_edition);
                let picked = if self.s.lite_edition {
                    DevicePolicy::choose_precision_small_first(
                        &pref,
                        &candidates,
                        budget_mb,
                        br_contracts::model_pick::duty_target_ms(
                            br_contracts::model_pick::EMBEDDER_DUTY,
                            self.keyframes_per_second(),
                        ),
                    )
                } else {
                    DevicePolicy::choose_precision_in_budget(&pref, &candidates, budget_mb)
                };
                bal_rows.extend(
                    crate::engine::balance::embedder_rows(&dev_outcomes, &m.name)
                        .into_iter()
                        .map(|(_, r)| r),
                );
                let balanced = if forced {
                    None
                } else {
                    crate::engine::balance::pick_embedder(
                        &self.home,
                        &bal_main,
                        &self.s,
                        bal_kps,
                        &dev_outcomes,
                        &m.name,
                    )
                };
                let winner = match (balanced, picked) {
                    (Some(i), _) => Some(dev_outcomes.swap_remove(i)),
                    (None, Some((cand, fell_back))) => {
                        if fell_back {
                            Log::warn(&format!(
                                "{}: forced precision {pref} failed on {}; falling back to {}",
                                m.name, dev.id, cand.precision
                            ));
                        }
                        dev_outcomes
                            .into_iter()
                            .find(|o| o.precision.as_deref() == Some(cand.precision.as_str()) && o.ok)
                    }
                    (None, None) => dev_outcomes.into_iter().next(),
                };
                if let Some(o) = winner {
                    let try_split = !o.ok
                        && dev.kind != DeviceKind::Cpu
                        && ref_img.is_some()
                        && m.vision
                            .iter()
                            .any(|v| v.fusion.as_ref().is_some_and(|f| f.inputs_embeds.is_some()));
                    let split_prec = o.precision.clone();
                    lite_cpu_enough = self.s.lite_edition
                        && dev.kind == DeviceKind::Cpu
                        && o.ok
                        && o.image_ms + o.text_ms <= lite_target_ms;
                    outcomes.push(o);
                    if try_split && let Some(ref c) = cpu {
                        let same_backend = match (self.backend_for(&dev), self.backend_for(c)) {
                            (Ok(b1), Ok(b2)) => Arc::ptr_eq(&b1, &b2),
                            _ => false,
                        };
                        if same_backend {
                            let split_o = self.bench_one_precision(
                                m,
                                &dev,
                                c,
                                key,
                                &image,
                                split_prec.as_deref(),
                                false,
                                &mut ref_img,
                                &mut ref_txt,
                                if should_keep { Some(keep) } else { None },
                            );
                            outcomes.push(split_o);
                        }
                    }
                }
                on_outcome(outcomes);
            }
            return Ok(());
        }

        for dev in order {
            let should_keep = keep_ids.contains(&dev.id);
            let o = self.bench_one(
                m,
                &dev,
                &dev,
                key,
                &image,
                &mut ref_img,
                &mut ref_txt,
                if should_keep { Some(keep) } else { None },
            );
            let try_split = !o.ok
                && dev.kind != DeviceKind::Cpu
                && ref_img.is_some()
                && m.vision
                    .iter()
                    .any(|v| v.fusion.as_ref().is_some_and(|f| f.inputs_embeds.is_some()));
            bal_rows.extend(
                crate::engine::balance::embedder_rows(std::slice::from_ref(&o), &m.name)
                    .into_iter()
                    .map(|(_, r)| r),
            );
            outcomes.push(o);
            if try_split && let Some(ref c) = cpu {
                let same_backend = match (self.backend_for(&dev), self.backend_for(c)) {
                    (Ok(b1), Ok(b2)) => Arc::ptr_eq(&b1, &b2),
                    _ => false,
                };
                if same_backend {
                    let split_o = self.bench_one(
                        m,
                        &dev,
                        c,
                        key,
                        &image,
                        &mut ref_img,
                        &mut ref_txt,
                        if should_keep { Some(keep) } else { None },
                    );
                    outcomes.push(split_o);
                }
            }
            on_outcome(outcomes);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn bench_one(
        &mut self,
        m: &ModelManifest,
        dev: &DeviceInfo,
        text_dev: &DeviceInfo,
        key: &DeviceCacheKey,
        image: &RgbImage,
        ref_img: &mut Option<Vec<f32>>,
        ref_txt: &mut Option<Vec<f32>>,
        keep: Option<&mut HashMap<OutcomeKey, Embedder>>,
    ) -> BenchOutcome {
        self.bench_one_precision(
            m, dev, text_dev, key, image, None, false, ref_img, ref_txt, keep,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn bench_one_precision(
        &mut self,
        m: &ModelManifest,
        dev: &DeviceInfo,
        text_dev: &DeviceInfo,
        key: &DeviceCacheKey,
        image: &RgbImage,
        precision: Option<&str>,
        computing_fp16_ref: bool,
        ref_img: &mut Option<Vec<f32>>,
        ref_txt: &mut Option<Vec<f32>>,
        keep: Option<&mut HashMap<OutcomeKey, Embedder>>,
    ) -> BenchOutcome {
        let where_str = if dev.id == text_dev.id {
            dev.id.clone()
        } else {
            format!("{}+text:{}", dev.id, text_dev.id)
        };
        let prec_tag = precision.map(|p| format!(" [{p}]")).unwrap_or_default();
        let dir = self.compiled_dir(m, key);
        let blobs_before = count_files(&dir);
        let text_only = m.is_text_only();
        let is_multi_prec = precision.is_some();
        let attempt = (|| -> Result<(Embedder, BenchOutcome), WorkerError> {
            let started = Instant::now();
            let mut probe = crate::memory::MemProbe::start();
            let backend = self.embedder_backend(dev, text_only, precision)?;
            let is_ov = backend.is_openvino_backend();
            let target_tokens = if computing_fp16_ref {
                140
            } else {
                self.s.image_tokens
            };
            let mut e = Embedder::with_precision(
                backend,
                dev.clone(),
                m.clone(),
                target_tokens,
                Some(dir.clone()),
                Some(text_dev.clone()),
                precision.map(str::to_string),
            )?;
            e.load_all(true, true)?;
            probe.sample();
            let compile_ms = started.elapsed().as_secs_f64() * 1000.0;
            let cached = is_ov && count_files(&dir) == blobs_before;
            let runs = if dev.kind == DeviceKind::Cpu || computing_fp16_ref {
                1
            } else {
                3
            };
            let (img, img_ms) = if text_only {
                (Vec::new(), 0.0)
            } else if is_multi_prec && target_tokens != 140 {
                let (_, ms) = time_fn(|| e.embed_image(image, None), runs)?;
                let self_img = e.embed_image(image, Some(140))?;
                (self_img, ms)
            } else {
                time_fn(|| e.embed_image(image, None), runs)?
            };
            let text_runs = if dev.kind == text_dev.kind { runs } else { 1 };
            let (txt, txt_ms) = time_fn(|| e.embed_text(BENCH_TEXT, TextKind::Query), text_runs)?;
            let mem = probe.sample();
            let mem_mb = mem.map(|c| c.ram_mb);
            let vram_mb = mem.map_or(0.0, |c| c.vram_mb);
            let nan = VectorMath::has_non_finite(&img) || VectorMath::has_non_finite(&txt);
            let checked = computing_fp16_ref
                || !is_multi_prec
                || (ref_txt.is_some() && (text_only || ref_img.is_some()));
            let cos = if computing_fp16_ref
                || (!is_multi_prec && dev.kind == DeviceKind::Cpu && text_dev.kind == DeviceKind::Cpu)
            {
                if nan {
                    return Err(WorkerError::DeviceFailed(
                        "CPU reference output contains NaN".to_string(),
                    ));
                }
                *ref_img = Some(img);
                *ref_txt = Some(txt);
                1.0
            } else if is_multi_prec {
                match (ref_img.as_deref(), ref_txt.as_deref()) {
                    (ri, Some(rt)) => {
                        let c1 = if text_only {
                            1.0
                        } else if let Some(ri) = ri {
                            VectorMath::cosine(&img, ri).unwrap_or(f64::NAN)
                        } else {
                            1.0
                        };
                        let c2 = VectorMath::cosine(&txt, rt).unwrap_or(f64::NAN);
                        c1.min(c2)
                    }
                    _ => 1.0,
                }
            } else {
                let (Some(ri), Some(rt)) = (ref_img.as_deref(), ref_txt.as_deref()) else {
                    return Err(WorkerError::DeviceFailed("no CPU reference".to_string()));
                };
                let c1 = if text_only {
                    1.0
                } else {
                    VectorMath::cosine(&img, ri).unwrap_or(f64::NAN)
                };
                let c2 = VectorMath::cosine(&txt, rt).unwrap_or(f64::NAN);
                c1.min(c2)
            };
            let (ok, min_cos) = if is_multi_prec {
                (
                    DevicePolicy::accept_precision(cos, nan),
                    DevicePolicy::PRECISION_MIN_COSINE,
                )
            } else {
                (DevicePolicy::accept(cos, nan), DevicePolicy::MIN_COSINE)
            };
            let ok = DevicePolicy::accept_checked(ok, checked, &[dev, text_dev]);
            let err = if ok {
                None
            } else if nan {
                Some("output contains NaN".to_string())
            } else if !checked {
                Some("no CPU reference to check against".to_string())
            } else {
                Some(format!("cosine {cos:.4} below {min_cos}"))
            };
            let o = BenchOutcome {
                device: dev.clone(),
                model: m.name.clone(),
                ok,
                image_ms: img_ms,
                text_ms: txt_ms,
                cosine: cos,
                error: err,
                compile_ms,
                text_device: Some(text_dev.clone()),
                compile_cached: cached,
                precision: precision.map(str::to_string),
                mem_mb,
                vram_mb,
            };
            let dropped = if e.dropped_lengths.is_empty() {
                String::new()
            } else {
                let items: Vec<String> = e.dropped_lengths.iter().map(i32::to_string).collect();
                format!(" dropped lengths [{}]", items.join(","))
            };
            Log::info(&format!(
                "bench {} {where_str}{prec_tag}: ok={ok} compile={compile_ms:.0}ms image={img_ms:.1}ms text={txt_ms:.1}ms cos={cos:.6}{dropped}",
                m.name
            ));
            Ok((e, o))
        })();

        match attempt {
            Ok((e, o)) => {
                if o.ok
                    && let Some(map) = keep
                {
                    map.insert(outcome_key(&o), e);
                }
                o
            }
            Err(ex) => {
                let msg = match &ex {
                    WorkerError::DeviceFailed(detail) => WorkerErrors::clean(detail),
                    other => other.wire_message(),
                };
                Log::warn(&format!("bench {} {where_str}{prec_tag} failed: {msg}", m.name));
                BenchOutcome {
                    device: dev.clone(),
                    model: m.name.clone(),
                    ok: false,
                    image_ms: 0.0,
                    text_ms: 0.0,
                    cosine: f64::NAN,
                    error: Some(msg),
                    compile_ms: 0.0,
                    text_device: Some(text_dev.clone()),
                    compile_cached: false,
                    precision: precision.map(str::to_string),
                    mem_mb: None,
                    vram_mb: 0.0,
                }
            }
        }
    }

    pub(super) fn bench_ner(&mut self) -> Option<Vec<br_contracts::NerBenchRow>> {
        use crate::models::ner::bench::{self as nb, NerBenchInput, NerBenchTarget};

        struct Target<'a> {
            backend: Arc<dyn IInferenceBackend>,
            device: DeviceInfo,
            manifest: &'a ModelManifest,
            file: String,
            cache_dir: Option<PathBuf>,
            loaded: Option<PiiNer>,
            reference: Option<Option<Vec<(i32, i32)>>>,
            seen: Option<Vec<(i32, i32)>>,
        }
        impl NerBenchTarget for Target<'_> {
            fn cpu_reference(&self) -> Option<Option<Vec<(i32, i32)>>> {
                self.reference.clone()
            }
            fn first_find(&mut self, spans: &[(i32, i32)]) {
                self.seen = Some(spans.to_vec());
            }
            fn load(&mut self) -> Result<(), String> {
                self.loaded = None;
                let n = PiiNer::new_with_file(
                    self.backend.as_ref(),
                    &self.device,
                    self.manifest,
                    &self.file,
                    self.cache_dir.as_deref(),
                )
                .map_err(|e| e.wire_message())?;
                self.loaded = Some(n);
                Ok(())
            }
            fn find(&mut self, text: &str) -> Result<Vec<(i32, i32)>, String> {
                let found = self
                    .loaded
                    .as_ref()
                    .ok_or_else(|| "NER not loaded".to_string())?
                    .find(&[text.to_string()])
                    .map_err(|e| e.wire_message())?;
                Ok(found
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|e| (e.start, e.length))
                    .collect())
            }
        }

        let m = ModelCatalog::load(&self.s.model_dir, ModelCatalog::NER)?;
        let spec = m.ner.clone()?;
        if !spec.tokenizer.is_empty() && m.is_absent(&spec.tokenizer) {
            return None;
        }
        if self.ner.is_some() {
            self.unload(Slot::Ner);
        }
        let _floor = crate::memory::bench_floor();
        let mem = crate::memory::own_private_mb;
        let headroom = crate::memory::headroom_ok_now;
        let input = NerBenchInput {
            private_mb: &mem,
            headroom_ok: &headroom,
        };
        let gpu_adapter = self.s.gpu_adapter.clone();
        let mut seen: HashSet<String> = HashSet::new();
        let mut rows = Vec::new();
        let mut cpu_reference: Option<Vec<(i32, i32)>> = None;
        for setting in br_contracts::ner_models::NER_BENCH_DEVICES {
            let Ok(cands) = self.candidates(setting, &gpu_adapter, "ner", &m.hash, false, false) else {
                continue;
            };
            let Some(c) = cands.into_iter().find(|c| {
                (c.device.kind == DeviceKind::Cpu) == (setting == "cpu") && !c.device.is_experimental()
            }) else {
                continue;
            };
            if !seen.insert(c.device.id.clone()) {
                continue;
            }
            let mut files = vec![spec.file.clone()];
            if setting == "cpu" && !spec.cpu_file.is_empty() {
                files.insert(0, spec.cpu_file.clone());
            }
            for file in files.into_iter().filter(|f| m.has_file(f)) {
                let mut target = Target {
                    backend: Arc::clone(&c.backend),
                    device: c.device.clone(),
                    manifest: &m,
                    file: file.clone(),
                    cache_dir: c.cache_dir.clone(),
                    loaded: None,
                    reference: None,
                    seen: None,
                };
                let precision = br_contracts::ner_models::bench_precision(file == spec.cpu_file);
                let row = nb::measure(precision, setting, &mut target, &input);
                if setting == "cpu" && file == spec.file && row.ok {
                    cpu_reference = target.seen.take();
                }
                rows.push(row);
            }
        }
        let amd = self.amd_devices();
        if !amd.is_empty()
            && m.has_file(&spec.file)
            && let Some(b) = self.amd_backend()
        {
            let mut passed = Vec::new();
            for d in amd {
                let setting = if d.kind == DeviceKind::Npu { "npu" } else { "gpu" };
                let mut target = Target {
                    backend: Arc::clone(&b),
                    device: d.clone(),
                    manifest: &m,
                    file: spec.file.clone(),
                    cache_dir: None,
                    loaded: None,
                    reference: Some(cpu_reference.clone()),
                    seen: None,
                };
                let row = nb::measure(
                    br_contracts::ner_models::bench_precision(false),
                    setting,
                    &mut target,
                    &input,
                );
                drop(target);
                if row.ok {
                    passed.push(d.id.clone());
                }
                rows.push(row);
            }
            self.record_amd_checked("ner", &m.hash, passed);
        }
        let mut picked = br_contracts::ner_models::mark_pick_in(
            &mut rows,
            br_contracts::model_pick::worker_share_mb(self.s.lite_edition),
        );
        let ner_cands: Vec<(usize, br_contracts::model_pick::PickCandidate)> = rows
            .iter()
            .enumerate()
            .map(|(i, r)| (i, br_contracts::ner_models::pick_candidate(r)))
            .collect();
        if let Some(i) = self.balance_measured(br_contracts::model_pick::KIND_NER, &ner_cands, 1.0) {
            for (k, r) in rows.iter_mut().enumerate() {
                r.picked = k == i;
            }
            picked = Some(i);
        }
        for r in &rows {
            Log::info(&format!(
                "bench ner {} {}: {} ms, +{} MB{}{}",
                r.precision,
                r.device,
                r.ms,
                r.mem_mb.map_or("?".to_string(), |m| m.to_string()),
                if r.picked { " picked" } else { "" },
                r.error.as_deref().map(|e| format!(" ({e})")).unwrap_or_default()
            ));
        }
        if let Some(i) = picked
            && let Some(key) = self.pick_key(&m.hash)
        {
            let pick = br_contracts::model_pick::ModelPick::of(
                br_contracts::model_pick::KIND_NER,
                &br_contracts::ner_models::pick_candidate(&rows[i]),
                br_contracts::model_pick::NER_MS,
                key,
                Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true),
            );
            self.pending_picks.push((DataPaths::ner_cache(&self.home), pick));
        }
        (!rows.is_empty()).then_some(rows)
    }

    pub(super) fn bench_whisper(&mut self) -> Option<Vec<br_contracts::WhisperBenchRow>> {
        use crate::audio::whisper_bench::{self as wb, WhisperBenchInput, WhisperBenchTarget};

        struct Target<'a> {
            model_dir: PathBuf,
            device: String,
            cache_dir: PathBuf,
            loaded: Option<WhisperGenAi>,
            language: &'a str,
        }
        impl WhisperBenchTarget for Target<'_> {
            fn load(&mut self) -> Result<(), String> {
                self.loaded = None;
                let w = WhisperGenAi::new(&self.model_dir, &self.device, Some(&self.cache_dir))
                    .map_err(|e| e.wire_message())?;
                self.loaded = Some(w);
                Ok(())
            }
            fn transcribe(&mut self, pcm: &[f32]) -> Result<String, String> {
                self.loaded
                    .as_ref()
                    .ok_or_else(|| "Whisper not loaded".to_string())?
                    .transcribe(pcm, self.language, Instant::now())
                    .map(|r| r.text)
                    .map_err(|e| e.wire_message())
            }
        }

        if !WhisperGenAi::runtime_present() {
            return None;
        }
        let installed = WhisperModel::installed(&self.s.model_dir);
        if installed.is_empty() {
            return Some(Vec::new());
        }
        let main = self.main_backend().ok()?;
        let devices = self.without_failed(&whisper_ov_devices(main.as_ref()));
        if self.whisper.is_some() {
            self.unload(Slot::Whisper);
        }
        let (pcm, expected) = crate::audio::bench_clip::bench_clip();
        let _floor = crate::memory::bench_floor();
        let mem = crate::memory::own_private_mb;
        let headroom = crate::memory::headroom_ok_now;
        let input = WhisperBenchInput {
            pcm: &pcm,
            expected,
            private_mb: &mem,
            headroom_ok: &headroom,
        };
        let _fast = FullSpeed::begin("whisper bench");
        let mut rows = Vec::new();
        for wm in &installed {
            let comp = wm.component_id();
            let model_dir = ModelCatalog::dir(&self.s.model_dir, comp);
            let cache_dir = self.whisper_cache_dir(main.as_ref(), comp, &model_dir);
            for dev in &devices {
                let mut target = Target {
                    model_dir: model_dir.clone(),
                    device: dev.id.clone(),
                    cache_dir: cache_dir.clone(),
                    loaded: None,
                    language: "en",
                };
                let row = wb::measure(wm.setting_name(), &dev.id, &mut target, &input);
                drop(target);
                rows.push(row);
            }
        }
        let mut picked = br_contracts::whisper_models::mark_pick_in(
            &mut rows,
            self.s.whisper_cap,
            br_contracts::model_pick::worker_share_mb(self.s.lite_edition),
        );
        let cap = br_contracts::WhisperRule::Uncapped;
        let whisper_cands: Vec<(usize, br_contracts::model_pick::PickCandidate)> = rows
            .iter()
            .enumerate()
            .map(|(i, r)| (i, br_contracts::whisper_models::pick_candidate(r, cap)))
            .collect();
        let balanced = self
            .balance_measured(br_contracts::model_pick::KIND_WHISPER, &whisper_cands, 1000.0)
            .filter(|&i| br_contracts::whisper_models::keeps_up(&rows, i));
        if let Some(i) = balanced
            && br_contracts::whisper_models::cap_allows(self.s.whisper_cap, &rows[i].model)
        {
            for (k, r) in rows.iter_mut().enumerate() {
                r.picked = k == i;
            }
            picked = Some(i);
        }
        for r in &rows {
            Log::info(&format!(
                "bench whisper {} {}: {} ms, rtf {}, +{} MB{}{}",
                r.model,
                r.device,
                r.ms,
                r.rtf,
                r.mem_mb.map_or("?".to_string(), |m| m.to_string()),
                if r.picked { " picked" } else { "" },
                r.error.as_deref().map(|e| format!(" ({e})")).unwrap_or_default()
            ));
        }
        let uncapped = br_contracts::whisper_models::bench_pick_in(
            &rows,
            br_contracts::WhisperRule::Uncapped,
            br_contracts::model_pick::worker_share_mb(self.s.lite_edition),
        );
        let hash = self.whisper_models_hash(&installed);
        if let Some(i) = balanced.or(uncapped).or(picked)
            && let Some(key) = self.pick_key(&hash)
        {
            let pick = br_contracts::model_pick::ModelPick::of(
                br_contracts::model_pick::KIND_WHISPER,
                &br_contracts::whisper_models::pick_candidate(&rows[i], br_contracts::WhisperRule::Uncapped),
                br_contracts::model_pick::WHISPER_RTF,
                key,
                Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true),
            );
            self.pending_picks.push((DataPaths::whisper_cache(&self.home), pick));
        }
        Some(rows)
    }

    pub(super) fn bench_ocr(&mut self) -> Option<Vec<br_contracts::OcrBenchRow>> {
        use crate::models::ocr::bench::{
            self as ob, OcrBenchId, OcrBenchInput, OcrBenchLoad, OcrBenchTarget, OcrCandidate,
        };

        let in_use = self.ocr_model_in_use();

        fn joined(lines: Vec<br_contracts::OcrLine>) -> String {
            lines.into_iter().map(|l| l.text).collect::<Vec<_>>().join(" ")
        }

        struct BrOcr<'a> {
            st: &'a mut RealState,
            cand: OcrCandidate,
            seen: &'a mut HashSet<(String, String, String)>,
            refs: &'a mut HashMap<&'static str, String>,
            amd_passed: &'a mut Vec<String>,
            amd_device: Option<String>,
            check: Option<Option<String>>,
        }
        impl OcrBenchTarget for BrOcr<'_> {
            fn cpu_reference(&self) -> Option<Option<String>> {
                self.check.clone()
            }
            fn first_read(&mut self, text: &str) {
                if self.cand.device == "cpu" && self.cand.precision == OcrPrecision::Fp32 {
                    self.refs.insert(self.cand.model.as_str(), text.to_string());
                }
                if let Some(id) = self.amd_device.take() {
                    self.amd_passed.push(id);
                }
            }
            fn load(&mut self) -> Result<OcrBenchId, OcrBenchLoad> {
                if self.st.ocr.is_some() {
                    self.st.unload(Slot::Ocr);
                }
                self.st.s.ocr_device = self.cand.device.to_string();
                self.st.s.ocr_model = self.cand.model.as_str().to_string();
                self.st.s.ocr_precision = self.cand.precision.as_str().to_string();
                if let Err(e) = self.st.ensure_ocr() {
                    return Err(if self.cand.device == "cpu" {
                        OcrBenchLoad::Failed(e.wire_message())
                    } else {
                        OcrBenchLoad::Absent
                    });
                }
                let dev = self.st.ocr.as_ref().map(|o| o.device.id.clone()).unwrap_or_default();
                let fell_back_to_cpu = self.cand.device != "cpu"
                    && self.st.ocr.as_ref().is_some_and(|o| o.device.kind == DeviceKind::Cpu);
                let wrong_model = fell_back_to_cpu || self.st.ocr_loaded_model != Some(self.cand.model);
                let key = (
                    dev,
                    self.cand.model.as_str().to_string(),
                    self.cand.precision.as_str().to_string(),
                );
                if wrong_model || !self.seen.insert(key) {
                    self.st.unload(Slot::Ocr);
                    return Err(OcrBenchLoad::Absent);
                }
                self.amd_device = self
                    .st
                    .ocr
                    .as_ref()
                    .filter(|o| o.device.is_experimental())
                    .map(|o| o.device.id.clone());
                self.check = self
                    .amd_device
                    .as_ref()
                    .map(|_| self.refs.get(self.cand.model.as_str()).cloned());
                Ok(OcrBenchId {
                    model: Some(self.cand.model.as_str().to_string()),
                    precision: Some(self.cand.precision.as_str().to_string()),
                    device: self.cand.device.to_string(),
                })
            }
            fn read(&mut self, img: &RgbImage) -> Result<String, String> {
                self.st
                    .ocr_onnx(img)
                    .map(joined)
                    .map_err(|e| e.wire_message())
            }
        }

        struct WinOcr<'a>(&'a mut RealState);
        impl OcrBenchTarget for WinOcr<'_> {
            fn load(&mut self) -> Result<OcrBenchId, OcrBenchLoad> {
                self.0.win_ocr = None;
                self.0.ensure_windows_ocr().map_err(|_| OcrBenchLoad::Absent)?;
                Ok(OcrBenchId {
                    model: self.0.win_ocr.as_ref().map(|w| w.language.clone()),
                    precision: None,
                    device: "cpu".to_string(),
                })
            }
            fn read(&mut self, img: &RgbImage) -> Result<String, String> {
                self.0
                    .win_ocr
                    .as_ref()
                    .ok_or_else(|| "Windows OCR not loaded".to_string())?
                    .read(img)
                    .map(joined)
                    .map_err(|e| e.wire_message())
            }
        }

        let rendered = ob::ocr_bench_samples();
        let expected = rendered.as_ref().map(|_| ob::expected_text());
        let samples = rendered.unwrap_or_else(|| vec![RealEngine::bench_image()]);
        let best = std::cell::Cell::new(None);
        let codes = self.ocr_language_codes();
        let covered = ob::languages_covered(&codes, WindowsOcr::supports);
        let _floor = crate::memory::bench_floor();
        let mem = crate::memory::own_private_mb;
        let headroom = crate::memory::headroom_ok_now;
        let input = OcrBenchInput {
            samples: &samples,
            expected: expected.as_deref(),
            private_mb: &mem,
            headroom_ok: &headroom,
            best_ms: &best,
        };
        let had_win = self.win_ocr.is_some();
        let manifest = ModelCatalog::load(&self.s.model_dir, ModelCatalog::OCR);
        let used_before = manifest.as_ref().and_then(crate::models::needs::used_files);
        let cands = manifest
            .as_ref()
            .map(|m| ob::candidates(|f| m.has_file(f)))
            .unwrap_or_default();
        let saved = (
            self.s.ocr_device.clone(),
            self.s.ocr_model.clone(),
            self.s.ocr_precision.clone(),
            self.s.ocr_precision_best,
        );
        self.s.ocr_precision_best = false;
        let mut seen = HashSet::new();
        let mut rows = Vec::new();
        let mut refs: HashMap<&'static str, String> = HashMap::new();
        let mut amd_passed: Vec<String> = Vec::new();
        let any_amd = !self.amd_devices().is_empty();
        self.amd_bench_kind = Some("ocr");
        for cand in cands {
            let mut target = BrOcr {
                st: self,
                cand,
                seen: &mut seen,
                refs: &mut refs,
                amd_passed: &mut amd_passed,
                amd_device: None,
                check: None,
            };
            rows.extend(ob::measure(br_contracts::OCR_BENCH_BR, true, &mut target, &input));
        }
        self.amd_bench_kind = None;
        if any_amd && let Some(m) = manifest.as_ref() {
            self.record_amd_checked("ocr", &m.hash, amd_passed);
        }
        (
            self.s.ocr_device,
            self.s.ocr_model,
            self.s.ocr_precision,
            self.s.ocr_precision_best,
        ) = saved;
        if self.ocr.is_some() {
            self.unload(Slot::Ocr);
        }
        rows.extend(ob::measure(br_contracts::OCR_BENCH_WINDOWS, covered, &mut WinOcr(self), &input));
        if !had_win {
            self.win_ocr = None;
        }
        let target_ms = br_contracts::model_pick::duty_target_ms(
            br_contracts::model_pick::OCR_DUTY,
            br_contracts::model_pick::keyframes_per_second(self.s.capture_monitors, self.s.capture_interval_ms),
        );
        let mut picked = br_contracts::ocr_models::mark_pick_in(
            &mut rows,
            target_ms,
            br_contracts::model_pick::worker_share_mb(self.s.lite_edition),
        );
        let ocr_cands: Vec<(usize, br_contracts::model_pick::PickCandidate)> = rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.engine == br_contracts::OCR_BENCH_BR)
            .map(|(i, r)| (i, br_contracts::ocr_models::pick_candidate(r)))
            .collect();
        if let Some(i) = self.balance_measured(br_contracts::model_pick::KIND_OCR, &ocr_cands, 1.0) {
            for (k, r) in rows.iter_mut().enumerate() {
                r.picked = k == i;
            }
            picked = Some(i);
        }
        if self.s.ocr_model.trim() == "auto" {
            let best = picked;
            picked = br_contracts::ocr_models::ask_before_lite(
                &mut rows,
                picked,
                in_use,
                target_ms,
                br_contracts::model_pick::worker_share_mb(self.s.lite_edition),
            );
            // The other models share the PC with the model that runs, not with the one the user is still asked about.
            if picked != best {
                let full: Vec<_> = ocr_cands
                    .iter()
                    .filter(|(_, c)| c.class == br_contracts::ocr_models::OcrModel::Medium.as_str())
                    .cloned()
                    .collect();
                if let Some(i) = self.balance_measured(br_contracts::model_pick::KIND_OCR, &full, 1.0) {
                    for (k, r) in rows.iter_mut().enumerate() {
                        r.picked = k == i;
                    }
                    picked = Some(i);
                }
            }
        }
        if let Some(m) = manifest.clone() {
            let pick_files = picked.and_then(|i| {
                let p = br_contracts::model_pick::ModelPick::of(
                    br_contracts::model_pick::KIND_OCR,
                    &br_contracts::ocr_models::pick_candidate(&rows[i]),
                    target_ms,
                    br_contracts::model_pick::PickKey::default(),
                    String::new(),
                );
                br_contracts::ocr_models::pick_files(
                    &self.s.ocr_model,
                    &self.s.ocr_precision,
                    &self.s.ocr_device,
                    self.s.lite_edition,
                    &p,
                )
            });
            let mut files = used_before.unwrap_or_default();
            if let Some(pf) = pick_files {
                let choice = br_contracts::ocr_models::choice_files();
                files.retain(|f| !choice.contains(&f.as_str()));
                files.extend(pf.iter().map(|f| (*f).to_string()));
            }
            self.write_or_defer(Box::new(move || {
                let refs: Vec<&str> = files.iter().map(String::as_str).collect();
                crate::models::needs::used(&m, &refs);
            }));
        }
        for r in &rows {
            Log::info(&format!(
                "bench ocr {} {} {} {}: {} ms, +{} MB{}{}",
                r.engine,
                r.model.as_deref().unwrap_or("-"),
                r.precision.as_deref().unwrap_or("-"),
                r.device,
                r.ms,
                r.mem_mb.map_or("?".to_string(), |m| m.to_string()),
                if r.picked { " picked" } else if r.advised { " advised, the user decides" } else { "" },
                r.error.as_deref().map(|e| format!(" ({e})")).unwrap_or_default()
            ));
        }
        if let (Some(m), Some(i)) = (manifest.as_ref(), picked)
            && let Some(key) = self.pick_key(&m.hash)
        {
            let pick = br_contracts::model_pick::ModelPick::of(
                br_contracts::model_pick::KIND_OCR,
                &br_contracts::ocr_models::pick_candidate(&rows[i]),
                target_ms,
                key,
                Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true),
            );
            self.pending_picks.push((DataPaths::ocr_cache(&self.home), pick));
        }
        (!rows.is_empty()).then_some(rows)
    }

    pub(super) fn bench_nsfw(&mut self) -> Option<Vec<br_contracts::NsfwBenchRow>> {
        let m = ModelCatalog::load(&self.s.model_dir, ModelCatalog::NSFW_FILTER)?;
        let key = self.nsfw_cache_key(&m.hash).ok()?;
        let nsfw_cands = self.nsfw_candidates(&m.hash).ok()?;
        let bal_main: Vec<DeviceInfo> = self
            .main_backend()
            .map(|b| b.devices().to_vec())
            .unwrap_or_default();
        let bal_home = self.home.clone();
        let bal_s = self.s.clone();
        let bal_kps = self.keyframes_per_second();
        let balance = move |fresh: &[br_contracts::hw_balance::BalanceOption]| {
            use crate::engine::balance as hb;
            hb::BalanceStore::record(
                &bal_home,
                &hb::store_key(&bal_main),
                br_contracts::model_pick::KIND_NSFW,
                fresh.to_vec(),
            );
            let p = hb::pick(&bal_home, &bal_main, &bal_s, bal_kps, br_contracts::model_pick::KIND_NSFW, fresh)?;
            Log::info(&p.line);
            Some(p.index)
        };
        let auto_precision = self.s.nsfw_precision.trim().is_empty() || self.s.nsfw_precision == "auto";
        let _floor = crate::memory::bench_floor();
        let (rows, chosen) = NsfwGate::bench_all(
            &nsfw_cands,
            &m,
            &RealEngine::bench_image(),
            5,
            br_contracts::model_pick::worker_share_mb(self.s.lite_edition),
            auto_precision.then_some(&balance as &crate::models::nsfw_gate::BalanceFn),
        );
        if let Some(c) = chosen {
            let pick = self.nsfw_pick(&c, &m.hash);
            let f = NsfwCacheFile {
                key: Some(key),
                chosen: Some(c),
                rows: rows.clone(),
                pick,
                written_utc: Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true),
            };
            let path = DataPaths::nsfw_cache(&self.home);
            self.write_or_defer(Box::new(move || {
                if let Err(e) = NsfwCache::write(&path, &f) {
                    Log::warn(&format!("nsfw cache write failed: {e}"));
                }
            }));
        }
        Some(rows)
    }
}
