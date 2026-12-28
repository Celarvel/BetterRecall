// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ffi::CStr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use br_contracts::Trouble;
use half::f16;
use ort::environment::Environment;
use ort::AsPointer;
use ort::ep;
use ort::memory::DeviceType;
use ort::session::builder::GraphOptimizationLevel;
use ort::session::{Session, SessionInputValue, SessionOutputs};
use ort::value::{Tensor, TensorElementType, TensorRef, ValueRef, ValueType};

use crate::hosting::{CpuTopology, Log};
use crate::inference::card_watch::{self, Card};
use crate::inference::winml_catalog::{self, CatalogProvider, ReadyState};
use crate::inference::{
    DeviceInfo, DeviceKind, EXPERIMENTAL_SUFFIX, HostTensor, IInferenceBackend, IInferenceSession,
    PLUGIN_EP_PREFIX, TensorSpec, TensorType, find_native_dll, load_native_library, proof,
};
use crate::protocol::WorkerError;

struct OrtRuntime {
    env: Arc<Environment>,
    version: String,
    providers: Vec<String>,
    _preload: Option<libloading::Library>,
}

fn global_ort() -> Result<&'static OrtRuntime, String> {
    static ORT: OnceLock<Result<OrtRuntime, String>> = OnceLock::new();
    ORT.get_or_init(|| {
        let dll = find_native_dll("onnxruntime.dll")
            .ok_or_else(|| "onnxruntime.dll not found".to_string())?;
        let preload = load_native_library(&dll)
            .map_err(|e| format!("failed to load onnxruntime.dll: {e}"))?;
        // SAFETY: OrtGetApiBase is a standard C export of onnxruntime.dll matching this signature; preload stays alive in OrtRuntime.
        let base_getter: libloading::Symbol<'_, unsafe extern "C" fn() -> *const ort::sys::OrtApiBase> =
            unsafe { preload.get(b"OrtGetApiBase") }
                .map_err(|e| format!("OrtGetApiBase missing: {e}"))?;
        // SAFETY: OrtGetApiBase returns a static non-null table whose GetVersionString returns a static NUL-terminated C string.
        let version = unsafe {
            let base = base_getter();
            CStr::from_ptr(((*base).GetVersionString)())
                .to_string_lossy()
                .into_owned()
        };

        let builder = ort::init_from(&dll).map_err(|e| format!("ort init_from: {e}"))?;
        let env = builder.build().map_err(|e| format!("ort env build: {e}"))?;
        let providers = query_available_providers().unwrap_or_default();
        Log::debug(&format!(
            "ONNX Runtime {version}: providers [{}]",
            providers.join(",")
        ));
        Ok(OrtRuntime {
            env: Arc::new(env),
            version,
            providers,
            _preload: Some(preload),
        })
    })
    .as_ref()
    .map_err(Clone::clone)
}

fn query_available_providers() -> ort::Result<Vec<String>> {
    let api = ort::api();
    let mut ptr: *mut *mut core::ffi::c_char = core::ptr::null_mut();
    let mut count: core::ffi::c_int = 0;
    // SAFETY: api is initialized and ptr/count are valid stack out-pointers freed via ReleaseAvailableProviders below.
    let status = unsafe { (api.GetAvailableProviders)(&mut ptr, &mut count) };
    if !status.0.is_null() {
        // SAFETY: status.0 is a non-null OrtStatus allocated by GetAvailableProviders and released once here.
        unsafe {
            (api.ReleaseStatus)(status.0);
        }
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    if !ptr.is_null() && count > 0 {
        for i in 0..count as isize {
            // SAFETY: GetAvailableProviders succeeded and populated count C string pointers starting at ptr.
            let p = unsafe { *ptr.offset(i) };
            if !p.is_null() {
                // SAFETY: p is a non-null NUL-terminated provider name string valid until ReleaseAvailableProviders.
                out.push(unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned());
            }
        }
        // SAFETY: ptr and count match the array returned by GetAvailableProviders and are released once here.
        let rel = unsafe { (api.ReleaseAvailableProviders)(ptr, count) };
        if !rel.0.is_null() {
            // SAFETY: rel.0 is a non-null OrtStatus allocated by ReleaseAvailableProviders and released once here.
            unsafe {
                (api.ReleaseStatus)(rel.0);
            }
        }
    }
    Ok(out)
}

static AMD_ON: AtomicBool = AtomicBool::new(false);

pub fn set_amd_experimental(on: bool) {
    AMD_ON.store(on, Ordering::Release);
}

pub fn amd_experimental() -> bool {
    AMD_ON.load(Ordering::Acquire)
}

#[derive(Debug, Default)]
pub struct AmdState {
    pub providers: Vec<CatalogProvider>,
    pub registered: Vec<String>,
    pub devices: Vec<DeviceInfo>,
    pub errors: Vec<String>,
}

fn amd_failed() -> &'static Mutex<HashSet<String>> {
    static FAILED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    FAILED.get_or_init(|| Mutex::new(HashSet::new()))
}

pub fn amd_device_failed(id: &str) -> bool {
    amd_failed().lock().map(|s| s.contains(id)).unwrap_or(true)
}

fn mark_amd_failed(device: &DeviceInfo, why: &str) {
    if let Ok(mut s) = amd_failed().lock()
        && s.insert(device.id.clone())
    {
        Log::warn(&format!(
            "amd: {} ({}) failed and is off until the worker restarts: {why}",
            device.name, device.ep
        ));
    }
}

pub fn amd_short_name(provider: &str) -> &str {
    provider
        .strip_suffix("ExecutionProvider")
        .unwrap_or(provider)
}

pub fn amd_device_id(provider: &str, kind: DeviceKind, hardware_id: u32) -> String {
    let k = match kind {
        DeviceKind::Npu => "npu",
        DeviceKind::Gpu => "gpu",
        DeviceKind::Cpu => "cpu",
    };
    format!("AMD:{}:{k}:{hardware_id}", amd_short_name(provider))
}

pub fn amd_device_info(
    provider: &str,
    kind: DeviceKind,
    hardware_id: u32,
    ordinal: usize,
) -> DeviceInfo {
    let what = match kind {
        DeviceKind::Npu => "NPU",
        DeviceKind::Gpu => "GPU",
        DeviceKind::Cpu => "CPU",
    };
    let n = if ordinal > 0 {
        format!(" {}", ordinal + 1)
    } else {
        String::new()
    };
    DeviceInfo::new(
        kind,
        amd_device_id(provider, kind, hardware_id),
        format!("AMD {what}{n}{EXPERIMENTAL_SUFFIX}"),
        format!("{PLUGIN_EP_PREFIX}{provider}"),
        None,
    )
}

fn device_kind(ty: DeviceType) -> Option<DeviceKind> {
    match ty {
        DeviceType::NPU => Some(DeviceKind::Npu),
        DeviceType::GPU => Some(DeviceKind::Gpu),
        _ => None,
    }
}

fn register_amd(env: &Environment) -> AmdState {
    let providers = winml_catalog::amd_providers().to_vec();
    winml_catalog::ensure_ready_in_background(&providers);
    let mut state = AmdState {
        providers: providers.clone(),
        ..AmdState::default()
    };
    for p in providers.iter().filter(|p| p.ready == ReadyState::Ready) {
        if let Err(e) = env.register_ep_library(p.name.clone(), &p.library_path) {
            let why = format!("{} did not register: {e}", p.name);
            Log::warn(&format!("amd: {why}"));
            state.errors.push(why);
            continue;
        }
        state.registered.push(p.name.clone());
        let mut per_kind: HashMap<DeviceKind, usize> = HashMap::new();
        for d in env.devices() {
            if d.ep().ok() != Some(p.name.as_str()) {
                continue;
            }
            let hw = d.hardware_device();
            let Some(kind) = device_kind(hw.ty()) else {
                continue;
            };
            let ordinal = per_kind.entry(kind).or_insert(0);
            let info = amd_device_info(&p.name, kind, hw.id(), *ordinal);
            *ordinal += 1;
            if !state.devices.iter().any(|x| x.id == info.id) {
                Log::info(&format!(
                    "amd: {} {} -> {} {}",
                    p.name, p.version, info.id, info.name
                ));
                state.devices.push(info);
            }
        }
    }
    state
}

// PRIVACY: Windows ML AMD provider discovery and Store downloads run only when inference.amdExperimental is enabled.
pub fn amd_state() -> Option<&'static AmdState> {
    if !amd_experimental() {
        return None;
    }
    static AMD: OnceLock<AmdState> = OnceLock::new();
    let rt = global_ort().ok()?;
    Some(AMD.get_or_init(|| register_amd(&rt.env)))
}

pub struct OnnxBackend {
    env: Arc<Environment>,
    version: String,
    devices: Vec<DeviceInfo>,
}

impl OnnxBackend {
    pub fn new(cpu_only: bool) -> Result<Self, WorkerError> {
        let rt = global_ort().map_err(WorkerError::DeviceFailed)?;
        let mut devices = Vec::new();
        if !cpu_only {
            if rt.providers.iter().any(|p| p == "QNNExecutionProvider") {
                devices.push(DeviceInfo::new(
                    DeviceKind::Npu,
                    "QNN",
                    "Qualcomm NPU (QNN HTP)",
                    "QNN",
                    None,
                ));
            }
            if rt.providers.iter().any(|p| p == "DmlExecutionProvider") {
                devices.push(DeviceInfo::new(
                    DeviceKind::Gpu,
                    "DML:0",
                    "DirectML default adapter",
                    "DirectML",
                    None,
                ));
            }
        }
        if !cpu_only && let Some(amd) = amd_state() {
            devices.extend(amd.devices.iter().cloned());
        }
        devices.push(DeviceInfo::new(DeviceKind::Cpu, "CPU", "CPU", "CPU", None));
        Ok(Self {
            env: rt.env.clone(),
            version: rt.version.clone(),
            devices,
        })
    }

    pub fn dml_available() -> bool {
        match global_ort() {
            Ok(rt) => rt.providers.iter().any(|p| p == "DmlExecutionProvider"),
            Err(e) => {
                Log::warn(&format!("ONNX Runtime providers: {e}"));
                false
            }
        }
    }

    pub fn dml_device_id(id: &str) -> i32 {
        let Some(rest) = id.strip_prefix("DML:") else {
            return 0;
        };
        if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
            return 0;
        }
        rest.parse::<i32>().unwrap_or(0)
    }
}

impl IInferenceBackend for OnnxBackend {
    fn name(&self) -> &str {
        "ONNX Runtime"
    }

    fn version(&self) -> &str {
        &self.version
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
        _static_shapes: Option<&HashMap<String, Vec<i64>>>,
    ) -> Result<Box<dyn IInferenceSession>, WorkerError> {
        let card = Card::of(device);
        if card.as_ref().is_some_and(Card::is_closed) {
            return Err(WorkerError::DeviceFailed(format!("{} AMD graphics are off", device.label())));
        }
        let _mark = card.as_ref().map(Card::begin_load);
        if card.is_some() && let Some(why) = card_watch::faked_error() {
            return Err(card_err(device, card.as_ref(), why));
        }
        if model_path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("xml"))
        {
            let file_name = model_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            return Err(WorkerError::DeviceFailed(format!(
                "{} ONNX Runtime cannot read OpenVINO IR ({file_name}); the model has no ONNX graph",
                device.label()
            )));
        }

        let threads = CpuTopology::current().session_threads();

        let opt_level = opt_level_from_env();
        let mut builder = Session::builder(&self.env)
            .map_err(|e| ort_err(device, e))?
            .with_intra_threads(threads)
            .map_err(|e| ort_err(device, e))?
            .with_inter_threads(1)
            .map_err(|e| ort_err(device, e))?
            .with_parallel_execution(false)
            .map_err(|e| ort_err(device, e))?
            .with_optimization_level(opt_level)
            .map_err(|e| ort_err(device, e))?
            .with_config_entry("session.intra_op.allow_spinning", "0")
            .map_err(|e| ort_err(device, e))?;
        if proof::watching() {
            builder = builder
                .with_config_entry("session.record_ep_graph_assignment_info", "1")
                .map_err(|e| ort_err(device, e))?;
        }

        match device.ep.as_str() {
            "QNN" => {
                let qnn = ep::QNN::default()
                    .with_backend_path("QnnHtp.dll")
                    .with_performance_mode(ep::qnn::PerformanceMode::LowPowerSaver)
                    .build()
                    .error_on_failure();
                builder = builder
                    .with_execution_providers([qnn])
                    .map_err(|e| ort_err(device, e))?
                    .with_config_entry("session.disable_cpu_ep_fallback", "1")
                    .map_err(|e| ort_err(device, e))?;
            }
            "DirectML" => {
                let dml = ep::DirectML::default()
                    .with_device_id(Self::dml_device_id(&device.id))
                    .build()
                    .error_on_failure();
                builder = builder
                    .with_memory_pattern(false)
                    .map_err(|e| ort_err(device, e))?
                    .with_execution_providers([dml])
                    .map_err(|e| card_err(device, card.as_ref(), &e.to_string()))?;
            }
            ep if ep.starts_with(PLUGIN_EP_PREFIX) => {
                let provider = &ep[PLUGIN_EP_PREFIX.len()..];
                if amd_device_failed(&device.id) {
                    return Err(WorkerError::DeviceFailed(format!(
                        "{} {provider} failed earlier in this run",
                        device.label()
                    )));
                }
                let picked: Vec<ort::device::Device<'_>> = self
                    .env
                    .devices()
                    .filter(|d| {
                        let hw = d.hardware_device();
                        d.ep().ok() == Some(provider)
                            && device_kind(hw.ty())
                                .is_some_and(|k| amd_device_id(provider, k, hw.id()) == device.id)
                    })
                    .collect();
                if picked.is_empty() {
                    let why = format!("{provider} lists no device {}", device.id);
                    mark_amd_failed(device, &why);
                    return Err(WorkerError::DeviceFailed(format!(
                        "{} {why}",
                        device.label()
                    )));
                }
                builder = match builder.with_devices(picked, None) {
                    Ok(b) => b,
                    Err(e) => {
                        let err = ort_err(device, e);
                        mark_amd_failed(device, &err.wire_message());
                        return Err(err);
                    }
                };
            }
            _ => {
                if crate::memory::lean_memory() {
                    let cpu = ep::CPU::default().with_arena_allocator(false).build();
                    builder = builder
                        .with_execution_providers([cpu])
                        .map_err(|e| ort_err(device, e))?
                        .with_memory_pattern(false)
                        .map_err(|e| ort_err(device, e))?
                        .with_config_entry("session.disable_prepacking", "1")
                        .map_err(|e| ort_err(device, e))?;
                }
            }
        }

        let session = match builder.commit_from_file(model_path) {
            Ok(s) => s,
            Err(e) => {
                let err = card_err(device, card.as_ref(), &e.to_string());
                if device.is_experimental() {
                    mark_amd_failed(device, &err.wire_message());
                }
                return Err(err);
            }
        };

        if proof::watching() {
            proof::note(device, nodes_per_provider(&session));
        }

        let inputs = session
            .inputs()
            .iter()
            .map(|o| map_outlet(o.name(), o.dtype()))
            .collect();
        let outputs = session
            .outputs()
            .iter()
            .map(|o| map_outlet(o.name(), o.dtype()))
            .collect();

        Ok(Box::new(OrtSession {
            device: device.clone(),
            card,
            session: Mutex::new(session),
            inputs,
            outputs,
        }))
    }
}

fn nodes_per_provider(session: &Session) -> Vec<(String, usize)> {
    let api = ort::api();
    let done = |s: ort::sys::OrtStatusPtr| {
        if s.0.is_null() {
            return true;
        }
        // SAFETY: s.0 is a non-null OrtStatus returned by the call before and released once here.
        unsafe { (api.ReleaseStatus)(s.0) };
        false
    };
    let mut parts: Vec<(String, usize)> = Vec::new();
    let mut graphs = core::ptr::null();
    let mut count = 0usize;
    // SAFETY: the session is live and was built with the assignment record on; both out-pointers are valid stack slots.
    if !done(unsafe { (api.Session_GetEpGraphAssignmentInfo)(session.ptr(), &mut graphs, &mut count) }) {
        return parts;
    }
    for i in 0..count {
        // SAFETY: the call above filled `graphs` with `count` pointers owned by the session, which outlives this loop.
        let graph = unsafe { *graphs.add(i) };
        let (mut name, mut nodes, mut n) = (core::ptr::null(), core::ptr::null(), 0usize);
        // SAFETY: graph is one of the pointers above and the out-pointers are valid stack slots.
        let named = done(unsafe { (api.EpAssignedSubgraph_GetEpName)(graph, &mut name) })
            // SAFETY: as above.
            && done(unsafe { (api.EpAssignedSubgraph_GetNodes)(graph, &mut nodes, &mut n) });
        if !named || name.is_null() {
            continue;
        }
        // SAFETY: name is a NUL-terminated string owned by the session.
        let name = unsafe { CStr::from_ptr(name) }.to_string_lossy();
        match parts.iter_mut().find(|p| p.0 == name) {
            Some(p) => p.1 += n,
            None => parts.push((name.into_owned(), n)),
        }
    }
    parts
}

fn ort_err<R>(device: &DeviceInfo, e: ort::Error<R>) -> WorkerError {
    let s = e.to_string();
    let first = s.lines().next().unwrap_or("").trim();
    WorkerError::DeviceFailed(format!("{} {first}", device.label()))
}

fn card_err(device: &DeviceInfo, card: Option<&Card>, message: &str) -> WorkerError {
    if let Some(c) = card {
        c.failed(message);
    }
    let first = message.lines().next().unwrap_or("").trim();
    WorkerError::DeviceFailed(format!("{} {first}", device.label()))
}

fn map_outlet(name: &str, dtype: &ValueType) -> TensorSpec {
    match dtype {
        ValueType::Tensor { ty, shape, .. } => {
            let mapped = match ty {
                TensorElementType::Float32 => TensorType::Float32,
                TensorElementType::Int64 => TensorType::Int64,
                TensorElementType::Int32 => TensorType::Int32,
                TensorElementType::Float16 => TensorType::Float16,
                _ => TensorType::Other,
            };
            TensorSpec {
                name: name.to_string(),
                ty: mapped,
                shape: shape.iter().copied().collect(),
            }
        }
        _ => TensorSpec {
            name: name.to_string(),
            ty: TensorType::Other,
            shape: Vec::new(),
        },
    }
}

struct OrtSession {
    device: DeviceInfo,
    card: Option<Card>,
    session: Mutex<Session>,
    inputs: Vec<TensorSpec>,
    outputs: Vec<TensorSpec>,
}

impl IInferenceSession for OrtSession {
    fn device(&self) -> &DeviceInfo {
        &self.device
    }

    fn inputs(&self) -> &[TensorSpec] {
        &self.inputs
    }

    fn outputs(&self) -> &[TensorSpec] {
        &self.outputs
    }

    fn run(&self, feed: &[HostTensor]) -> Result<HashMap<String, HostTensor>, WorkerError> {
        self.infer(feed, |outputs| {
            let mut map = HashMap::new();
            for (name, val) in outputs.iter() {
                if let Some((shape, floats)) = self.floats_of(&val)? {
                    map.insert(name.to_string(), HostTensor::f(name, floats.into_owned(), &shape));
                }
            }
            Ok(map)
        })
    }

    fn run_with(&self, feed: &[HostTensor], read: super::OutputReader<'_>) -> Result<(), WorkerError> {
        self.infer(feed, |outputs| {
            for (_, val) in outputs.iter() {
                match self.floats_of(&val)? {
                    Some((shape, Cow::Borrowed(v))) => return read(&shape, v),
                    Some((shape, Cow::Owned(v))) => return read(&shape, &crate::ZeroOnDrop::new(v)),
                    None => {}
                }
            }
            Err(WorkerError::DeviceFailed("output missing".into()))
        })
    }
}

type ShapedFloats<'v> = (Vec<i64>, Cow<'v, [f32]>);

impl OrtSession {
    fn infer<T>(
        &self,
        feed: &[HostTensor],
        read: impl FnOnce(&SessionOutputs<'_>) -> Result<T, WorkerError>,
    ) -> Result<T, WorkerError> {
        let mut ort_inputs: Vec<(String, SessionInputValue<'_>)> = Vec::with_capacity(feed.len());
        for t in feed {
            let spec = self
                .inputs
                .iter()
                .find(|s| s.name == t.name)
                .ok_or_else(|| WorkerError::DeviceFailed(format!("unknown input {}", t.name)))?;
            let dims: Vec<usize> = t
                .shape
                .iter()
                .map(|&d| {
                    usize::try_from(d).map_err(|_| {
                        WorkerError::DeviceFailed(format!("invalid dimension {d} on {}", t.name))
                    })
                })
                .collect::<Result<_, _>>()?;

            let val: SessionInputValue<'_> = match spec.ty {
                TensorType::Float32 => {
                    let data = t
                        .floats
                        .as_deref()
                        .ok_or_else(|| missing_input(&t.name))?;
                    TensorRef::from_array_view((dims, data))
                        .map_err(|e| ort_err(&self.device, e))?
                        .into()
                }
                TensorType::Float16 => {
                    let src = t.floats.as_ref().ok_or_else(|| missing_input(&t.name))?;
                    let data: Vec<f16> = src.iter().map(|&x| f16::from_f32(x)).collect();
                    Tensor::from_array((dims, data))
                        .map_err(|e| ort_err(&self.device, e))?
                        .into()
                }
                TensorType::Int64 => {
                    let data = t
                        .longs
                        .as_deref()
                        .ok_or_else(|| missing_input(&t.name))?;
                    TensorRef::from_array_view((dims, data))
                        .map_err(|e| ort_err(&self.device, e))?
                        .into()
                }
                TensorType::Int32 => {
                    let src = t.longs.as_ref().ok_or_else(|| missing_input(&t.name))?;
                    let data: Vec<i32> = src
                        .iter()
                        .map(|&x| {
                            i32::try_from(x).map_err(|_| {
                                WorkerError::DeviceFailed(format!(
                                    "input {} value out of Int32 range",
                                    t.name
                                ))
                            })
                        })
                        .collect::<Result<_, _>>()?;
                    Tensor::from_array((dims, data))
                        .map_err(|e| ort_err(&self.device, e))?
                        .into()
                }
                TensorType::Other => {
                    return Err(WorkerError::DeviceFailed(format!(
                        "input {} has an unsupported element type",
                        t.name
                    )));
                }
            };
            ort_inputs.push((t.name.clone(), val));
        }

        let mut sess = self.session.lock().expect("ort session lock");
        let mark = self.card.as_ref().map(Card::begin);
        if mark.is_some() && let Some(why) = card_watch::faked_error() {
            return Err(card_err(&self.device, self.card.as_ref(), why));
        }
        let outputs = match sess.run(ort_inputs) {
            Ok(o) => o,
            Err(e) => {
                let err = card_err(&self.device, self.card.as_ref(), &e.to_string());
                if self.device.is_experimental() {
                    mark_amd_failed(&self.device, &err.wire_message());
                }
                return Err(err);
            }
        };
        drop(mark);
        read(&outputs)
    }

    // PRIVACY: a card that answers "not a number" gives no result at all, so no filter score and no text is made from it.
    fn refuse_not_a_number(&self, bad: bool) -> Result<(), WorkerError> {
        match self.card.as_ref().filter(|_| bad) {
            Some(c) => {
                c.note(Trouble::NotANumber, "the result is not a number");
                Err(WorkerError::DeviceFailed(format!("{} the result is not a number", self.device.label())))
            }
            None => Ok(()),
        }
    }

    fn floats_of<'v>(&self, val: &'v ValueRef<'_>) -> Result<Option<ShapedFloats<'v>>, WorkerError> {
        Ok(match val.dtype() {
            ValueType::Tensor {
                ty: TensorElementType::Float32,
                ..
            } => {
                let (shape, data) = val
                    .try_extract_tensor::<f32>()
                    .map_err(|e| ort_err(&self.device, e))?;
                self.refuse_not_a_number(self.card.is_some() && data.iter().any(|x| x.is_nan()))?;
                Some((shape.to_vec(), Cow::Borrowed(data)))
            }
            ValueType::Tensor {
                ty: TensorElementType::Float16,
                ..
            } => {
                let (shape, data) = val
                    .try_extract_tensor::<f16>()
                    .map_err(|e| ort_err(&self.device, e))?;
                self.refuse_not_a_number(self.card.is_some() && data.iter().any(|x| x.is_nan()))?;
                Some((shape.to_vec(), Cow::Owned(data.iter().map(|x| x.to_f32()).collect())))
            }
            _ => None,
        })
    }
}

fn missing_input(name: &str) -> WorkerError {
    WorkerError::DeviceFailed(format!("input {name} has the wrong size or type"))
}

pub fn parse_ort_opt_level(raw: Option<&str>) -> GraphOptimizationLevel {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("basic") | Some("level1") => GraphOptimizationLevel::Level1,
        Some("disable") | Some("off") | Some("0") => GraphOptimizationLevel::Disable,
        _ => GraphOptimizationLevel::All,
    }
}

fn opt_level_from_env() -> GraphOptimizationLevel {
    let v = std::env::var("BR_ORT_OPT").ok();
    parse_ort_opt_level(v.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amd_devices_are_plugin_devices_named_experimental() {
        let _why = br_testwhy::why!("documented: AMD WinML plugin devices use AMD:<prov>:<kind>:<hw_id>, Plugin:<prov>, and (Experimental) suffix (agents.md 3.3)");
        let npu = amd_device_info("VitisAIExecutionProvider", DeviceKind::Npu, 0x17f0, 0);
        assert_eq!(DeviceKind::Npu, npu.kind);
        assert_eq!("AMD:VitisAI:npu:6128", npu.id);
        assert_eq!("AMD NPU (Experimental)", npu.name);
        assert_eq!("Plugin:VitisAIExecutionProvider", npu.ep);
        assert!(npu.is_experimental());
        let gpu2 = amd_device_info("AMDGPUExecutionProvider", DeviceKind::Gpu, 7, 1);
        assert_eq!("AMD:AMDGPU:gpu:7", gpu2.id);
        assert_eq!("AMD GPU 2 (Experimental)", gpu2.name);
        assert!(gpu2.name.ends_with(EXPERIMENTAL_SUFFIX));
        assert!(!DeviceInfo::new(DeviceKind::Gpu, "DML:0", "GPU", "DirectML", None).is_experimental());
    }

    #[test]
    fn amd_is_off_unless_the_setting_turns_it_on() {
        let _why = br_testwhy::why!("documented: PRIVACY (onnx.rs) AMD experimental discovery is off unless inference.amdExperimental is true; failed devices are tracked (agents.md 3.3)");
        assert!(!amd_experimental());
        assert!(amd_state().is_none());
        assert!(!amd_device_failed("AMD:VitisAI:npu:1"));
        let d = amd_device_info("VitisAIExecutionProvider", DeviceKind::Npu, 1, 0);
        mark_amd_failed(&d, "test");
        assert!(amd_device_failed("AMD:VitisAI:npu:1"));
    }

    #[test]
    fn parse_ort_opt_level_maps_env_values() {
        let _why = br_testwhy::why!("documented: BR_ORT_OPT maps all, basic, disable, and default to ORT graph optimization levels (agents.md 3.3)");
        assert!(matches!(parse_ort_opt_level(None), GraphOptimizationLevel::All));
        assert!(matches!(parse_ort_opt_level(Some("all")), GraphOptimizationLevel::All));
        assert!(matches!(parse_ort_opt_level(Some("basic")), GraphOptimizationLevel::Level1));
        assert!(matches!(parse_ort_opt_level(Some("disable")), GraphOptimizationLevel::Disable));
    }
}
