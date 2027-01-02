// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use crate::ZeroOnDrop;
use crate::inference::{DeviceInfo, HostTensor, IInferenceBackend, IInferenceSession};
use crate::models::image_pipeline::{ImagePipeline, RgbImage};
use crate::models::manifest::{FilterThresholds, ModelManifest, NsfwFilterSpec};
use crate::protocol::WorkerError;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FilterScore {
    pub nsfw: f64,
    pub border: f64,
    pub blocked: bool,
}

pub struct NsfwFilter {
    sessions: HashMap<(i32, i32), Box<dyn IInferenceSession>>,
    backend: Arc<dyn IInferenceBackend>,
    device: DeviceInfo,
    cache_dir: Option<PathBuf>,
    spec: NsfwFilterSpec,
    pub precision: String,
    pub file: String,
    thresholds: FilterThresholds,
    pub manifest: ModelManifest,
    pub ran: bool,
}

impl NsfwFilter {
    pub fn new(
        backend: Arc<dyn IInferenceBackend>,
        device: DeviceInfo,
        manifest: ModelManifest,
        precision: &str,
        cache_dir: Option<PathBuf>,
    ) -> Result<Self, WorkerError> {
        let spec = manifest
            .filter
            .clone()
            .ok_or_else(|| WorkerError::Internal("nsfw-filter manifest lacks filter".into()))?;
        let file = manifest.file_for_precision(
            &spec.file,
            Some(precision),
            backend.is_onnx_backend(),
        );
        if manifest.is_absent(&file) || (!manifest.files.is_empty() && !manifest.has_file(&file)) {
            crate::models::needs::need(&manifest, &[&file]);
            return Err(WorkerError::DeviceFailed(format!(
                "nsfw graph {file} {}",
                crate::models::embedder::ABSENT_GRAPH
            )));
        }
        let thresholds = spec
            .thresholds
            .get(precision)
            .cloned()
            .unwrap_or_default();
        let mut filter = Self {
            sessions: HashMap::new(),
            backend,
            device,
            cache_dir,
            spec,
            precision: precision.to_string(),
            file,
            thresholds,
            manifest,
            ran: false,
        };
        let (pw, ph) = (filter.spec.pad[0], filter.spec.pad[1]);
        filter.session_for(pw, ph)?;
        Ok(filter)
    }

    pub fn device(&self) -> &DeviceInfo {
        &self.device
    }

    fn session_for(&mut self, pad_w: i32, pad_h: i32) -> Result<&dyn IInferenceSession, WorkerError> {
        if !self.sessions.contains_key(&(pad_w, pad_h)) {
            let mut shapes = HashMap::new();
            shapes.insert(
                self.spec.input.clone(),
                vec![1, 3, pad_h as i64, pad_w as i64],
            );
            let sess = self.backend.load(
                &self.manifest.path_of(&self.file),
                &self.device,
                self.cache_dir.as_deref(),
                Some(&shapes),
            )?;
            self.sessions.insert((pad_w, pad_h), sess);
        }
        Ok(self.sessions.get(&(pad_w, pad_h)).expect("session inserted").as_ref())
    }

    pub fn input(img: &RgbImage, spec: &NsfwFilterSpec) -> (Vec<f32>, i32, i32) {
        let portrait = img.height > img.width;
        let (fw, fh) = if portrait {
            (spec.fit[1], spec.fit[0])
        } else {
            (spec.fit[0], spec.fit[1])
        };
        let (pw, ph) = if portrait {
            (spec.pad[1], spec.pad[0])
        } else {
            (spec.pad[0], spec.pad[1])
        };
        let w = img.width.max(1) as f64;
        let h = img.height.max(1) as f64;
        let s = (fw as f64 / w).min(fh as f64 / h).min(1.0);
        let resized = if s < 1.0 {
            let nw = (w * s).round().max(1.0) as i32;
            let nh = (h * s).round().max(1.0) as i32;
            Some(ZeroOnDrop::new(ImagePipeline::resize(
                img,
                nw,
                nh,
                &spec.resample,
            )))
        } else {
            None
        };
        let src: &RgbImage = resized.as_deref().unwrap_or(img);
        let nw = src.width.min(pw).max(0) as usize;
        let nh = src.height.min(ph).max(0) as usize;
        let pw_u = pw.max(1) as usize;
        let ph_u = ph.max(1) as usize;
        let plane = pw_u * ph_u;
        let mut buf = vec![0.0f32; 3 * plane];
        let src_w = src.width.max(1) as usize;
        let rescale = spec.rescale;
        for y in 0..nh {
            let row_src = y * src_w * 3;
            let row_dst = y * pw_u;
            for x in 0..nw {
                let si = row_src + x * 3;
                let di = row_dst + x;
                buf[di] = (src.rgb[si] as f32) * rescale;
                buf[plane + di] = (src.rgb[si + 1] as f32) * rescale;
                buf[2 * plane + di] = (src.rgb[si + 2] as f32) * rescale;
            }
        }
        (buf, pw, ph)
    }

    pub fn warm_up(&mut self) -> Result<(), WorkerError> {
        let (pw, ph) = (self.spec.pad[0], self.spec.pad[1]);
        let zeros = vec![0.0f32; 3 * (pw as usize) * (ph as usize)];
        let (nsfw, border) = self.run_raw(zeros, pw, ph)?;
        if !nsfw.is_finite() || !border.is_finite() {
            return Err(WorkerError::DeviceFailed(format!(
                "{} nsfw filter output not finite",
                self.device.label()
            )));
        }
        Ok(())
    }

    pub fn score(&mut self, img: &RgbImage) -> Result<FilterScore, WorkerError> {
        let (buf, pw, ph) = Self::input(img, &self.spec);
        let (nsfw, border) = self.run_raw(buf, pw, ph)?;
        if !nsfw.is_finite() || !border.is_finite() {
            return Err(WorkerError::DeviceFailed(format!(
                "{} nsfw filter output not finite",
                self.device.label()
            )));
        }
        let blocked = nsfw >= self.thresholds.nsfw
            || (self.spec.block_borderline && border >= self.thresholds.border);
        Ok(FilterScore {
            nsfw,
            border,
            blocked,
        })
    }

    fn run_raw(&mut self, buf: Vec<f32>, pw: i32, ph: i32) -> Result<(f64, f64), WorkerError> {
        let input_name = self.spec.input.clone();
        let output_name = self.spec.frame_output.clone();
        let input = HostTensor::f(input_name, buf, &[1, 3, ph as i64, pw as i64]);
        let outp = self.session_for(pw, ph)?.run(&[input])?;
        let Some(frame) = outp.get(&output_name).and_then(|t| t.floats.as_ref()) else {
            return Err(WorkerError::DeviceFailed(
                "nsfw filter frame output missing".into(),
            ));
        };
        if frame.len() < 2 {
            return Err(WorkerError::DeviceFailed(
                "nsfw filter frame output short".into(),
            ));
        }
        Ok((frame[0] as f64, frame[1] as f64))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inference::{DeviceKind, TensorSpec, TensorType};
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::sync::Mutex;

    fn default_spec() -> NsfwFilterSpec {
        let mut thresholds = BTreeMap::new();
        thresholds.insert(
            "fp32".to_string(),
            FilterThresholds {
                nsfw: 0.7,
                border: 0.8,
            },
        );
        thresholds.insert(
            "fp16".to_string(),
            FilterThresholds {
                nsfw: 0.7,
                border: 0.8,
            },
        );
        thresholds.insert(
            "int8".to_string(),
            FilterThresholds {
                nsfw: 0.45,
                border: 0.65,
            },
        );
        NsfwFilterSpec {
            thresholds,
            ..NsfwFilterSpec::default()
        }
    }

    #[test]
    fn input_landscape_1920x1080() {
        let _why = br_testwhy::why!("documented: NSFW filter fits landscape frames into 1280x720 and zero-pads to 1280x736 with bilinear rescale (agents.md 3.3)");
        let spec = default_spec();
        let img = RgbImage {
            width: 1920,
            height: 1080,
            rgb: vec![255u8; 1920 * 1080 * 3],
        };
        let (buf, pw, ph) = NsfwFilter::input(&img, &spec);
        assert_eq!((1280, 736), (pw, ph));
        assert_eq!(3 * 736 * 1280, buf.len());
        let plane = 1280 * 736;
        assert!(buf[720 * 1280..plane].iter().all(|&v| v == 0.0));
        assert!((buf[0] - 1.0).abs() < 1e-3);
    }

    #[test]
    fn input_portrait() {
        let _why = br_testwhy::why!("documented: NSFW filter fits portrait frames into 720x1280 and zero-pads to 736x1280 (agents.md 3.3)");
        let spec = default_spec();
        let img = RgbImage {
            width: 1080,
            height: 1920,
            rgb: vec![255u8; 1080 * 1920 * 3],
        };
        let (buf, pw, ph) = NsfwFilter::input(&img, &spec);
        assert_eq!((736, 1280), (pw, ph));
        assert_eq!(3 * 736 * 1280, buf.len());
        for y in 0..1280 {
            let row = y * 736;
            assert!(buf[row + 720..row + 736].iter().all(|&v| v == 0.0));
            assert!((buf[row] - 1.0).abs() < 1e-3);
        }
    }

    #[test]
    fn input_small_not_upscaled() {
        let _why = br_testwhy::why!("documented: NSFW filter does not upscale frames smaller than 1280x720 and zero-pads remaining area (agents.md 3.3)");
        let spec = default_spec();
        let img = RgbImage {
            width: 800,
            height: 600,
            rgb: vec![255u8; 800 * 600 * 3],
        };
        let (buf, pw, ph) = NsfwFilter::input(&img, &spec);
        assert_eq!((1280, 736), (pw, ph));
        assert!((buf[799] - 1.0).abs() < 1e-5);
        assert_eq!(0.0, buf[800]);
        assert!((buf[599 * 1280] - 1.0).abs() < 1e-5);
        assert_eq!(0.0, buf[600 * 1280]);
    }

    #[test]
    fn input_16x10() {
        let _why = br_testwhy::why!("documented: NSFW filter preserves aspect ratio when fitting 16:10 frames into 1280x720 and zero-pads right and bottom (agents.md 3.3)");
        let spec = default_spec();
        let img = RgbImage {
            width: 1280,
            height: 800,
            rgb: vec![255u8; 1280 * 800 * 3],
        };
        let (buf, pw, ph) = NsfwFilter::input(&img, &spec);
        assert_eq!((1280, 736), (pw, ph));
        assert!((buf[1151] - 1.0).abs() < 1e-3);
        assert_eq!(0.0, buf[1152]);
        assert!((buf[719 * 1280] - 1.0).abs() < 1e-3);
        assert_eq!(0.0, buf[720 * 1280]);
    }

    struct FixedScoreBackend {
        scores: Mutex<(f32, f32)>,
        dev: DeviceInfo,
    }

    impl FixedScoreBackend {
        fn new(nsfw: f32, border: f32) -> Arc<Self> {
            Arc::new(Self {
                scores: Mutex::new((nsfw, border)),
                dev: DeviceInfo::new(DeviceKind::Cpu, "CPU", "Fake CPU", "CPU", None),
            })
        }
    }

    struct FixedScoreSession {
        dev: DeviceInfo,
        nsfw: f32,
        border: f32,
        ins: Vec<TensorSpec>,
        outs: Vec<TensorSpec>,
    }

    impl IInferenceSession for FixedScoreSession {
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
                "frame".to_string(),
                HostTensor::f("frame", vec![self.nsfw, self.border], &[1, 2]),
            )]))
        }
    }

    impl IInferenceBackend for FixedScoreBackend {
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
        fn is_onnx_backend(&self) -> bool {
            true
        }
        fn load(
            &self,
            _model_path: &Path,
            device: &DeviceInfo,
            _cache_dir: Option<&Path>,
            _static_shapes: Option<&HashMap<String, Vec<i64>>>,
        ) -> Result<Box<dyn IInferenceSession>, WorkerError> {
            let (nsfw, border) = *self.scores.lock().unwrap();
            Ok(Box::new(FixedScoreSession {
                dev: device.clone(),
                nsfw,
                border,
                ins: vec![TensorSpec {
                    name: "image".into(),
                    ty: TensorType::Float32,
                    shape: vec![1, 3, 736, 1280],
                }],
                outs: vec![TensorSpec {
                    name: "frame".into(),
                    ty: TensorType::Float32,
                    shape: vec![1, 2],
                }],
            }))
        }
    }

    fn test_manifest() -> ModelManifest {
        ModelManifest {
            name: "nsfw-filter".into(),
            precisions: vec!["fp32".into(), "fp16".into(), "int8".into()],
            filter: Some(default_spec()),
            ..ModelManifest::default()
        }
    }

    fn small_img() -> RgbImage {
        RgbImage {
            width: 8,
            height: 8,
            rgb: vec![128; 8 * 8 * 3],
        }
    }

    #[test]
    fn a_filter_file_that_was_only_tried_is_not_asked_for() {
        let _why = br_testwhy::why!("sweep 24 D2: Home asked for 46.1 MB of filter files although the filter worked, because the comparison with fp32 noted the missing file as needed and nothing took the note back");
        let base = std::env::var_os("BR_TEST_TMP").map_or_else(std::env::temp_dir, PathBuf::from);
        let home = base.join(format!("br-filter-need-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("cache")).unwrap();
        crate::models::needs::init_thread(home.clone());
        let mut m = test_manifest();
        m.dir = home.join("nsfw-filter");
        m.files = vec![crate::models::manifest::ManifestFile { file: "other.int8.onnx".into(), size: 1, ..Default::default() }];
        let needed = || br_contracts::ModelFileList::load(&br_contracts::DataPaths::models_needed(&home)).components.contains_key("nsfw-filter");
        let b = FixedScoreBackend::new(0.1, 0.1);
        let mut device = b.devices()[0].clone();
        device.kind = crate::inference::DeviceKind::Cpu;
        let cpu = crate::models::nsfw_gate::NsfwCandidate { device: device.clone(), backend: b.clone(), cache_dir: None, precision: None };
        assert!(crate::models::nsfw_gate::NsfwGate::fp32_cpu_reference(Some(&cpu), &m, &small_img()).is_none());
        assert!(!needed(), "a comparison needs no file");
        assert!(NsfwFilter::new(b, device, m.clone(), "fp16", None).is_err());
        assert!(needed(), "a file the user chose is asked for");
        crate::models::needs::not_needed(&m);
        assert!(!needed(), "the filter works, so nothing is asked for");
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn blocks_on_nsfw_only() {
        let _why = br_testwhy::why!("documented: NSFW filter blocks when frame nsfw score meets fp32/fp16 0.7 threshold regardless of border score (agents.md 3.3)");
        let b = FixedScoreBackend::new(0.75, 0.2);
        let dev = b.devices()[0].clone();
        let mut f = NsfwFilter::new(b, dev, test_manifest(), "fp32", None).unwrap();
        let s = f.score(&small_img()).unwrap();
        assert!(s.blocked);
    }

    #[test]
    fn blocks_on_border_only() {
        let _why = br_testwhy::why!("documented: NSFW filter blocks when frame border score meets fp32/fp16 0.8 threshold (agents.md 3.3)");
        let b = FixedScoreBackend::new(0.1, 0.85);
        let dev = b.devices()[0].clone();
        let mut f = NsfwFilter::new(b, dev, test_manifest(), "fp32", None).unwrap();
        let s = f.score(&small_img()).unwrap();
        assert!(s.blocked);
    }

    #[test]
    fn int8_uses_own_thresholds() {
        let _why = br_testwhy::why!("documented: NSFW filter int8 uses lower thresholds (0.45 nsfw, 0.65 border) than fp32/fp16 (0.7/0.8) (agents.md 3.3)");
        let b_int8 = FixedScoreBackend::new(0.5, 0.5);
        let dev = b_int8.devices()[0].clone();
        let mut f_int8 = NsfwFilter::new(b_int8, dev.clone(), test_manifest(), "int8", None).unwrap();
        assert!(f_int8.score(&small_img()).unwrap().blocked);

        let b_fp32 = FixedScoreBackend::new(0.5, 0.5);
        let mut f_fp32 = NsfwFilter::new(b_fp32, dev, test_manifest(), "fp32", None).unwrap();
        assert!(!f_fp32.score(&small_img()).unwrap().blocked);
    }

    #[test]
    fn a_saved_choice_that_fails_is_replaced_only_by_a_checked_device_s26_d1() {
        let _why = br_testwhy::why!("sweep 26 D1: when the saved device of the image filter no longer worked, the next one was taken without a comparison with the processor, so a device that scores every picture as harmless could be chosen; the comparison is made whenever a device is chosen again");
        use crate::inference::nsfw_precision::NsfwChosen;
        use crate::models::nsfw_gate::{NsfwCandidate, NsfwGate};
        let candidate = |kind, id: &str, score: f32, precision: Option<&str>| NsfwCandidate {
            device: DeviceInfo::new(kind, id, id, "Fake", None),
            backend: FixedScoreBackend::new(score, 0.1),
            cache_dir: None,
            precision: precision.map(str::to_string),
        };
        let candidates = [
            candidate(DeviceKind::Npu, "broken", f32::NAN, None),
            candidate(DeviceKind::Gpu, "wrong", 0.0, Some("fp16")),
            candidate(DeviceKind::Cpu, "cpu", 0.9, None),
        ];
        let load = |saved: &str, precision: &str| {
            let chosen = NsfwChosen { device_id: saved.into(), ep: "Fake".into(), precision: precision.into() };
            let compared = std::cell::Cell::new(false);
            let got = NsfwGate::load(&candidates, &test_manifest(), "auto", Some(&chosen), &small_img(), || {
                compared.set(true);
                Some((f64::from(0.9f32), f64::from(0.1f32)))
            })
            .unwrap();
            (got.gate.device.id.clone(), got.probed.is_some(), compared.get())
        };
        assert_eq!(("cpu".to_string(), true, true), load("broken", "fp16"));
        assert_eq!(("cpu".to_string(), true, true), load("gone", "fp16"));
        assert_eq!(("cpu".to_string(), false, false), load("cpu", "fp32"), "a saved choice that works needs no comparison");
    }
}
