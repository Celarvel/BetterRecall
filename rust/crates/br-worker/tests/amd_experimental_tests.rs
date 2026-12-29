//! AMD devices (0.5.0, Experimental): picked only after the golden check passes on this PC.

mod common;

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use br_worker::engine::{IWorkerEngine, RealEngine};
use br_worker::inference::device_selection::{DeviceChoice, DevicePolicy};
use br_worker::inference::nsfw_plan::NsfwDevicePlan;
use br_worker::inference::nsfw_precision::within_tolerance_for;
use br_worker::inference::onnx::OnnxBackend;
use br_worker::inference::{
    DeviceInfo, DeviceKind, HostTensor, IInferenceBackend, IInferenceSession, TensorSpec,
};
use br_worker::protocol::WorkerError;
use common::{ScopedDir, dev};

fn amd_npu() -> DeviceInfo {
    dev(
        DeviceKind::Npu,
        "AMD:VitisAI:npu:1",
        "AMD NPU (Experimental)",
        "Plugin:VitisAIExecutionProvider",
        None,
    )
}

fn amd_gpu() -> DeviceInfo {
    dev(
        DeviceKind::Gpu,
        "AMD:AMDGPU:gpu:2",
        "AMD GPU (Experimental)",
        "Plugin:AMDGPUExecutionProvider",
        None,
    )
}

struct Reversed {
    inner: Box<dyn IInferenceSession>,
    device: DeviceInfo,
}

impl IInferenceSession for Reversed {
    fn device(&self) -> &DeviceInfo {
        &self.device
    }
    fn inputs(&self) -> &[TensorSpec] {
        self.inner.inputs()
    }
    fn outputs(&self) -> &[TensorSpec] {
        self.inner.outputs()
    }
    fn run(&self, inputs: &[HostTensor]) -> Result<HashMap<String, HostTensor>, WorkerError> {
        let mut out = self.inner.run(inputs)?;
        for t in out.values_mut() {
            if let Some(f) = t.floats.as_mut() {
                f.reverse();
            }
        }
        Ok(out)
    }
}

struct AmdFakeBackend {
    cpu: OnnxBackend,
    devices: Vec<DeviceInfo>,
    wrong_output: bool,
}

impl AmdFakeBackend {
    fn new(wrong_output: bool) -> Self {
        Self {
            cpu: OnnxBackend::new(true).expect("OnnxBackend"),
            devices: vec![amd_npu(), dev(DeviceKind::Cpu, "CPU", "CPU", "CPU", None)],
            wrong_output,
        }
    }
}

impl IInferenceBackend for AmdFakeBackend {
    fn name(&self) -> &str {
        "ONNX Runtime"
    }
    fn version(&self) -> &str {
        "1"
    }
    fn npu_driver_version(&self) -> &str {
        ""
    }
    fn devices(&self) -> &[DeviceInfo] {
        &self.devices
    }
    fn is_onnx_backend(&self) -> bool {
        true
    }
    fn load(
        &self,
        model_path: &Path,
        device: &DeviceInfo,
        _cache_dir: Option<&Path>,
        static_shapes: Option<&HashMap<String, Vec<i64>>>,
    ) -> Result<Box<dyn IInferenceSession>, WorkerError> {
        let cpu_dev = self.cpu.devices().last().unwrap();
        let inner = self.cpu.load(model_path, cpu_dev, None, static_shapes)?;
        if device.is_experimental() && self.wrong_output {
            return Ok(Box::new(Reversed {
                inner,
                device: device.clone(),
            }));
        }
        Ok(inner)
    }
}

fn bench_with(wrong_output: bool, tag: &str) -> (br_contracts::BenchResult, String) {
    let dir = ScopedDir::new(tag);
    let models = dir.path().join("models");
    common::install_embedding_gemma(&models, None);
    let s = common::test_settings(dir.path(), |x| {
        x.inference.embedding_model = "betterrecall".into();
        x.inference.amd_experimental = true;
        x.ocr.enabled = false;
        x.privacy.nsfw_filter = false;
    });
    let engine = RealEngine::with_backends(
        s,
        dir.path().to_path_buf(),
        Arc::new(AmdFakeBackend::new(wrong_output)),
        Arc::new(OnnxBackend::new(true).unwrap()),
    ).without_auto_placement();
    let r = engine.bench().expect("bench");
    let h = engine.hello(768).unwrap();
    (r, h.device)
}

#[test]
fn amd_device_that_fails_the_golden_check_is_never_picked() {
    let _why = br_testwhy::why!("documented: AMD experimental devices failing golden cosine check against CPU are rejected and never chosen (9ab40f7, agents.md 3.3)");
    let (r, device) = bench_with(true, "amd-wrong");
    let amd = r
        .devices
        .iter()
        .find(|d| d.ep == "Plugin:VitisAIExecutionProvider")
        .expect("AMD NPU was benchmarked");
    assert!(!amd.ok, "{amd:?}");
    assert_eq!("CPU", r.chosen);
    assert_eq!("CPU", device);
}

#[test]
fn amd_device_that_passes_is_picked_and_shown_experimental() {
    let _why = br_testwhy::why!("documented: AMD experimental devices passing golden check are chosen and reported with (Experimental) suffix (9ab40f7, agents.md 3.3)");
    let (r, device) = bench_with(false, "amd-right");
    let amd = r
        .devices
        .iter()
        .find(|d| d.ep == "Plugin:VitisAIExecutionProvider")
        .expect("AMD NPU was benchmarked");
    assert!(amd.ok, "{amd:?}");
    assert_eq!(Some("AMD NPU (Experimental)"), amd.adapter.as_deref());
    assert_eq!("NPU", r.chosen);
    assert_eq!("NPU (Experimental)", device);
}

#[test]
fn unchecked_results_do_not_count_for_amd_devices() {
    let _why = br_testwhy::why!("documented: experimental AMD devices fail closed unless golden check actually ran against CPU reference (9ab40f7, agents.md 3.3)");
    let cpu = dev(DeviceKind::Cpu, "CPU", "CPU", "CPU", None);
    let npu = amd_npu();
    assert!(DevicePolicy::accept_checked(true, false, &[&cpu]));
    assert!(!DevicePolicy::accept_checked(true, false, &[&npu]));
    assert!(!DevicePolicy::accept_checked(true, false, &[&cpu, &npu]));
    assert!(DevicePolicy::accept_checked(true, true, &[&npu]));
    assert!(!DevicePolicy::accept_checked(false, true, &[&npu]));
}

#[test]
fn nsfw_check_on_amd_needs_a_reference_and_holds_fp32_to_a_tolerance() {
    let _why = br_testwhy::why!("documented: PRIVACY (nsfw_precision.rs, nsfw_gate.rs) experimental NSFW fails closed without FP32 CPU ref and enforces tolerance (9ab40f7, agents.md 3.3)");
    assert_eq!(
        (true, None),
        within_tolerance_for(false, "fp32", (0.9, 0.1), None)
    );
    assert_eq!(
        (false, None),
        within_tolerance_for(true, "fp32", (0.9, 0.1), None)
    );
    assert!(within_tolerance_for(true, "fp32", (0.905, 0.1), Some((0.9, 0.1))).0);
    assert!(!within_tolerance_for(true, "fp32", (0.95, 0.1), Some((0.9, 0.1))).0);
    assert!(within_tolerance_for(false, "fp32", (0.95, 0.1), Some((0.9, 0.1))).0);
    assert!(within_tolerance_for(true, "int8", (0.95, 0.1), Some((0.9, 0.1))).0);
}

#[test]
fn nsfw_order_tries_amd_before_the_cpu_only_where_the_setting_allows() {
    let _why = br_testwhy::why!("documented: NsfwDevicePlan orders AMD plugin devices before CPU only when privacy.nsfwDevice allows that kind (9ab40f7, agents.md 3.3)");
    let cpu = dev(DeviceKind::Cpu, "CPU", "CPU", "CPU", None);
    let dml = dev(DeviceKind::Gpu, "DML:0", "Radeon", "DirectML", None);
    let all = [cpu.clone(), dml.clone(), amd_gpu(), amd_npu()];
    let ids = |list: Vec<DeviceInfo>| list.into_iter().map(|d| d.id).collect::<Vec<_>>();
    assert_eq!(
        vec!["DML:0", "AMD:VitisAI:npu:1", "AMD:AMDGPU:gpu:2", "CPU"],
        ids(NsfwDevicePlan::order("auto", &all))
    );
    assert_eq!(
        vec!["AMD:VitisAI:npu:1", "CPU"],
        ids(NsfwDevicePlan::order("npu", &all))
    );
    assert_eq!(
        vec!["DML:0", "AMD:AMDGPU:gpu:2", "CPU"],
        ids(NsfwDevicePlan::order("gpu", &all))
    );
    assert_eq!(vec!["CPU"], ids(NsfwDevicePlan::order("cpu", &all)));
    assert_eq!("AMD NPU (Experimental)", NsfwDevicePlan::label(&amd_npu()));
}

#[test]
fn chosen_amd_device_is_reported_with_the_suffix() {
    let _why = br_testwhy::why!("documented: DeviceChoice::shown_device appends (Experimental) only for Plugin:* AMD execution providers (9ab40f7, agents.md 3.3)");
    let c = DeviceChoice {
        device: "GPU".into(),
        device_id: "AMD:AMDGPU:gpu:2".into(),
        ep: "Plugin:AMDGPUExecutionProvider".into(),
        model: "embeddinggemma-2".into(),
        text_device_id: None,
        precision: None,
    };
    assert_eq!("GPU (Experimental)", c.shown_device());
    let dml = DeviceChoice {
        ep: "DirectML".into(),
        ..c
    };
    assert_eq!("GPU", dml.shown_device());
}

#[test]
fn amd_checked_names_devices_per_kind_and_model() {
    let _why = br_testwhy::why!("documented: amd-checked.json records AMD CPU-reference passes per kind and model hash and clears on failed re-check (88d0161, agents.md 3.3)");
    use br_worker::inference::amd_checked::AmdChecked;
    let dir = ScopedDir::new("amd-checked");
    let path = dir.path().join("cache").join("amd-checked.json");
    assert!(!AmdChecked::load(&path).passed("ocr", "h1", "AMD:VitisAI:npu:1"));
    AmdChecked::record(&path, "ocr", "h1", vec!["AMD:VitisAI:npu:1".to_string()]).unwrap();
    AmdChecked::record(&path, "ner", "h2", Vec::new()).unwrap();
    let c = AmdChecked::load(&path);
    assert!(c.passed("ocr", "h1", "AMD:VitisAI:npu:1"));
    assert!(!c.passed("ocr", "h1", "AMD:AMDGPU:gpu:2"));
    assert!(!c.passed("ocr", "h-new", "AMD:VitisAI:npu:1"), "a new model needs a new check");
    assert!(!c.passed("ner", "h2", "AMD:VitisAI:npu:1"));
    AmdChecked::record(&path, "ocr", "h1", Vec::new()).unwrap();
    assert!(!AmdChecked::load(&path).passed("ocr", "h1", "AMD:VitisAI:npu:1"), "a failed re-check drops it");
}
