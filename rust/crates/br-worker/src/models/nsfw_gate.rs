// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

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

const PROBE_RUNS: usize = 3;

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

pub struct NsfwGateLoad {
    pub gate: NsfwGate,
    pub probed: Option<NsfwChosen>,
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
        page: &RgbImage,
        fp32_cpu_ref: impl FnOnce() -> Option<(f64, f64)>,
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
            let fp32_cpu_ref = fp32_cpu_ref();
            for c in candidates {
                let started = Instant::now();
                let mut evals = Vec::new();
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
                    let eval = Self::probe_one(c, manifest, prec, page, fp32_cpu_ref, &mut loaded);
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
                    };
                    return Ok(NsfwGateLoad {
                        gate: Self {
                            device: c.device.clone(),
                            device_label: dev_label,
                            filter,
                        },
                        probed: Some(chosen),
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
        page: &RgbImage,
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
        let s = f.score(page).ok()?;
        Some((s.nsfw, s.border))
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
        page: &RgbImage,
        fp32_cpu_ref: Option<(f64, f64)>,
        loaded: &mut HashMap<String, NsfwFilter>,
    ) -> PrecisionEval {
        let (ok, ms, diff, error) = match Self::try_load_one(c, manifest, precision) {
            Ok(mut filter) => {
                let res = Self::time_runs(&mut filter, precision, page, fp32_cpu_ref, PROBE_RUNS);
                if res.0 {
                    loaded.insert(precision.to_string(), filter);
                }
                res
            }
            Err(e) => (false, 0.0, None, Some(Self::fmt_err(&c.device, &e))),
        };
        PrecisionEval { precision: precision.into(), ok, ms, diff, error }
    }

    fn time_runs(
        filter: &mut NsfwFilter,
        precision: &str,
        page: &RgbImage,
        fp32_cpu_ref: Option<(f64, f64)>,
        runs: usize,
    ) -> (bool, f64, Option<f64>, Option<String>) {
        let mut times = Vec::with_capacity(runs);
        let mut last_score = (0.0f64, 0.0f64);
        for _ in 0..runs {
            let t0 = Instant::now();
            match filter.score(page) {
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
