// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use br_contracts::NsfwBenchRow;

use crate::hosting::Log;
use crate::inference::nsfw_plan::NsfwDevicePlan;
use crate::inference::nsfw_precision::{
    self, NSFW_MAX_RUN_MS, NsfwChosen, PrecisionEval,
};
use crate::inference::{DeviceInfo, DeviceKind, IInferenceBackend};
use crate::models::image_pipeline::RgbImage;
use crate::models::manifest::ModelManifest;
use crate::models::nsfw_filter::NsfwFilter;
use crate::protocol::{WorkerError, WorkerErrors};

pub struct NsfwCandidate {
    pub device: DeviceInfo,
    pub backend: Arc<dyn IInferenceBackend>,
    pub cache_dir: Option<PathBuf>,
    pub precision: Option<String>,
}

impl NsfwCandidate {
    fn auto_order(&self, manifest: &ModelManifest) -> Vec<&'static str> {
        let all = nsfw_precision::order("auto", self.device.kind);
        let Some(p) = self.precision.as_deref() else {
            return all;
        };
        let file = manifest.file_for_precision(
            &manifest.filter.as_ref().map_or_else(|| "model.onnx".to_string(), |f| f.file.clone()),
            Some(p),
            self.backend.is_onnx_backend(),
        );
        match all.iter().find(|o| **o == p) {
            Some(&only) if manifest.files.is_empty() || manifest.has_file(&file) => vec![only],
            _ => all,
        }
    }
}

pub type BalanceFn = dyn Fn(&[br_contracts::hw_balance::BalanceOption]) -> Option<usize>;

pub struct NsfwGateLoad {
    pub gate: NsfwGate,
    pub probed: Option<(NsfwChosen, Vec<NsfwBenchRow>)>,
}

pub struct NsfwGate {
    pub device: DeviceInfo,
    pub device_label: String,
    pub filter: NsfwFilter,
}

impl NsfwGate {
    pub fn load(
        candidates: &[NsfwCandidate],
        manifest: &ModelManifest,
        precision_setting: &str,
        cached: Option<&NsfwChosen>,
        bench_img: &RgbImage,
        fp32_cpu_ref: Option<(f64, f64)>,
    ) -> Result<NsfwGateLoad, WorkerError> {
        let is_auto = precision_setting.trim().eq_ignore_ascii_case("auto");
        let mut last: Option<String> = None;

        if is_auto && let Some(cc) = cached
            && let Some(c) = candidates.iter().find(|c| c.device.id == cc.device_id)
            && nsfw_precision::order("auto", c.device.kind).contains(&cc.precision.as_str())
        {
            let started = Instant::now();
            match Self::try_load_one(c, manifest, &cc.precision) {
                Ok(filter) => {
                    let device_label = NsfwDevicePlan::label(&c.device);
                    let ms = started.elapsed().as_millis();
                    Log::info(&format!(
                        "nsfw filter on {device_label} ({} {}): {}, load {ms} ms (cached)",
                        c.device.ep, c.device.id, filter.precision
                    ));
                    return Ok(NsfwGateLoad {
                        gate: Self {
                            device: c.device.clone(),
                            device_label,
                            filter,
                        },
                        probed: None,
                    });
                }
                Err(e) => {
                    let msg = Self::fmt_err(&c.device, &e);
                    Log::warn(&format!(
                        "nsfw filter cached ({} {}) failed: {msg}",
                        c.device.ep, c.device.id
                    ));
                    last = Some(msg);
                }
            }
        }

        if is_auto {
            for c in candidates {
                let started = Instant::now();
                let mut evals = Vec::new();
                let mut rows = Vec::new();
                let mut loaded: HashMap<String, NsfwFilter> = HashMap::new();
                let dev_label = NsfwDevicePlan::label(&c.device);
                for &prec in &c.auto_order(manifest) {
                    let file = manifest.file_for_precision(
                        &manifest
                            .filter
                            .as_ref()
                            .map_or_else(|| "model.onnx".to_string(), |f| f.file.clone()),
                        Some(prec),
                        c.backend.is_onnx_backend(),
                    );
                    if !manifest.files.is_empty() && !manifest.has_file(&file) {
                        continue;
                    }
                    let eval = Self::probe_one(c, manifest, prec, bench_img, fp32_cpu_ref, &mut loaded);
                    rows.push(NsfwBenchRow {
                        device: dev_label.clone(),
                        ep: c.device.ep.clone(),
                        precision: prec.to_string(),
                        ok: eval.ok,
                        ms: eval.ms,
                        diff: eval.diff,
                        error: eval.error.clone(),
                        chosen: false,
                        mem_mb: None,
                    });
                    if let Some(ref e) = eval.error {
                        last = Some(e.clone());
                    }
                    evals.push(eval);
                }
                if let Some(winner) = nsfw_precision::pick_auto(&evals, c.device.kind)
                    && let Some(filter) = loaded.remove(&winner.precision)
                {
                    let ms = started.elapsed().as_millis();
                    Log::info(&format!(
                        "nsfw filter on {dev_label} ({} {}): {}, load {ms} ms",
                        c.device.ep, c.device.id, filter.precision
                    ));
                    let chosen = NsfwChosen {
                        device_id: c.device.id.clone(),
                        ep: c.device.ep.clone(),
                        precision: winner.precision.clone(),
                        ms: winner.ms,
                        mem_mb: None,
                    };
                    mark_chosen(&mut rows, Some(&chosen), Some(&dev_label));
                    return Ok(NsfwGateLoad {
                        gate: Self {
                            device: c.device.clone(),
                            device_label: dev_label,
                            filter,
                        },
                        probed: Some((chosen, rows)),
                    });
                }
            }
            return Err(WorkerError::DeviceFailed(match last {
                None => "nsfw filter has no device".to_string(),
                Some(l) => format!("nsfw filter failed on every device ({l})"),
            }));
        }

        for c in candidates.iter().filter(|c| !c.device.is_experimental()) {
            for &prec in &nsfw_precision::order(precision_setting, c.device.kind) {
                let started = Instant::now();
                match Self::try_load_one(c, manifest, prec) {
                    Ok(filter) => {
                        let device_label = NsfwDevicePlan::label(&c.device);
                        let ms = started.elapsed().as_millis();
                        Log::info(&format!(
                            "nsfw filter on {device_label} ({} {}): {}, load {ms} ms",
                            c.device.ep, c.device.id, filter.precision
                        ));
                        return Ok(NsfwGateLoad {
                            gate: Self {
                                device: c.device.clone(),
                                device_label,
                                filter,
                            },
                            probed: None,
                        });
                    }
                    Err(e) => {
                        let msg = Self::fmt_err(&c.device, &e);
                        let label = NsfwDevicePlan::label(&c.device);
                        Log::warn(&format!(
                            "nsfw filter on {label} ({} {} {prec}) failed: {msg}",
                            c.device.ep, c.device.id
                        ));
                        last = Some(msg);
                    }
                }
            }
        }

        Err(WorkerError::DeviceFailed(match last {
            None => "nsfw filter has no device".to_string(),
            Some(l) => format!("nsfw filter failed on every device ({l})"),
        }))
    }

    pub fn fp32_cpu_reference(
        cpu: Option<&NsfwCandidate>,
        manifest: &ModelManifest,
        bench_img: &RgbImage,
    ) -> Option<(f64, f64)> {
        let c = cpu?;
        if c.device.kind != DeviceKind::Cpu {
            return None;
        }
        let file = manifest.file_for_precision(
            &manifest.filter.as_ref()?.file,
            Some("fp32"),
            c.backend.is_onnx_backend(),
        );
        if manifest.is_absent(&file) || (!manifest.files.is_empty() && !manifest.has_file(&file)) {
            return None;
        }
        let mut f = Self::try_load_one(c, manifest, "fp32").ok()?;
        let s = f.score(bench_img).ok()?;
        Some((s.nsfw, s.border))
    }

    pub fn bench_all(
        candidates: &[NsfwCandidate],
        manifest: &ModelManifest,
        bench_img: &RgbImage,
        runs: usize,
        budget_mb: f64,
        balance: Option<&BalanceFn>,
    ) -> (Vec<NsfwBenchRow>, Option<NsfwChosen>) {
        let cpu_cand = candidates.iter().find(|c| c.device.kind == DeviceKind::Cpu);
        let fp32_ref = Self::fp32_cpu_reference(cpu_cand, manifest, bench_img);
        let mut rows = Vec::new();
        let mut per_device: Vec<(DeviceKind, Vec<PrecisionEval>)> = Vec::new();

        for c in candidates {
            let label = NsfwDevicePlan::label(&c.device);
            let mut evals = Vec::new();
            for &prec in &nsfw_precision::order("auto", c.device.kind) {
                let file = manifest.file_for_precision(
                    &manifest
                        .filter
                        .as_ref()
                        .map_or_else(|| "model.onnx".to_string(), |f| f.file.clone()),
                    Some(prec),
                    c.backend.is_onnx_backend(),
                );
                if !manifest.files.is_empty() && !manifest.has_file(&file) {
                    continue;
                }
                let (eval, _) = Self::bench_one(c, manifest, prec, bench_img, fp32_ref, runs);
                rows.push(NsfwBenchRow {
                    device: label.clone(),
                    ep: c.device.ep.clone(),
                    precision: prec.to_string(),
                    ok: eval.ok,
                    ms: eval.ms,
                    diff: eval.diff,
                    error: eval.error.clone(),
                    chosen: false,
                    mem_mb: eval.mem_mb,
                });
                evals.push(eval);
            }
            per_device.push((c.device.kind, evals));
        }
        let flat: Vec<(usize, usize)> = per_device
            .iter()
            .enumerate()
            .flat_map(|(i, (_, evals))| {
                evals
                    .iter()
                    .enumerate()
                    .filter(|(_, e)| e.ok && e.ms > 0.0)
                    .map(move |(j, _)| (i, j))
            })
            .collect();
        let options: Vec<br_contracts::hw_balance::BalanceOption> = flat
            .iter()
            .map(|&(i, j)| {
                let e = &per_device[i].1[j];
                crate::engine::balance::row(
                    br_contracts::model_pick::KIND_NSFW,
                    crate::engine::balance::class_of(&candidates[i].device),
                    Some(&e.precision),
                    "nsfw",
                    2,
                    e.ms,
                    e.mem_mb,
                    0.0,
                )
            })
            .collect();
        let balanced = balance.and_then(|f| f(&options)).and_then(|k| flat.get(k).copied());
        let best = balanced
            .or_else(|| nsfw_precision::pick_device_in_budget(&per_device, budget_mb))
            .map(|(i, j)| {
            let c = &candidates[i];
            let e = &per_device[i].1[j];
            (
                NsfwChosen {
                    device_id: c.device.id.clone(),
                    ep: c.device.ep.clone(),
                    precision: e.precision.clone(),
                    ms: e.ms,
                    mem_mb: e.mem_mb,
                },
                NsfwDevicePlan::label(&c.device),
            )
        });
        mark_chosen(
            &mut rows,
            best.as_ref().map(|(c, _)| c),
            best.as_ref().map(|(_, l)| l.as_str()),
        );
        (rows, best.map(|(c, _)| c))
    }

    fn try_load_one(
        c: &NsfwCandidate,
        manifest: &ModelManifest,
        precision: &str,
    ) -> Result<NsfwFilter, WorkerError> {
        let mut filter = NsfwFilter::new(
            Arc::clone(&c.backend),
            c.device.clone(),
            manifest.clone(),
            precision,
            c.cache_dir.clone(),
        )?;
        filter.warm_up()?;
        Ok(filter)
    }

    fn probe_one(
        c: &NsfwCandidate,
        manifest: &ModelManifest,
        precision: &str,
        bench_img: &RgbImage,
        fp32_cpu_ref: Option<(f64, f64)>,
        loaded: &mut HashMap<String, NsfwFilter>,
    ) -> PrecisionEval {
        let (mut eval, filter) = Self::bench_one(c, manifest, precision, bench_img, fp32_cpu_ref, 3);
        eval.mem_mb = None;
        if eval.ok && let Some(filter) = filter {
            loaded.insert(precision.to_string(), filter);
        }
        eval
    }

    fn bench_one(
        c: &NsfwCandidate,
        manifest: &ModelManifest,
        precision: &str,
        bench_img: &RgbImage,
        fp32_cpu_ref: Option<(f64, f64)>,
        runs: usize,
    ) -> (PrecisionEval, Option<NsfwFilter>) {
        let before = crate::memory::bench_before(crate::memory::own_private_mb());
        let mut filter = match Self::try_load_one(c, manifest, precision) {
            Ok(f) => f,
            Err(e) => {
                let failed = PrecisionEval {
                    precision: precision.into(),
                    ok: false,
                    ms: 0.0,
                    diff: None,
                    error: Some(Self::fmt_err(&c.device, &e)),
                    mem_mb: None,
                };
                return (failed, None);
            }
        };
        let (ok, ms, diff, error) =
            Self::time_runs(&mut filter, precision, bench_img, fp32_cpu_ref, runs.max(1));
        let after = crate::memory::own_private_mb();
        let mem_mb = (before > 0 && after > 0).then(|| (after - before).max(0) as f64);
        let eval = PrecisionEval {
            precision: precision.into(),
            ok,
            ms,
            diff,
            error,
            mem_mb,
        };
        (eval, Some(filter))
    }

    fn time_runs(
        filter: &mut NsfwFilter,
        precision: &str,
        bench_img: &RgbImage,
        fp32_cpu_ref: Option<(f64, f64)>,
        runs: usize,
    ) -> (bool, f64, Option<f64>, Option<String>) {
        let mut times = Vec::with_capacity(runs);
        let mut last_score = (0.0f64, 0.0f64);
        for _ in 0..runs {
            let t0 = Instant::now();
            match filter.score(bench_img) {
                Ok(s) => {
                    let elapsed = t0.elapsed().as_secs_f64() * 1000.0;
                    times.push(elapsed);
                    last_score = (s.nsfw, s.border);
                    if elapsed > NSFW_MAX_RUN_MS {
                        return (
                            false,
                            elapsed,
                            None,
                            Some(format!("nsfw {precision} exceeded {NSFW_MAX_RUN_MS:.0} ms ({elapsed:.0} ms)")),
                        );
                    }
                }
                Err(e) => {
                    return (
                        false,
                        0.0,
                        None,
                        Some(Self::fmt_err(filter.device(), &e)),
                    );
                }
            }
        }
        times.sort_by(f64::total_cmp);
        let median = times[times.len() / 2];
        let (within, diff) = nsfw_precision::within_tolerance_for(
            filter.device().is_experimental(),
            precision,
            last_score,
            fp32_cpu_ref,
        );
        // PRIVACY: reject any device/precision whose NSFW score drifts beyond tolerance against the FP32 CPU reference.
        if !within {
            let why = match diff {
                Some(d) => format!("nsfw {precision} drift {d} exceeds tolerance"),
                None => format!("nsfw {precision} has no CPU reference to check against"),
            };
            return (false, median, diff, Some(why));
        }
        (true, median, diff, None)
    }

    fn fmt_err(dev: &DeviceInfo, e: &WorkerError) -> String {
        match e {
            WorkerError::DeviceFailed(detail) => WorkerErrors::clean(detail),
            other => format!("{} {other}", dev.label()),
        }
    }
}

pub fn mark_chosen(rows: &mut [NsfwBenchRow], chosen: Option<&NsfwChosen>, label: Option<&str>) {
    let (Some(c), Some(label)) = (chosen, label) else {
        return;
    };
    for r in rows.iter_mut() {
        r.chosen = r.device == label && r.ep == c.ep && r.precision == c.precision;
    }
}
