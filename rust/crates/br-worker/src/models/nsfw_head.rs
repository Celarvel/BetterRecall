// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use std::collections::{BTreeMap, HashMap};

use crate::inference::{DeviceKind, HostTensor, IInferenceBackend, IInferenceSession};
use crate::models::catalog::ModelCatalog;
use crate::models::manifest::{HeadCalibration, ModelManifest, Platt};
use crate::protocol::WorkerError;

pub const LOGIT_08: f64 = 1.386_294_361_119_890_6;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HeadScore {
    pub p_yes: f64,
    pub p_border: f64,
    pub blocked: bool,
}

pub struct NsfwHead {
    session: Box<dyn IInferenceSession>,
    input: String,
    output: String,
    dim: usize,
    cal: BTreeMap<String, HeadCalibration>,
    block_borderline: bool,
    pub build: String,
    pub manifest_hash: String,
}

impl NsfwHead {
    pub fn load(
        cpu: &dyn IInferenceBackend,
        m: &ModelManifest,
        precision: Option<&str>,
    ) -> Result<Option<Self>, WorkerError> {
        let Some(spec) = m.nsfw_head.as_ref() else {
            return Ok(None);
        };
        let picked = precision
            .and_then(|p| spec.builds.get_key_value(p))
            .or_else(|| spec.builds.iter().next());
        let Some((build_name, build)) = picked else {
            return Err(WorkerError::Internal("nsfwHead has no builds".into()));
        };
        if m.is_absent(&build.file) || (!m.files.is_empty() && !m.has_file(&build.file)) {
            crate::models::needs::need(m, &[&build.file]);
            return Err(WorkerError::ModelNotInstalled(
                ModelCatalog::EMBEDDING_GEMMA.to_string(),
            ));
        }
        let dev = cpu
            .devices()
            .iter()
            .find(|d| d.kind == DeviceKind::Cpu)
            .ok_or_else(|| WorkerError::Internal("cpu backend has no CPU device".into()))?;
        let dim = if m.dim > 0 { m.dim as usize } else { 768 };
        let mut shapes = HashMap::new();
        shapes.insert(spec.input.clone(), vec![1, dim as i64]);
        let session = cpu.load(&m.path_of(&build.file), dev, None, Some(&shapes))?;
        Ok(Some(Self {
            session,
            input: spec.input.clone(),
            output: spec.output.clone(),
            dim,
            cal: build.calibration.clone(),
            block_borderline: spec.block_borderline,
            build: build_name.clone(),
            manifest_hash: m.hash.clone(),
        }))
    }

    pub fn p(score: f64, c: &Platt) -> f64 {
        let z = c.a * (score - c.t) + LOGIT_08;
        if z >= 0.0 {
            1.0 / (1.0 + (-z).exp())
        } else {
            let ez = z.exp();
            ez / (1.0 + ez)
        }
    }

    pub fn score(
        &self,
        v768: &[f32],
        tokens: i32,
        threshold: f64,
    ) -> Result<HeadScore, WorkerError> {
        if v768.len() != self.dim {
            return Err(WorkerError::Internal(format!(
                "nsfw head expects {}-d vector, got {}",
                self.dim,
                v768.len()
            )));
        }
        let cal = self.cal.get(&tokens.to_string()).ok_or_else(|| {
            WorkerError::Internal(format!("nsfw head has no calibration for {tokens} tokens"))
        })?;
        let tensor = HostTensor::f(self.input.clone(), v768.to_vec(), &[1, self.dim as i64]);
        let outp = self.session.run(&[tensor])?;
        let Some(scores) = outp.get(&self.output).and_then(|t| t.floats.as_ref()) else {
            return Err(WorkerError::Internal("nsfw head output missing".into()));
        };
        if scores.len() < 2 {
            return Err(WorkerError::Internal("nsfw head output short".into()));
        }
        let s_yes = scores[0] as f64;
        let s_border = scores[1] as f64;
        if !s_yes.is_finite() || !s_border.is_finite() {
            return Err(WorkerError::Internal("nsfw head output not finite".into()));
        }
        let p_yes = Self::p(s_yes, &cal.yes);
        let p_border = Self::p(s_border, &cal.border);
        let t = threshold.clamp(br_contracts::nsfw::THRESHOLD_MIN, br_contracts::nsfw::THRESHOLD_MAX);
        let blocked = p_yes >= t || (self.block_borderline && p_border >= t);
        Ok(HeadScore {
            p_yes,
            p_border,
            blocked,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inference::{DeviceInfo, TensorSpec, TensorType};
    use crate::models::manifest::{HeadBuild, NsfwHeadSpec};
    use std::path::Path;

    struct ArcHeadBackend {
        dev: DeviceInfo,
        scores: (f32, f32),
    }

    struct ArcHeadSession {
        dev: DeviceInfo,
        scores: (f32, f32),
        ins: Vec<TensorSpec>,
        outs: Vec<TensorSpec>,
    }

    impl IInferenceSession for ArcHeadSession {
        fn device(&self) -> &DeviceInfo {
            &self.dev
        }
        fn inputs(&self) -> &[TensorSpec] {
            &self.ins
        }
        fn outputs(&self) -> &[TensorSpec] {
            &self.outs
        }
        fn run(&self, _inputs: &[HostTensor]) -> Result<HashMap<String, HostTensor>, WorkerError> {
            Ok(HashMap::from([(
                "scores".to_string(),
                HostTensor::f("scores", vec![self.scores.0, self.scores.1], &[1, 2]),
            )]))
        }
    }

    impl IInferenceBackend for ArcHeadBackend {
        fn name(&self) -> &str {
            "Fake"
        }
        fn version(&self) -> &str {
            "1"
        }
        fn npu_driver_version(&self) -> &str {
            ""
        }
        fn devices(&self) -> &[DeviceInfo] {
            std::slice::from_ref(&self.dev)
        }
        fn load(
            &self,
            _model_path: &Path,
            device: &DeviceInfo,
            _cache_dir: Option<&Path>,
            _static_shapes: Option<&HashMap<String, Vec<i64>>>,
        ) -> Result<Box<dyn IInferenceSession>, WorkerError> {
            Ok(Box::new(ArcHeadSession {
                dev: device.clone(),
                scores: self.scores,
                ins: vec![TensorSpec {
                    name: "vector".into(),
                    ty: TensorType::Float32,
                    shape: vec![1, 768],
                }],
                outs: vec![TensorSpec {
                    name: "scores".into(),
                    ty: TensorType::Float32,
                    shape: vec![1, 2],
                }],
            }))
        }
    }

    fn manifest_with_head(block_borderline: bool) -> ModelManifest {
        let mut cal = BTreeMap::new();
        cal.insert(
            "140".to_string(),
            HeadCalibration {
                yes: Platt { t: 0.0, a: 2.0 },
                border: Platt { t: 0.0, a: 2.0 },
            },
        );
        let mut builds = BTreeMap::new();
        builds.insert(
            "fp16".to_string(),
            HeadBuild {
                file: "nsfw_head.fp32.onnx".to_string(),
                calibration: cal,
            },
        );
        ModelManifest {
            name: "embeddinggemma-2".into(),
            dim: 768,
            nsfw_head: Some(NsfwHeadSpec {
                version: "1.1".into(),
                input: "vector".into(),
                output: "scores".into(),
                tokens: vec![140],
                block_borderline,
                builds,
            }),
            ..ModelManifest::default()
        }
    }

    #[test]
    fn p_at_t_is_0_8() {
        let _why = br_testwhy::why!("documented: NSFW head Platt calibration maps logit t to probability 0.8 via sigmoid(a*(s-t)+ln(4)) (agents.md 3.3)");
        let c = Platt { t: 1.25, a: 2.5 };
        assert!((NsfwHead::p(1.25, &c) - 0.8).abs() < 1e-9);
    }

    #[test]
    fn higher_threshold_blocks_less() {
        let _why = br_testwhy::why!("documented: higher privacy.nsfwThreshold blocks fewer frames on calibrated NSFW head scores (agents.md 3.3)");
        let b = ArcHeadBackend {
            dev: DeviceInfo::new(DeviceKind::Cpu, "CPU", "CPU", "CPU", None),
            scores: (-0.2, -5.0),
        };
        let head = NsfwHead::load(&b, &manifest_with_head(true), Some("fp16"))
            .unwrap()
            .unwrap();
        let v = vec![0.0f32; 768];
        let low = head.score(&v, 140, 0.5).unwrap();
        let high = head.score(&v, 140, 0.95).unwrap();
        assert!(low.blocked);
        assert!(!high.blocked);
    }

    #[test]
    fn border_ignored_when_block_borderline_false() {
        let _why = br_testwhy::why!("documented: NSFW head respects manifest blockBorderline flag when evaluating borderline scores (agents.md 3.3)");
        let b = ArcHeadBackend {
            dev: DeviceInfo::new(DeviceKind::Cpu, "CPU", "CPU", "CPU", None),
            scores: (-5.0, 2.0),
        };
        let v = vec![0.0f32; 768];
        let h_on = NsfwHead::load(&b, &manifest_with_head(true), Some("fp16"))
            .unwrap()
            .unwrap();
        assert!(h_on.score(&v, 140, 0.8).unwrap().blocked);

        let h_off = NsfwHead::load(&b, &manifest_with_head(false), Some("fp16"))
            .unwrap()
            .unwrap();
        assert!(!h_off.score(&v, 140, 0.8).unwrap().blocked);
    }

    #[test]
    fn missing_budget_fails_closed() {
        let _why = br_testwhy::why!("documented: NSFW head fails closed with Internal error when token budget lacks calibration entry (agents.md 3.3)");
        let b = ArcHeadBackend {
            dev: DeviceInfo::new(DeviceKind::Cpu, "CPU", "CPU", "CPU", None),
            scores: (-5.0, -5.0),
        };
        let head = NsfwHead::load(&b, &manifest_with_head(true), Some("fp16"))
            .unwrap()
            .unwrap();
        let err = head.score(&vec![0.0f32; 768], 70, 0.8).unwrap_err();
        assert!(matches!(err, WorkerError::Internal(_)));
    }

    #[test]
    fn threshold_clamped() {
        let _why = br_testwhy::why!("documented: privacy.nsfwThreshold is clamped to 0.3..=0.95 so out-of-range values cannot disable NSFW blocking (agents.md 3.3)");
        let b = ArcHeadBackend {
            dev: DeviceInfo::new(DeviceKind::Cpu, "CPU", "CPU", "CPU", None),
            scores: (0.9, -5.0),
        };
        let head = NsfwHead::load(&b, &manifest_with_head(true), Some("fp16"))
            .unwrap()
            .unwrap();
        let res = head.score(&vec![0.0f32; 768], 140, 0.99).unwrap();
        assert!(res.p_yes > 0.95 && res.p_yes < 0.99);
        assert!(res.blocked, "threshold 0.99 must clamp to 0.95");
    }

    #[test]
    fn threshold_starts_at_0_3() {
        let _why = br_testwhy::why!("0.8.0 decision: privacy.nsfwThreshold is used from 0.3 up (was 0.5); a stored 0.1 acts as 0.3, not as 0.1 and not as the default");
        let blocked = |s: f32, threshold: f64| {
            let b = ArcHeadBackend {
                dev: DeviceInfo::new(DeviceKind::Cpu, "CPU", "CPU", "CPU", None),
                scores: (s, -5.0),
            };
            let head = NsfwHead::load(&b, &manifest_with_head(false), Some("fp16")).unwrap().unwrap();
            let res = head.score(&vec![0.0f32; 768], 140, threshold).unwrap();
            (res.p_yes, res.blocked)
        };
        let (p_above, above) = blocked(-1.0, 0.3);
        assert!(p_above > 0.3 && p_above < 0.5 && above, "0.3 blocks {p_above}");
        assert!(!blocked(-1.0, 0.4).1, "{p_above} passes at 0.4");
        let (p_below, below) = blocked(-1.3, 0.1);
        assert!(p_below > 0.1 && p_below < 0.3 && !below, "0.1 acts as 0.3, so {p_below} passes");
        assert!(blocked(-1.0, 0.1).1, "0.1 blocks what 0.3 blocks");
    }
}
