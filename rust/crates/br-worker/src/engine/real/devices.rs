// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Which device and precision a model runs on.

use super::*;

impl RealState {
    pub(super) fn main_devices(&mut self) -> Vec<DeviceInfo> {
        let mut list = self.main_backend().map(|b| b.devices().to_vec()).unwrap_or_default();
        if card_watch::amd_closed() {
            let open: Vec<i32> = self.adapters().iter().map(|a| a.index).collect();
            list.retain(|d| d.ep != "DirectML" || open.contains(&OnnxBackend::dml_device_id(&d.id)));
        }
        list
    }

    pub(super) fn main_backend(&mut self) -> Result<Arc<dyn IInferenceBackend>, WorkerError> {
        if let Some(ref b) = self.main {
            return Ok(Arc::clone(b));
        }
        if let Some(ov) = OpenVinoBackend::try_create()
            && ov.devices().iter().any(|d| {
                d.kind != DeviceKind::Cpu || d.name.to_ascii_lowercase().contains("intel")
            })
        {
            let arc: Arc<dyn IInferenceBackend> = Arc::new(ov);
            self.main = Some(Arc::clone(&arc));
            return Ok(arc);
        }
        let ort: Arc<dyn IInferenceBackend> = Arc::new(OnnxBackend::new(false)?);
        self.main = Some(Arc::clone(&ort));
        Ok(ort)
    }

    pub(super) fn cpu_ort_backend(&mut self) -> Result<Arc<dyn IInferenceBackend>, WorkerError> {
        if let Some(ref b) = self.cpu_ort {
            return Ok(Arc::clone(b));
        }
        let ort: Arc<dyn IInferenceBackend> = Arc::new(OnnxBackend::new(true)?);
        self.cpu_ort = Some(Arc::clone(&ort));
        Ok(ort)
    }

    pub(super) fn amd_backend(&mut self) -> Option<Arc<dyn IInferenceBackend>> {
        let main = self.main_backend().ok()?;
        if main.is_onnx_backend() && main.devices().iter().any(DeviceInfo::is_experimental) {
            return Some(main);
        }
        if !self.s.amd_experimental || !self.probe_dml {
            return None;
        }
        if main.is_onnx_backend() {
            return Some(main);
        }
        if let Some(ref b) = self.gpu_ort {
            return Some(Arc::clone(b));
        }
        let ort: Arc<dyn IInferenceBackend> = Arc::new(OnnxBackend::new(false).ok()?);
        self.gpu_ort = Some(Arc::clone(&ort));
        Some(ort)
    }

    pub(super) fn amd_devices(&mut self) -> Vec<DeviceInfo> {
        let Some(b) = self.amd_backend() else {
            return Vec::new();
        };
        self.note_amd();
        b.devices()
            .iter()
            .filter(|d| d.is_experimental() && !crate::inference::onnx::amd_device_failed(&d.id))
            .cloned()
            .collect()
    }

    pub(super) fn note_amd(&self) {
        static NOTED: AtomicBool = AtomicBool::new(false);
        let Some(st) = crate::inference::onnx::amd_state() else {
            return;
        };
        if NOTED.swap(true, Ordering::AcqRel) {
            return;
        }
        let devices: Vec<serde_json::Value> = st
            .devices
            .iter()
            .map(|d| {
                serde_json::json!({
                    "id": d.id,
                    "name": d.name,
                    "ep": d.ep,
                    "kind": d.label(),
                })
            })
            .collect();
        let doc = serde_json::json!({
            "providers": st.providers,
            "registered": st.registered,
            "devices": devices,
            "errors": st.errors,
            "writtenUtc": Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true),
        });
        let path = DataPaths::amd_ep_cache(&self.home);
        if let Err(e) = serde_json::to_vec_pretty(&doc)
            .map_err(std::io::Error::other)
            .and_then(|json| br_contracts::atomic_file::write_unsynced(&path, &json))
        {
            Log::warn(&format!("amd-ep.json write failed: {}", e.kind()));
        }
    }

    pub(super) fn backend_for(&mut self, d: &DeviceInfo) -> Result<Arc<dyn IInferenceBackend>, WorkerError> {
        if d.is_experimental() {
            return self.amd_backend().ok_or_else(|| {
                WorkerError::DeviceFailed(format!("{} {} is off", d.label(), d.ep))
            });
        }
        if d.ep == "CPU"
            && self
                .main_backend()
                .ok()
                .is_none_or(|m| m.is_openvino_backend())
        {
            return self.cpu_ort_backend();
        }
        let main = self.main_backend()?;
        if d.ep == "DirectML" && !main.is_onnx_backend() {
            if let Some(ref b) = self.gpu_ort {
                return Ok(Arc::clone(b));
            }
            let ort: Arc<dyn IInferenceBackend> = Arc::new(OnnxBackend::new(false)?);
            self.gpu_ort = Some(Arc::clone(&ort));
            return Ok(ort);
        }
        Ok(main)
    }

    pub(super) fn embedder_backend(
        &mut self,
        d: &DeviceInfo,
        text_only: bool,
        precision: Option<&str>,
    ) -> Result<Arc<dyn IInferenceBackend>, WorkerError> {
        if (text_only || precision == Some("int8")) && d.kind == DeviceKind::Cpu {
            return self.cpu_ort_backend();
        }
        self.backend_for(d)
    }

    pub(super) fn precision_allowed_on(&mut self, d: &DeviceInfo, precision: &str) -> bool {
        precision != "int8"
            || d.kind == DeviceKind::Cpu
            || self.backend_for(d).is_ok_and(|b| b.is_onnx_backend())
    }

    pub(super) fn text_only_devices(
        &mut self,
        gpu: Option<&DeviceInfo>,
    ) -> Result<Vec<DeviceInfo>, WorkerError> {
        let cpu = self
            .cpu_ort_backend()?
            .devices()
            .iter()
            .find(|d| d.kind == DeviceKind::Cpu)
            .cloned()
            .ok_or_else(|| WorkerError::DeviceFailed("no CPU device".to_string()))?;
        let mut list = Vec::new();
        if self.s.device == "gpu"
            && let Some(g) = gpu
            && g.ep == "DirectML"
        {
            list.push(g.clone());
        }
        list.push(cpu);
        Ok(list)
    }

    pub(super) fn adapters(&mut self) -> &[DxgiAdapter] {
        if self.adapters.is_none() {
            self.adapters = Some(if self.probe_dml {
                open_adapters()
            } else {
                Vec::new()
            });
        }
        self.adapters.as_deref().unwrap_or(&[])
    }

    pub(super) fn dml_available(&mut self) -> bool {
        if let Some(d) = self.dml {
            return d;
        }
        let v = if self.probe_dml {
            OnnxBackend::dml_available()
        } else {
            false
        };
        self.dml = Some(v);
        v
    }

    pub(super) fn gpus(&mut self) -> Vec<DeviceInfo> {
        if let Some(ref g) = self.gpus {
            return g.clone();
        }
        let main_devs = self.main_devices();
        let dml = self.dml_available();
        let adapters = self.adapters().to_vec();
        let mut gpus = GpuSelection::all(&main_devs, &adapters, dml);
        for d in self.amd_devices() {
            if d.kind == DeviceKind::Gpu && !gpus.iter().any(|g| g.id == d.id) {
                gpus.push(d);
            }
        }
        let desc: Vec<String> = gpus.iter().map(|g| format!("{} {}", g.id, g.name)).collect();
        Log::info(&format!("GPUs: [{}]", desc.join("; ")));
        self.gpus = Some(gpus.clone());
        gpus
    }

    pub(super) fn resolve_gpu(&mut self) -> Option<DeviceInfo> {
        let main_devs = self.main_devices();
        if GpuSelection::is_auto(Some(&self.s.gpu_adapter)) {
            return GpuSelection::auto(&main_devs);
        }
        let dml = self.dml_available();
        let adapters = self.adapters().to_vec();
        let setting = self.s.gpu_adapter.clone();
        let (gpu, warning) = GpuSelection::resolve(Some(&setting), &main_devs, &adapters, dml);
        if let Some(w) = warning {
            Log::warn(&w);
        } else {
            let ep = gpu.as_ref().map(|g| g.ep.as_str()).unwrap_or("");
            let id = gpu.as_ref().map(|g| g.id.as_str()).unwrap_or("");
            let name = gpu.as_ref().map(|g| g.name.as_str()).unwrap_or("");
            Log::info(&format!(
                "inference.gpuAdapter '{}' -> {ep} {id} {name}",
                setting
            ));
        }
        gpu
    }
}
