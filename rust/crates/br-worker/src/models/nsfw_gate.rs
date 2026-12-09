// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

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

/// One NSFW filter candidate: a device, its backend, and optional compiled-model cache dir (OpenVINO only).
pub struct NsfwCandidate {
    pub device: DeviceInfo,
    pub backend: Arc<dyn IInferenceBackend>,
    pub cache_dir: Option<PathBuf>,
}

/// Outcome of loading [`NsfwGate`], including any fresh auto-precision probe rows for `cache\nsfw.json`.
pub struct NsfwGateLoad {
    pub gate: NsfwGate,
    pub probed: Option<(NsfwChosen, Vec<NsfwBenchRow>)>,
}

/// The Celarvel NSFW Filter 1.0 CNN gate on a chosen device + precision.
pub struct NsfwGate {
    pub device: DeviceInfo,
    pub device_label: String,
    pub filter: NsfwFilter,
}

impl NsfwGate {
    /// Tries `candidates` and precisions according to `precision_setting` (`"auto" | "fp32" | "fp16" | "int8"`).
    /// Under `"auto"`, honours `cached` if valid, otherwise probes all available precisions on the first
    /// device that loads and picks via [`nsfw_precision::pick_auto`].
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

        // 1. Try cached choice first when under `auto`.
        if is_auto && let Some(cc) = cached
            && let Some(c) = candidates.iter().find(|c| c.device.id == cc.device_id)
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

        // 2. Auto probe on the first device that loads any precision.
        if is_auto {
            for c in candidates {
                let started = Instant::now();
                let mut evals = Vec::new();
                let mut rows = Vec::new();
                let mut loaded: HashMap<String, NsfwFilter> = HashMap::new();
                let dev_label = NsfwDevicePlan::label(&c.device);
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

        // 3. Explicit precision: try requested precision first, then accuracy fallback per candidate.
        for c in candidates {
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

    /// Computes the fp32 CPU reference frame score when `fp32` is present on `cpu`.
    pub fn fp32_cpu_reference(
        cpu: Option<&NsfwCandidate>,
        manifest: &ModelManifest,
        bench_img: &RgbImage,
    ) -> Option<(f64, f64)> {
        let c = cpu?;
        if c.device.kind != DeviceKind::Cpu {
            return None;
        }
        let mut f = Self::try_load_one(c, manifest, "fp32").ok()?;
        let s = f.score(bench_img).ok()?;
        Some((s.nsfw, s.border))
    }

    /// Benchmarks every candidate x precision present on disk (median of `runs` runs).
    pub fn bench_all(
        candidates: &[NsfwCandidate],
        manifest: &ModelManifest,
        bench_img: &RgbImage,
        runs: usize,
    ) -> (Vec<NsfwBenchRow>, Option<NsfwChosen>) {
        let cpu_cand = candidates.iter().find(|c| c.device.kind == DeviceKind::Cpu);
        let fp32_ref = Self::fp32_cpu_reference(cpu_cand, manifest, bench_img);
        let mut rows = Vec::new();
        let mut best: Option<(NsfwChosen, PrecisionEval, DeviceKind)> = None;
        let mut best_label: Option<String> = None;

        for c in candidates {
            let label = NsfwDevicePlan::label(&c.device);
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
                let eval = Self::bench_one(c, manifest, prec, bench_img, fp32_ref, runs);
                rows.push(NsfwBenchRow {
                    device: label.clone(),
                    ep: c.device.ep.clone(),
                    precision: prec.to_string(),
                    ok: eval.ok,
                    ms: eval.ms,
                    diff: eval.diff,
                    error: eval.error.clone(),
                    chosen: false,
                });
                if eval.ok && best.is_none() {
                    // Pick per-device winner in candidate order, preferring pick_auto on the first passing device.
                    let chosen = NsfwChosen {
                        device_id: c.device.id.clone(),
                        ep: c.device.ep.clone(),
                        precision: prec.to_string(),
                        ms: eval.ms,
                    };
                    best = Some((chosen, eval, c.device.kind));
                    best_label = Some(label.clone());
                }
            }
            // Refine winner across precisions of the first passing device using pick_auto.
            if let Some((ref mut best_chosen, _, dev_kind)) = best
                && best_chosen.device_id == c.device.id
            {
                let dev_evals: Vec<PrecisionEval> = rows
                    .iter()
                    .rev()
                    .take_while(|r| r.device == label && r.ep == c.device.ep)
                    .map(|r| PrecisionEval {
                        precision: r.precision.clone(),
                        ok: r.ok,
                        ms: r.ms,
                        diff: r.diff,
                        error: r.error.clone(),
                    })
                    .collect();
                if let Some(winner) = nsfw_precision::pick_auto(&dev_evals, dev_kind) {
                    best_chosen.precision = winner.precision.clone();
                    best_chosen.ms = winner.ms;
                }
            }
        }
        let best = best.map(|(c, _, _)| c);
        mark_chosen(&mut rows, best.as_ref(), best_label.as_deref());
        (rows, best)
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
        let mut filter = match Self::try_load_one(c, manifest, precision) {
            Ok(f) => f,
            Err(e) => {
                return PrecisionEval {
                    precision: precision.into(),
                    ok: false,
                    ms: 0.0,
                    diff: None,
                    error: Some(Self::fmt_err(&c.device, &e)),
                };
            }
        };
        let (ok, ms, diff, error) = Self::time_runs(&mut filter, precision, bench_img, fp32_cpu_ref, 3);
        if ok {
            loaded.insert(precision.to_string(), filter);
        }
        PrecisionEval {
            precision: precision.into(),
            ok,
            ms,
            diff,
            error,
        }
    }

    fn bench_one(
        c: &NsfwCandidate,
        manifest: &ModelManifest,
        precision: &str,
        bench_img: &RgbImage,
        fp32_cpu_ref: Option<(f64, f64)>,
        runs: usize,
    ) -> PrecisionEval {
        let mut filter = match Self::try_load_one(c, manifest, precision) {
            Ok(f) => f,
            Err(e) => {
                return PrecisionEval {
                    precision: precision.into(),
                    ok: false,
                    ms: 0.0,
                    diff: None,
                    error: Some(Self::fmt_err(&c.device, &e)),
                };
            }
        };
        let (ok, ms, diff, error) =
            Self::time_runs(&mut filter, precision, bench_img, fp32_cpu_ref, runs.max(1));
        PrecisionEval {
            precision: precision.into(),
            ok,
            ms,
            diff,
            error,
        }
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
        let (within, diff) = nsfw_precision::within_tolerance(precision, last_score, fp32_cpu_ref);
        if !within {
            return (
                false,
                median,
                diff,
                Some(format!(
                    "nsfw {precision} drift {} exceeds tolerance",
                    diff.unwrap_or(0.0)
                )),
            );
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
