// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use half::f16;
use libloading::Library;
use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE, FILE_SHARE_READ, GetFileSizeEx, OPEN_EXISTING,
};
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READONLY,
    UnmapViewOfFile,
};
use windows::core::PCWSTR;

use crate::hosting::{CpuTopology, FullSpeed, Log};
use crate::inference::compile_cache::{CompileCache, CompileCacheUse};
use crate::inference::{
    DeviceInfo, DeviceKind, HostTensor, IInferenceBackend, IInferenceSession, TensorSpec,
    TensorType, find_native_dll, load_native_library,
};
use crate::protocol::WorkerError;

const OV_OK: c_int = 0;

const ET_BF16: c_int = 2;
const ET_F16: c_int = 3;
const ET_F32: c_int = 4;
const ET_I32: c_int = 9;
const ET_I64: c_int = 10;

#[repr(C)]
#[derive(Clone, Copy)]
struct OvShape {
    rank: i64,
    dims: *mut i64,
}

#[repr(C)]
struct OvVersion {
    build_number: *const c_char,
    description: *const c_char,
}

#[repr(C)]
struct OvAvailableDevices {
    devices: *const *const c_char,
    size: usize,
}

#[repr(C)]
struct OvProperty {
    key: *const c_char,
    value: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct OvDimension {
    min: i64,
    max: i64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct OvPartialShape {
    rank: OvDimension,
    dims: *mut OvDimension,
}

struct OvApi {
    ov_get_openvino_version: unsafe extern "C" fn(*mut OvVersion) -> c_int,
    ov_version_free: unsafe extern "C" fn(*mut OvVersion),
    ov_get_last_err_msg: unsafe extern "C" fn() -> *const c_char,
    ov_free: unsafe extern "C" fn(*const c_char),
    ov_core_create: unsafe extern "C" fn(*mut *mut c_void) -> c_int,
    ov_core_free: unsafe extern "C" fn(*mut c_void),
    ov_core_get_available_devices: unsafe extern "C" fn(*mut c_void, *mut OvAvailableDevices) -> c_int,
    ov_available_devices_free: unsafe extern "C" fn(*mut OvAvailableDevices),
    ov_core_get_property:
        unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char, *mut *mut c_char) -> c_int,
    ov_core_set_property: Option<unsafe extern "C" fn(*mut c_void, *const c_char, ...) -> c_int>,
    ov_core_read_model_unicode:
        unsafe extern "C" fn(*mut c_void, *const u16, *const u16, *mut *mut c_void) -> c_int,
    ov_core_compile_model_props: unsafe extern "C" fn(
        *mut c_void,
        *mut c_void,
        *const c_char,
        usize,
        *const OvProperty,
        *mut *mut c_void,
    ) -> c_int,
    ov_core_import_model: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const c_char,
            usize,
            *const c_char,
            *mut *mut c_void,
        ) -> c_int,
    >,
    ov_compiled_model_export_model:
        Option<unsafe extern "C" fn(*mut c_void, *const c_char) -> c_int>,
    ov_model_free: unsafe extern "C" fn(*mut c_void),
    ov_model_inputs_size: unsafe extern "C" fn(*mut c_void, *mut usize) -> c_int,
    ov_model_outputs_size: unsafe extern "C" fn(*mut c_void, *mut usize) -> c_int,
    ov_model_const_input_by_index:
        unsafe extern "C" fn(*mut c_void, usize, *mut *mut c_void) -> c_int,
    ov_model_const_output_by_index:
        unsafe extern "C" fn(*mut c_void, usize, *mut *mut c_void) -> c_int,
    ov_compiled_model_inputs_size: Option<unsafe extern "C" fn(*mut c_void, *mut usize) -> c_int>,
    ov_compiled_model_outputs_size: Option<unsafe extern "C" fn(*mut c_void, *mut usize) -> c_int>,
    ov_compiled_model_input_by_index:
        Option<unsafe extern "C" fn(*mut c_void, usize, *mut *mut c_void) -> c_int>,
    ov_compiled_model_output_by_index:
        Option<unsafe extern "C" fn(*mut c_void, usize, *mut *mut c_void) -> c_int>,
    ov_port_get_any_name: unsafe extern "C" fn(*mut c_void, *mut *mut c_char) -> c_int,
    ov_const_port_get_shape: unsafe extern "C" fn(*mut c_void, *mut OvShape) -> c_int,
    ov_port_get_element_type: unsafe extern "C" fn(*mut c_void, *mut c_int) -> c_int,
    ov_output_const_port_free: unsafe extern "C" fn(*mut c_void),
    ov_compiled_model_get_property:
        Option<unsafe extern "C" fn(*const c_void, *const c_char, *mut *mut c_char) -> c_int>,
    ov_compiled_model_free: unsafe extern "C" fn(*mut c_void),
    ov_compiled_model_create_infer_request:
        unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> c_int,
    ov_infer_request_free: unsafe extern "C" fn(*mut c_void),
    ov_infer_request_set_tensor:
        unsafe extern "C" fn(*mut c_void, *const c_char, *mut c_void) -> c_int,
    ov_infer_request_set_input_tensor_by_index:
        Option<unsafe extern "C" fn(*mut c_void, usize, *mut c_void) -> c_int>,
    ov_infer_request_infer: unsafe extern "C" fn(*mut c_void) -> c_int,
    ov_infer_request_get_output_tensor_by_index:
        unsafe extern "C" fn(*mut c_void, usize, *mut *mut c_void) -> c_int,
    ov_partial_shape_create_static:
        unsafe extern "C" fn(i64, *const i64, *mut OvPartialShape) -> c_int,
    ov_partial_shape_free: unsafe extern "C" fn(*mut OvPartialShape),
    ov_model_reshape_input_by_name:
        unsafe extern "C" fn(*mut c_void, *const c_char, OvPartialShape) -> c_int,
    ov_shape_create: unsafe extern "C" fn(i64, *const i64, *mut OvShape) -> c_int,
    ov_shape_free: unsafe extern "C" fn(*mut OvShape) -> c_int,
    ov_tensor_create: unsafe extern "C" fn(c_int, OvShape, *mut *mut c_void) -> c_int,
    ov_tensor_get_shape: unsafe extern "C" fn(*mut c_void, *mut OvShape) -> c_int,
    ov_tensor_get_element_type: unsafe extern "C" fn(*mut c_void, *mut c_int) -> c_int,
    ov_tensor_get_size: unsafe extern "C" fn(*mut c_void, *mut usize) -> c_int,
    ov_tensor_data: unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> c_int,
    ov_tensor_free: unsafe extern "C" fn(*mut c_void),
    _lib: Library,
}

// SAFETY: OvApi stores only immutable OpenVINO C function pointers and the loaded Library handle.
unsafe impl Send for OvApi {}
// SAFETY: OvApi function pointers are immutable and thread-safe to invoke across threads.
unsafe impl Sync for OvApi {}

macro_rules! load_sym {
    ($lib:expr, $name:literal) => {
        // SAFETY: $lib stays alive inside OvApi for as long as the resolved OpenVINO C API function pointer is used.
        *unsafe { $lib.get($name)? }
    };
}

macro_rules! load_opt {
    ($lib:expr, $name:literal) => {
        // SAFETY: $lib stays alive inside OvApi for as long as the optional OpenVINO C API function pointer is used.
        unsafe { $lib.get($name).ok().map(|s| *s) }
    };
}

impl OvApi {
    fn load(path: &Path) -> Result<Self, libloading::Error> {
        let lib = load_native_library(path)?;
        Ok(Self {
            ov_get_openvino_version: load_sym!(lib, b"ov_get_openvino_version\0"),
            ov_version_free: load_sym!(lib, b"ov_version_free\0"),
            ov_get_last_err_msg: load_sym!(lib, b"ov_get_last_err_msg\0"),
            ov_free: load_sym!(lib, b"ov_free\0"),
            ov_core_create: load_sym!(lib, b"ov_core_create\0"),
            ov_core_free: load_sym!(lib, b"ov_core_free\0"),
            ov_core_get_available_devices: load_sym!(lib, b"ov_core_get_available_devices\0"),
            ov_available_devices_free: load_sym!(lib, b"ov_available_devices_free\0"),
            ov_core_get_property: load_sym!(lib, b"ov_core_get_property\0"),
            ov_core_set_property: load_opt!(lib, b"ov_core_set_property\0"),
            ov_core_read_model_unicode: load_sym!(lib, b"ov_core_read_model_unicode\0"),
            ov_core_compile_model_props: load_sym!(lib, b"ov_core_compile_model_props\0"),
            ov_core_import_model: load_opt!(lib, b"ov_core_import_model\0"),
            ov_compiled_model_export_model: load_opt!(lib, b"ov_compiled_model_export_model\0"),
            ov_model_free: load_sym!(lib, b"ov_model_free\0"),
            ov_model_inputs_size: load_sym!(lib, b"ov_model_inputs_size\0"),
            ov_model_outputs_size: load_sym!(lib, b"ov_model_outputs_size\0"),
            ov_model_const_input_by_index: load_sym!(lib, b"ov_model_const_input_by_index\0"),
            ov_model_const_output_by_index: load_sym!(lib, b"ov_model_const_output_by_index\0"),
            ov_compiled_model_inputs_size: load_opt!(lib, b"ov_compiled_model_inputs_size\0"),
            ov_compiled_model_outputs_size: load_opt!(lib, b"ov_compiled_model_outputs_size\0"),
            ov_compiled_model_input_by_index: load_opt!(lib, b"ov_compiled_model_input_by_index\0"),
            ov_compiled_model_output_by_index: load_opt!(
                lib,
                b"ov_compiled_model_output_by_index\0"
            ),
            ov_port_get_any_name: load_sym!(lib, b"ov_port_get_any_name\0"),
            ov_const_port_get_shape: load_sym!(lib, b"ov_const_port_get_shape\0"),
            ov_port_get_element_type: load_sym!(lib, b"ov_port_get_element_type\0"),
            ov_output_const_port_free: load_sym!(lib, b"ov_output_const_port_free\0"),
            ov_compiled_model_get_property: load_opt!(lib, b"ov_compiled_model_get_property\0"),
            ov_compiled_model_free: load_sym!(lib, b"ov_compiled_model_free\0"),
            ov_compiled_model_create_infer_request: load_sym!(
                lib,
                b"ov_compiled_model_create_infer_request\0"
            ),
            ov_infer_request_free: load_sym!(lib, b"ov_infer_request_free\0"),
            ov_infer_request_set_tensor: load_sym!(lib, b"ov_infer_request_set_tensor\0"),
            ov_infer_request_set_input_tensor_by_index: load_opt!(
                lib,
                b"ov_infer_request_set_input_tensor_by_index\0"
            ),
            ov_infer_request_infer: load_sym!(lib, b"ov_infer_request_infer\0"),
            ov_infer_request_get_output_tensor_by_index: load_sym!(
                lib,
                b"ov_infer_request_get_output_tensor_by_index\0"
            ),
            ov_partial_shape_create_static: load_sym!(lib, b"ov_partial_shape_create_static\0"),
            ov_partial_shape_free: load_sym!(lib, b"ov_partial_shape_free\0"),
            ov_model_reshape_input_by_name: load_sym!(lib, b"ov_model_reshape_input_by_name\0"),
            ov_shape_create: load_sym!(lib, b"ov_shape_create\0"),
            ov_shape_free: load_sym!(lib, b"ov_shape_free\0"),
            ov_tensor_create: load_sym!(lib, b"ov_tensor_create\0"),
            ov_tensor_get_shape: load_sym!(lib, b"ov_tensor_get_shape\0"),
            ov_tensor_get_element_type: load_sym!(lib, b"ov_tensor_get_element_type\0"),
            ov_tensor_get_size: load_sym!(lib, b"ov_tensor_get_size\0"),
            ov_tensor_data: load_sym!(lib, b"ov_tensor_data\0"),
            ov_tensor_free: load_sym!(lib, b"ov_tensor_free\0"),
            _lib: lib,
        })
    }

    fn last_error(&self, status: c_int) -> String {
        // SAFETY: ov_get_last_err_msg returns a thread-local NUL-terminated C string or null.
        let p = unsafe { (self.ov_get_last_err_msg)() };
        let raw = if p.is_null() {
            String::new()
        } else {
            // SAFETY: p is non-null and points to a NUL-terminated error message returned by OpenVINO.
            unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
        };
        let msg = raw.trim();
        if msg.is_empty() {
            return format!("status {status} (status {status})");
        }
        let line = msg
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with("Check '") && !l.contains(".cpp:"))
            .unwrap_or_else(|| msg.lines().next().unwrap_or(""));
        format!("{line} (status {status})")
    }

    fn check(&self, status: c_int, what: &str) -> Result<(), String> {
        if status == OV_OK {
            Ok(())
        } else {
            Err(format!("{what}: {}", self.last_error(status)))
        }
    }

    unsafe fn take_string(&self, p: *const c_char) -> String {
        if p.is_null() {
            return String::new();
        }
        // SAFETY: caller guarantees p is a NUL-terminated C string allocated by OpenVINO.
        let s = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
        // SAFETY: p was allocated by OpenVINO and is freed once here.
        unsafe { (self.ov_free)(p) };
        s
    }

    fn supports_own_blob(&self) -> bool {
        self.ov_core_import_model.is_some()
            && self.ov_compiled_model_export_model.is_some()
            && self.ov_compiled_model_inputs_size.is_some()
            && self.ov_compiled_model_outputs_size.is_some()
            && self.ov_compiled_model_input_by_index.is_some()
            && self.ov_compiled_model_output_by_index.is_some()
    }
}

struct OvCore {
    ptr: *mut c_void,
    api: Arc<OvApi>,
}

// SAFETY: OpenVINO ov_core_t is safe to transfer across threads and is freed once on Drop.
unsafe impl Send for OvCore {}
// SAFETY: OpenVINO ov_core_t supports concurrent read/compile calls after creation and stays alive behind Arc.
unsafe impl Sync for OvCore {}

impl Drop for OvCore {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: OvCore exclusively owns self.ptr and frees it once when the last Arc drops.
            unsafe { (self.api.ov_core_free)(self.ptr) };
            self.ptr = std::ptr::null_mut();
        }
    }
}

pub struct OpenVinoBackend {
    core: Arc<OvCore>,
    version: String,
    npu_driver: String,
    gpu_driver: String,
    devices: Vec<DeviceInfo>,
    luids: HashMap<String, u64>,
    supported: Mutex<HashMap<String, HashSet<String>>>,
}

impl OpenVinoBackend {
    pub fn try_create() -> Option<Self> {
        let dll = find_native_dll("openvino_c.dll")?;
        let api = match OvApi::load(&dll) {
            Ok(a) => Arc::new(a),
            Err(e) => {
                Log::info(&format!("OpenVINO unavailable: {e}"));
                return None;
            }
        };

        let mut ver = OvVersion {
            build_number: std::ptr::null(),
            description: std::ptr::null(),
        };
        // SAFETY: ver is a valid stack OvVersion populated by OpenVINO and freed via ov_version_free below.
        if let Err(e) = api.check(unsafe { (api.ov_get_openvino_version)(&mut ver) }, "version") {
            Log::info(&format!("OpenVINO unavailable: {e}"));
            return None;
        }
        let version = if ver.build_number.is_null() {
            "unknown".to_string()
        } else {
            // SAFETY: ov_get_openvino_version succeeded and build_number is a non-null NUL-terminated C string.
            unsafe { CStr::from_ptr(ver.build_number) }
                .to_string_lossy()
                .into_owned()
        };
        // SAFETY: ver was populated by ov_get_openvino_version above and is freed once here.
        unsafe { (api.ov_version_free)(&mut ver) };

        let mut core_ptr: *mut c_void = std::ptr::null_mut();
        // SAFETY: core_ptr is a valid stack out-pointer immediately wrapped in OvCore on success.
        if let Err(e) = api.check(unsafe { (api.ov_core_create)(&mut core_ptr) }, "core") {
            Log::info(&format!("OpenVINO unavailable: {e}"));
            return None;
        }
        let core = Arc::new(OvCore {
            ptr: core_ptr,
            api: api.clone(),
        });

        if let Some(set_prop) = api.ov_core_set_property
            && let (Ok(k), Ok(v)) = (CString::new("ENABLE_MMAP"), CString::new("YES"))
        {
            // SAFETY: core.ptr is live and the device, key, and value arguments are NUL-terminated C strings.
            let st = unsafe { set_prop(core.ptr, c"".as_ptr(), k.as_ptr(), v.as_ptr()) };
            if st != OV_OK {
                Log::debug(&format!(
                    "OpenVINO ENABLE_MMAP=YES skipped: {}",
                    api.last_error(st)
                ));
            }
        }

        let mut names = Vec::new();
        let mut devs = OvAvailableDevices {
            devices: std::ptr::null(),
            size: 0,
        };
        // SAFETY: core.ptr is live and devs is a valid out-struct freed by ov_available_devices_free below.
        if unsafe { (api.ov_core_get_available_devices)(core.ptr, &mut devs) } == OV_OK {
            for i in 0..devs.size {
                // SAFETY: ov_core_get_available_devices initialized devs.size pointers in devs.devices.
                let p = unsafe { *devs.devices.add(i) };
                if !p.is_null() {
                    // SAFETY: p is a non-null NUL-terminated device name string owned by devs until freed below.
                    names.push(unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned());
                }
            }
            // SAFETY: devs was populated by ov_core_get_available_devices and is freed once here.
            unsafe { (api.ov_available_devices_free)(&mut devs) };
        }

        let mut devices = Vec::new();
        let mut npu_driver = String::new();
        let mut gpu_driver = String::new();
        let mut luids = HashMap::new();
        for n in names {
            let full = get_prop(&api, core.ptr, &n, "FULL_DEVICE_NAME").unwrap_or_else(|| n.clone());
            if n.starts_with("NPU") {
                devices.push(DeviceInfo::new(
                    DeviceKind::Npu,
                    n.clone(),
                    full,
                    "OpenVINO",
                    None,
                ));
                npu_driver = get_prop(&api, core.ptr, &n, "NPU_DRIVER_VERSION").unwrap_or_default();
            } else if n.starts_with("GPU") {
                if full.to_ascii_lowercase().contains("intel") {
                    if gpu_driver.is_empty() {
                        gpu_driver =
                            get_prop(&api, core.ptr, &n, "GPU_DRIVER_VERSION").unwrap_or_default();
                    }
                    let ty = get_prop(&api, core.ptr, &n, "DEVICE_TYPE");
                    if let Some(l) = get_prop(&api, core.ptr, &n, "DEVICE_LUID").and_then(|t| parse_device_luid(&t)) {
                        luids.insert(n.clone(), l);
                    }
                    let integrated = ty.map(|t| t.trim().eq_ignore_ascii_case("integrated"));
                    devices.push(DeviceInfo::new(
                        DeviceKind::Gpu,
                        n,
                        full,
                        "OpenVINO",
                        integrated,
                    ));
                }
            } else if n == "CPU" {
                devices.push(DeviceInfo::new(
                    DeviceKind::Cpu,
                    n,
                    full,
                    "OpenVINO",
                    None,
                ));
            }
        }

        let dev_summary: Vec<String> = devices
            .iter()
            .map(|d| match d.integrated {
                Some(true) => format!("{}(integrated)", d.id),
                Some(false) => format!("{}(discrete)", d.id),
                None => d.id.clone(),
            })
            .collect();
        Log::info(&format!(
            "OpenVINO {version}: devices [{}] npuDriver={npu_driver} gpuDriver={gpu_driver}",
            dev_summary.join(", ")
        ));

        Some(Self {
            core,
            version,
            npu_driver,
            gpu_driver,
            devices,
            luids,
            supported: Mutex::new(HashMap::new()),
        })
    }

    fn supported_props(&self, device: &str) -> HashSet<String> {
        let mut cache = self.supported.lock().expect("ov supported lock");
        if let Some(s) = cache.get(device) {
            return s.clone();
        }
        let raw = get_prop(&self.core.api, self.core.ptr, device, "SUPPORTED_PROPERTIES")
            .unwrap_or_default();
        let set: HashSet<String> = raw
            .split([' ', ',', '\t', '\n', '\r'])
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        cache.insert(device.to_string(), set.clone());
        set
    }

    pub fn weights_path_for(model_path: &Path) -> Option<std::path::PathBuf> {
        if model_path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("xml"))
        {
            let b = model_path.with_extension("bin");
            if b.exists() { Some(b) } else { None }
        } else {
            None
        }
    }

    pub fn properties_for(kind: DeviceKind, cache_dir: Option<&Path>) -> Vec<(&'static str, String)> {
        Self::properties_for_cpu(kind, cache_dir, CpuTopology::current())
    }

    pub fn properties_for_cpu(
        kind: DeviceKind,
        cache_dir: Option<&Path>,
        cpu: &CpuTopology,
    ) -> Vec<(&'static str, String)> {
        let mut p = vec![
            ("PERFORMANCE_HINT", "LATENCY".to_string()),
            ("PERFORMANCE_HINT_NUM_REQUESTS", "1".to_string()),
        ];
        match kind {
            DeviceKind::Npu => {
                p.push(("NPU_TURBO", "NO".to_string()));
                p.push(("WORKLOAD_TYPE", "EFFICIENT".to_string()));
                p.push(("MODEL_PRIORITY", "LOW".to_string()));
            }
            DeviceKind::Gpu => {
                p.push(("GPU_QUEUE_THROTTLE", "LOW".to_string()));
                p.push(("GPU_QUEUE_PRIORITY", "LOW".to_string()));
                p.push(("MODEL_PRIORITY", "LOW".to_string()));
                p.push(("INFERENCE_PRECISION_HINT", "f32".to_string()));
            }
            DeviceKind::Cpu => {
                p.push(("INFERENCE_NUM_THREADS", cpu.session_threads().to_string()));
                if cpu.ecore_only() {
                    p.push(("SCHEDULING_CORE_TYPE", "ECORE_ONLY".to_string()));
                }
                p.push(("INFERENCE_PRECISION_HINT", "f32".to_string()));
                p.push(("ENABLE_CPU_PINNING", "NO".to_string()));
            }
        }
        if let Some(dir) = cache_dir {
            let s = dir.to_string_lossy();
            if !s.is_empty() {
                p.push(("CACHE_DIR", s.into_owned()));
            }
        }
        p
    }
}

impl IInferenceBackend for OpenVinoBackend {
    fn name(&self) -> &str {
        "OpenVINO"
    }

    fn version(&self) -> &str {
        &self.version
    }

    fn npu_driver_version(&self) -> &str {
        &self.npu_driver
    }

    fn gpu_driver_version(&self) -> &str {
        &self.gpu_driver
    }

    fn devices(&self) -> &[DeviceInfo] {
        &self.devices
    }

    fn device_luid(&self, device_id: &str) -> Option<u64> {
        self.luids.get(device_id).copied()
    }

    fn is_openvino_backend(&self) -> bool {
        true
    }

    fn load(
        &self,
        model_path: &Path,
        device: &DeviceInfo,
        cache_dir: Option<&Path>,
        static_shapes: Option<&HashMap<String, Vec<i64>>>,
    ) -> Result<Box<dyn IInferenceSession>, WorkerError> {
        let api = &self.core.api;
        let graph = CompileCache::graph_label(model_path, static_shapes);
        let tag = CompileCache::device_tag(
            &device.id,
            &device.name,
            &Self::properties_for(device.kind, None),
        );
        let use_own_blob = cache_dir.is_some()
            && api.supports_own_blob()
            && std::env::var_os("BR_OV_IMPORT").is_none_or(|v| v != "0");

        if use_own_blob && let Some(cd) = cache_dir {
            let blob = CompileCache::blob(cd, model_path, &tag, static_shapes);
            if blob.is_file() {
                CompileCache::mark_used(&blob);
                match self.try_import_blob(&blob, device, &graph) {
                    Ok(session) => return Ok(session),
                    Err(why) => {
                        let _ = fs::remove_file(&blob);
                        let n = CompileCache::note_refused(&blob);
                        Log::warn(&format!(
                            "import {graph} on {} failed ({why}), {n} time(s); recompiling",
                            device.id
                        ));
                    }
                }
            }
        }

        let model_w = wide_null(model_path);
        let bin_path = Self::weights_path_for(model_path);
        let bin_w = bin_path.as_deref().map(wide_null);

        let mut model_ptr: *mut c_void = std::ptr::null_mut();
        api.check(
            // SAFETY: self.core.ptr is live, model_w and optional bin_w are NUL-terminated UTF-16 paths, and model_ptr is wrapped in ModelGuard.
            unsafe {
                (api.ov_core_read_model_unicode)(
                    self.core.ptr,
                    model_w.as_ptr(),
                    bin_w.as_ref().map_or(std::ptr::null(), |v| v.as_ptr()),
                    &mut model_ptr,
                )
            },
            "read model",
        )
        .map_err(|e| WorkerError::DeviceFailed(format!("{} {e}", device.label())))?;

        let _model_guard = ModelGuard {
            ptr: model_ptr,
            api: api.clone(),
        };

        if let Some(shapes) = static_shapes {
            for (name, dims) in shapes {
                let mut ps = OvPartialShape {
                    rank: OvDimension { min: 0, max: 0 },
                    dims: std::ptr::null_mut(),
                };
                api.check(
                    // SAFETY: dims points to dims.len() valid i64 dimensions and ps is freed by ov_partial_shape_free below.
                    unsafe {
                        (api.ov_partial_shape_create_static)(
                            dims.len() as i64,
                            dims.as_ptr(),
                            &mut ps,
                        )
                    },
                    "partial shape",
                )
                .map_err(|e| WorkerError::DeviceFailed(format!("{} {e}", device.label())))?;
                let c_name = CString::new(name.as_str()).map_err(|_| {
                    WorkerError::DeviceFailed(format!("{} invalid tensor name", device.label()))
                })?;
                // SAFETY: model_ptr is live, c_name is NUL-terminated, and ps is a valid partial shape.
                let res =
                    unsafe { (api.ov_model_reshape_input_by_name)(model_ptr, c_name.as_ptr(), ps) };
                // SAFETY: ps was created by ov_partial_shape_create_static above and is freed once here.
                unsafe { (api.ov_partial_shape_free)(&mut ps) };
                api.check(res, &format!("reshape {name}"))
                    .map_err(|e| WorkerError::DeviceFailed(format!("{} {e}", device.label())))?;
            }
        }

        let inputs = model_ports(api, model_ptr, true)
            .map_err(|e| WorkerError::DeviceFailed(format!("{} {e}", device.label())))?;
        let outputs = model_ports(api, model_ptr, false)
            .map_err(|e| WorkerError::DeviceFailed(format!("{} {e}", device.label())))?;

        if device.kind == DeviceKind::Npu
            && inputs
                .iter()
                .chain(outputs.iter())
                .any(|p| p.shape.iter().any(|&d| d < 0))
        {
            return Err(WorkerError::DeviceFailed(format!(
                "{} NPU needs a static-shape model",
                device.label()
            )));
        }

        if let Some(cd) = cache_dir {
            let _ = fs::create_dir_all(cd);
        }

        let props_cache = if use_own_blob { None } else { cache_dir };
        let supported = self.supported_props(&device.id);
        let props: Vec<(CString, CString)> = Self::properties_for(device.kind, props_cache)
            .into_iter()
            .filter(|(k, _)| supported.is_empty() || *k == "CACHE_DIR" || supported.contains(*k))
            .filter_map(|(k, v)| Some((CString::new(k).ok()?, CString::new(v).ok()?)))
            .collect();
        let native_props: Vec<OvProperty> = props
            .iter()
            .map(|(k, v)| OvProperty {
                key: k.as_ptr(),
                value: v.as_ptr(),
            })
            .collect();

        let dev_c = CString::new(device.id.as_str()).map_err(|_| {
            WorkerError::DeviceFailed(format!("{} invalid device id", device.label()))
        })?;
        let marker =
            cache_dir.map(|d| CompileCache::marker(d, model_path, &tag, static_shapes));
        let marker_existed = marker.as_ref().is_some_and(|m| m.exists());
        let mut compiled_ptr: *mut c_void = std::ptr::null_mut();
        let started = Instant::now();
        let st = {
            let _full_speed = CompileCache::full_speed(marker.is_some(), marker_existed)
                .then(|| FullSpeed::begin(&format!("first compile of {graph} on {}", device.id)));
            // SAFETY: self.core.ptr and model_ptr are live, dev_c and all CStrings in props outlive native_props, and compiled_ptr is a valid out-pointer.
            unsafe {
                (api.ov_core_compile_model_props)(
                    self.core.ptr,
                    model_ptr,
                    dev_c.as_ptr(),
                    native_props.len(),
                    native_props.as_ptr(),
                    &mut compiled_ptr,
                )
            }
        };
        let took = started.elapsed();
        if st != OV_OK {
            return Err(WorkerError::DeviceFailed(format!(
                "{} compile failed: {}",
                device.label(),
                api.last_error(st)
            )));
        }
        let used = CompileCache::classify(marker.is_some(), marker_existed, took);
        Log::info(&format!(
            "compile {graph} on {}: {} ms (cache: {})",
            device.id,
            took.as_millis(),
            used.label()
        ));
        match (used, cache_dir, marker.as_ref()) {
            (CompileCacheUse::MarkerPresentButSlow, Some(dir), _) => {
                let (files, bytes) = CompileCache::dir_stats(dir);
                Log::warn(&format!(
                    "compile {graph} on {} took {} s although it was compiled before: cache dir {} holds {files} files, {} MB",
                    device.id,
                    took.as_secs(),
                    dir.display(),
                    bytes >> 20
                ));
            }
            (CompileCacheUse::First, _, Some(m)) => {
                if let Err(e) = fs::write(m, format!("{} ms\r\n", took.as_millis())) {
                    Log::warn(&format!("compile marker not written: {}", e.kind()));
                }
            }
            _ => {}
        }

        if use_own_blob
            && let Some(cd) = cache_dir
            && let blob = CompileCache::blob(cd, model_path, &tag, static_shapes)
            && CompileCache::refused_count(&blob) < CompileCache::MAX_REFUSED
            && let Err(why) = export_blob(api, compiled_ptr, &blob)
        {
            Log::warn(&format!("export blob {} failed: {why}", blob.display()));
        }

        let mut req_ptr: *mut c_void = std::ptr::null_mut();
        if let Err(e) = api.check(
            // SAFETY: compiled_ptr is a valid compiled model handle and req_ptr is a valid stack out-pointer.
            unsafe { (api.ov_compiled_model_create_infer_request)(compiled_ptr, &mut req_ptr) },
            "infer request",
        ) {
            // SAFETY: compiled_ptr is owned here and not yet transferred to OvSessionState, so freeing it on error avoids a leak.
            unsafe { (api.ov_compiled_model_free)(compiled_ptr) };
            return Err(WorkerError::DeviceFailed(format!("{} {e}", device.label())));
        }
        note_devices(api, compiled_ptr, device);

        Ok(Box::new(OvSession {
            device: device.clone(),
            inputs,
            outputs,
            state: Mutex::new(OvSessionState {
                core: self.core.clone(),
                compiled: compiled_ptr,
                request: req_ptr,
                _blob: None,
            }),
        }))
    }
}

impl OpenVinoBackend {
    fn try_import_blob(
        &self,
        blob_path: &Path,
        device: &DeviceInfo,
        graph: &str,
    ) -> Result<Box<dyn IInferenceSession>, String> {
        let api = &self.core.api;
        let import_fn = api
            .ov_core_import_model
            .ok_or_else(|| "ov_core_import_model unavailable".to_string())?;
        let dev_c = CString::new(device.id.as_str()).map_err(|_| "invalid device id".to_string())?;
        let started = Instant::now();
        let mapped = MappedBlob::open(blob_path)?;
        let mut compiled_ptr: *mut c_void = std::ptr::null_mut();
        // SAFETY: self.core.ptr is live, mapped provides a readable memory view of mapped.len() bytes kept alive in OvSessionState, and dev_c is NUL-terminated.
        let st = unsafe {
            import_fn(
                self.core.ptr,
                mapped.as_c_ptr(),
                mapped.len(),
                dev_c.as_ptr(),
                &mut compiled_ptr,
            )
        };
        api.check(st, "import model")?;

        let compiled_guard = CompiledModelGuard {
            ptr: compiled_ptr,
            api: api.clone(),
        };
        let inputs = compiled_ports(api, compiled_guard.ptr, true)?;
        let outputs = compiled_ports(api, compiled_guard.ptr, false)?;
        let mut req_ptr: *mut c_void = std::ptr::null_mut();
        api.check(
            // SAFETY: compiled_guard.ptr is a live compiled model handle and req_ptr is a valid stack out-pointer.
            unsafe {
                (api.ov_compiled_model_create_infer_request)(compiled_guard.ptr, &mut req_ptr)
            },
            "infer request",
        )?;
        note_devices(api, compiled_guard.ptr, device);
        let compiled = compiled_guard.disarm();
        Log::info(&format!(
            "import {graph} on {}: {} ms",
            device.id,
            started.elapsed().as_millis()
        ));
        Ok(Box::new(OvSession {
            device: device.clone(),
            inputs,
            outputs,
            state: Mutex::new(OvSessionState {
                core: self.core.clone(),
                compiled,
                request: req_ptr,
                _blob: Some(mapped),
            }),
        }))
    }
}

fn export_blob(api: &OvApi, compiled_ptr: *mut c_void, blob_path: &Path) -> Result<(), String> {
    let export_fn = api
        .ov_compiled_model_export_model
        .ok_or_else(|| "ov_compiled_model_export_model unavailable".to_string())?;
    let tmp = blob_path.with_extension(format!("{}.tmp", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let utf8 = tmp
        .to_str()
        .ok_or_else(|| "non-utf8 blob path".to_string())?;
    let c_path = CString::new(utf8).map_err(|_| "interior nul in blob path".to_string())?;
    // SAFETY: compiled_ptr is a live compiled model handle owned by caller and c_path is NUL-terminated UTF-8.
    let res = api.check(unsafe { export_fn(compiled_ptr, c_path.as_ptr()) }, "export model");
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
        return res;
    }
    fs::rename(&tmp, blob_path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        e.to_string()
    })
}

struct MappedBlob {
    file: HANDLE,
    mapping: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    len: usize,
}

impl MappedBlob {
    fn open(path: &Path) -> Result<Self, String> {
        let wide = wide_null(path);
        // SAFETY: wide is NUL-terminated UTF-16; returned file handle is closed on error or MappedBlob::drop.
        let file = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                GENERIC_READ.0,
                FILE_SHARE_READ | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        }
        .map_err(|e| format!("CreateFileW: {e}"))?;
        let mut size = 0i64;
        // SAFETY: file is an open handle and size is a valid stack out-pointer.
        if unsafe { GetFileSizeEx(file, &mut size) }.is_err() || size <= 0 {
            // SAFETY: file is owned here and closed once on error before returning.
            unsafe {
                let _ = CloseHandle(file);
            }
            return Err("empty or unreadable blob".to_string());
        }
        let Ok(len) = usize::try_from(size) else {
            // SAFETY: file is owned here and closed once on error before returning.
            unsafe {
                let _ = CloseHandle(file);
            }
            return Err("blob too large".to_string());
        };
        // SAFETY: file is an open read-only file handle; returned mapping handle is owned and closed on error or drop.
        let mapping = match unsafe { CreateFileMappingW(file, None, PAGE_READONLY, 0, 0, None) } {
            Ok(h) => h,
            Err(e) => {
                // SAFETY: file is owned here and closed once on error before returning.
                unsafe {
                    let _ = CloseHandle(file);
                }
                return Err(format!("CreateFileMappingW: {e}"));
            }
        };
        // SAFETY: mapping is a live read-only file mapping handle; returned view is unmapped on drop.
        let view = unsafe { MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 0) };
        if view.Value.is_null() {
            // SAFETY: mapping and file are owned here and closed once on error before returning.
            unsafe {
                let _ = CloseHandle(mapping);
                let _ = CloseHandle(file);
            }
            return Err(format!(
                "MapViewOfFile: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(Self {
            file,
            mapping,
            view,
            len,
        })
    }

    fn as_c_ptr(&self) -> *const c_char {
        self.view.Value.cast::<c_char>()
    }

    fn len(&self) -> usize {
        self.len
    }
}

impl Drop for MappedBlob {
    fn drop(&mut self) {
        if !self.view.Value.is_null() {
            // SAFETY: view was mapped by MapViewOfFile and is unmapped once before closing mapping/file handles.
            let _ = unsafe { UnmapViewOfFile(self.view) };
            self.view.Value = std::ptr::null_mut();
        }
        if !self.mapping.is_invalid() {
            // SAFETY: mapping was created by CreateFileMappingW and is closed once on drop.
            let _ = unsafe { CloseHandle(self.mapping) };
        }
        if !self.file.is_invalid() {
            // SAFETY: file was opened by CreateFileW and is closed once on drop.
            let _ = unsafe { CloseHandle(self.file) };
        }
    }
}

struct CompiledModelGuard {
    ptr: *mut c_void,
    api: Arc<OvApi>,
}

impl CompiledModelGuard {
    fn disarm(mut self) -> *mut c_void {
        let p = self.ptr;
        self.ptr = std::ptr::null_mut();
        p
    }
}

impl Drop for CompiledModelGuard {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: CompiledModelGuard exclusively owns self.ptr unless disarmed and frees it once on drop.
            unsafe { (self.api.ov_compiled_model_free)(self.ptr) };
        }
    }
}

struct ModelGuard {
    ptr: *mut c_void,
    api: Arc<OvApi>,
}

impl Drop for ModelGuard {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: ModelGuard exclusively owns self.ptr and frees it once on drop.
            unsafe { (self.api.ov_model_free)(self.ptr) };
        }
    }
}

struct TensorGuard {
    ptr: *mut c_void,
    api: Arc<OvApi>,
}

impl Drop for TensorGuard {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: TensorGuard exclusively owns self.ptr and frees it once on drop.
            unsafe { (self.api.ov_tensor_free)(self.ptr) };
        }
    }
}

struct OvSessionState {
    request: *mut c_void,
    compiled: *mut c_void,
    core: Arc<OvCore>,
    _blob: Option<MappedBlob>,
}

// SAFETY: OvSessionState exclusively owns its OpenVINO infer request, compiled model, and mapped blob, and is only accessed behind OvSession::state Mutex.
unsafe impl Send for OvSessionState {}

impl Drop for OvSessionState {
    fn drop(&mut self) {
        let api = &self.core.api;
        if !self.request.is_null() {
            // SAFETY: request is freed before compiled and _blob so the infer request never outlives its parent model.
            unsafe { (api.ov_infer_request_free)(self.request) };
            self.request = std::ptr::null_mut();
        }
        if !self.compiled.is_null() {
            // SAFETY: compiled is exclusively owned by self and freed after request and before _blob drops.
            unsafe { (api.ov_compiled_model_free)(self.compiled) };
            self.compiled = std::ptr::null_mut();
        }
    }
}

struct OvSession {
    device: DeviceInfo,
    inputs: Vec<TensorSpec>,
    outputs: Vec<TensorSpec>,
    state: Mutex<OvSessionState>,
}

impl IInferenceSession for OvSession {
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
        // LOCK: OvSession::state serializes input binding, inference, and output reads on the single ov_infer_request_t.
        let st = self.state.lock().expect("ov session lock");
        self.infer(&st, feed)?;
        let mut result = HashMap::new();
        for (i, out_spec) in self.outputs.iter().enumerate() {
            let ht = self.output(&st, i, |shape, floats| Ok(HostTensor::f(&out_spec.name, floats.into_vec(), shape)))?;
            result.insert(out_spec.name.clone(), ht);
        }
        Ok(result)
    }

    fn run_with(&self, feed: &[HostTensor], read: super::OutputReader<'_>) -> Result<(), WorkerError> {
        // LOCK: OvSession::state is held while the lent output slice is read, so no other run can overwrite it.
        let st = self.state.lock().expect("ov session lock");
        self.infer(&st, feed)?;
        self.output(&st, 0, |shape, floats| match floats {
            OvFloats::Lent(v) => read(shape, v),
            OvFloats::Owned(v) => read(shape, &crate::ZeroOnDrop::new(v)),
        })
    }
}

impl OvSession {
    fn infer(&self, st: &OvSessionState, feed: &[HostTensor]) -> Result<(), WorkerError> {
        let api = &st.core.api;
        let mut created: Vec<TensorGuard> = Vec::with_capacity(feed.len());

        for t in feed {
            let idx = super::match_input(&self.inputs, t).ok_or_else(|| {
                let names: Vec<&str> = self.inputs.iter().map(|s| s.name.as_str()).collect();
                WorkerError::DeviceFailed(format!(
                    "unknown input {} (graph inputs: {})",
                    t.name,
                    names.join(", ")
                ))
            })?;
            set_input(api, &self.device, st.request, t, idx, &self.inputs[idx], &mut created)?;
        }

        // SAFETY: st.request is exclusively locked and all input tensors in created remain alive until after inference returns.
        let infer_st = unsafe { (api.ov_infer_request_infer)(st.request) };
        if infer_st != OV_OK {
            return Err(WorkerError::DeviceFailed(format!(
                "{} infer: {}",
                self.device.label(),
                api.last_error(infer_st)
            )));
        }
        Ok(())
    }

    fn output<T>(
        &self,
        st: &OvSessionState,
        i: usize,
        read: impl FnOnce(&[i64], OvFloats<'_>) -> Result<T, WorkerError>,
    ) -> Result<T, WorkerError> {
        let api = &st.core.api;
        let fail = |e: String| WorkerError::DeviceFailed(format!("{} {e}", self.device.label()));
        let name = &self.outputs.get(i).ok_or_else(|| fail(format!("has no output {i}")))?.name;
        let mut out_tensor: *mut c_void = std::ptr::null_mut();
        api.check(
            // SAFETY: st.request is locked, i is a valid output port index, and out_tensor is wrapped in TensorGuard.
            unsafe { (api.ov_infer_request_get_output_tensor_by_index)(st.request, i, &mut out_tensor) },
            "output",
        )
        .map_err(fail)?;
        let guard = TensorGuard {
            ptr: out_tensor,
            api: api.clone(),
        };
        let (dims, floats) = read_float(api, name, &guard).map_err(fail)?;
        read(&dims, floats)
    }
}

enum OvFloats<'a> {
    Lent(&'a [f32]),
    Owned(Vec<f32>),
}

impl OvFloats<'_> {
    fn into_vec(self) -> Vec<f32> {
        match self {
            Self::Lent(v) => v.to_vec(),
            Self::Owned(v) => v,
        }
    }
}

fn set_input(
    api: &Arc<OvApi>,
    device: &DeviceInfo,
    request: *mut c_void,
    t: &HostTensor,
    idx: usize,
    spec: &TensorSpec,
    created: &mut Vec<TensorGuard>,
) -> Result<(), WorkerError> {
    let et = match spec.ty {
        TensorType::Float32 => ET_F32,
        TensorType::Int64 => ET_I64,
        TensorType::Int32 => ET_I32,
        TensorType::Float16 => ET_F16,
        TensorType::Other => {
            return Err(WorkerError::DeviceFailed(format!(
                "input {} has an unsupported element type",
                t.name
            )));
        }
    };
    let mut shape = OvShape {
        rank: 0,
        dims: std::ptr::null_mut(),
    };
    api.check(
        // SAFETY: t.shape provides t.shape.len() valid i64 dimensions and shape is freed by ov_shape_free below.
        unsafe { (api.ov_shape_create)(t.shape.len() as i64, t.shape.as_ptr(), &mut shape) },
        "shape",
    )
    .map_err(|e| WorkerError::DeviceFailed(format!("{} {e}", device.label())))?;

    let mut tensor_ptr: *mut c_void = std::ptr::null_mut();
    // SAFETY: shape was initialized by ov_shape_create and tensor_ptr is wrapped in TensorGuard on success.
    let cr = unsafe { (api.ov_tensor_create)(et, shape, &mut tensor_ptr) };
    // SAFETY: shape was created by ov_shape_create above and is freed once here.
    unsafe { (api.ov_shape_free)(&mut shape) };
    api.check(cr, "tensor")
        .map_err(|e| WorkerError::DeviceFailed(format!("{} {e}", device.label())))?;
    created.push(TensorGuard {
        ptr: tensor_ptr,
        api: api.clone(),
    });

    let mut data_ptr: *mut c_void = std::ptr::null_mut();
    api.check(
        // SAFETY: tensor_ptr is a live OpenVINO tensor handle and data_ptr receives its backing buffer pointer.
        unsafe { (api.ov_tensor_data)(tensor_ptr, &mut data_ptr) },
        "tensor data",
    )
    .map_err(|e| WorkerError::DeviceFailed(format!("{} {e}", device.label())))?;

    let n = t
        .shape
        .iter()
        .try_fold(1usize, |a, &b| usize::try_from(b).ok().and_then(|u| a.checked_mul(u)))
        .ok_or_else(|| WorkerError::DeviceFailed(format!("invalid input shape for {}", t.name)))?;

    match spec.ty {
        TensorType::Float32 => {
            let src = need_slice(t.floats.as_deref(), n, &t.name)?;
            // SAFETY: tensor_ptr was allocated for n ET_F32 elements, so data_ptr is writable and aligned for n f32s.
            let dst = unsafe { ov_slice_mut(data_ptr.cast::<f32>(), n) };
            dst.copy_from_slice(src);
        }
        TensorType::Float16 => {
            let src = need_slice(t.floats.as_deref(), n, &t.name)?;
            // SAFETY: tensor_ptr was allocated for n ET_F16 elements, so data_ptr is writable and aligned for n u16s.
            let dst = unsafe { ov_slice_mut(data_ptr.cast::<u16>(), n) };
            for (d, &s) in dst.iter_mut().zip(src.iter()) {
                *d = f16::from_f32(s).to_bits();
            }
        }
        TensorType::Int64 => {
            let src = need_slice(t.longs.as_deref(), n, &t.name)?;
            // SAFETY: tensor_ptr was allocated for n ET_I64 elements, so data_ptr is writable and aligned for n i64s.
            let dst = unsafe { ov_slice_mut(data_ptr.cast::<i64>(), n) };
            dst.copy_from_slice(src);
        }
        TensorType::Int32 => {
            let src = need_slice(t.longs.as_deref(), n, &t.name)?;
            // SAFETY: tensor_ptr was allocated for n ET_I32 elements, so data_ptr is writable and aligned for n i32s.
            let dst = unsafe { ov_slice_mut(data_ptr.cast::<i32>(), n) };
            for (d, &s) in dst.iter_mut().zip(src.iter()) {
                *d = i32::try_from(s).map_err(|_| {
                    WorkerError::DeviceFailed(format!("input {} value out of Int32 range", t.name))
                })?;
            }
        }
        TensorType::Other => unreachable!(),
    }

    let st = if let Some(by_index) = api.ov_infer_request_set_input_tensor_by_index {
        // SAFETY: request is exclusively locked, idx indexes the compiled model's inputs, and tensor_ptr is kept alive in created.
        unsafe { by_index(request, idx, tensor_ptr) }
    } else {
        let c_name = CString::new(t.name.as_str())
            .map_err(|_| WorkerError::DeviceFailed(format!("invalid input name {}", t.name)))?;
        // SAFETY: request is exclusively locked, c_name is NUL-terminated, and tensor_ptr is kept alive in created.
        unsafe { (api.ov_infer_request_set_tensor)(request, c_name.as_ptr(), tensor_ptr) }
    };
    api.check(st, &format!("set input {}", t.name))
        .map_err(|e| WorkerError::DeviceFailed(format!("{} {e}", device.label())))?;
    Ok(())
}

fn need_slice<'a, T>(opt: Option<&'a [T]>, n: usize, name: &str) -> Result<&'a [T], WorkerError> {
    let s = opt.ok_or_else(|| {
        WorkerError::DeviceFailed(format!("input {name} has the wrong size or type"))
    })?;
    if s.len() < n {
        return Err(WorkerError::DeviceFailed(format!(
            "input {name} has the wrong size or type"
        )));
    }
    Ok(&s[..n])
}

fn read_float<'a>(api: &OvApi, name: &str, guard: &'a TensorGuard) -> Result<(Vec<i64>, OvFloats<'a>), String> {
    let tensor = guard.ptr;
    let mut shape = OvShape {
        rank: 0,
        dims: std::ptr::null_mut(),
    };
    // SAFETY: tensor is a live OpenVINO output tensor handle and shape is freed by ov_shape_free below.
    api.check(unsafe { (api.ov_tensor_get_shape)(tensor, &mut shape) }, "output shape")?;
    // SAFETY: ov_tensor_get_shape succeeded and populated shape.dims with shape.rank (non-negative) i64 values.
    let dims = unsafe { ov_slice(shape.dims, shape.rank as usize) }.to_vec();
    // SAFETY: shape was populated by ov_tensor_get_shape above and is freed once here.
    unsafe { (api.ov_shape_free)(&mut shape) };

    let mut et: c_int = 0;
    api.check(
        // SAFETY: tensor is a live OpenVINO output tensor handle and et is a valid stack out-pointer.
        unsafe { (api.ov_tensor_get_element_type)(tensor, &mut et) },
        "output type",
    )?;
    let mut size: usize = 0;
    // SAFETY: tensor is a live OpenVINO output tensor handle and size is a valid stack out-pointer.
    api.check(unsafe { (api.ov_tensor_get_size)(tensor, &mut size) }, "output size")?;
    let mut data_ptr: *mut c_void = std::ptr::null_mut();
    // SAFETY: tensor is a live OpenVINO output tensor handle and data_ptr receives its backing buffer pointer.
    api.check(unsafe { (api.ov_tensor_data)(tensor, &mut data_ptr) }, "output data")?;

    let floats = match et {
        ET_F32 => {
            // SAFETY: tensor element type is ET_F32 and size matches its element count, so data_ptr holds size valid f32s;
            //  the slice borrows guard, which keeps the tensor alive, and the caller holds the session lock while it reads.
            OvFloats::Lent(unsafe { ov_slice(data_ptr.cast::<f32>(), size) })
        }
        ET_F16 => {
            // SAFETY: tensor element type is ET_F16 and size matches its element count, so data_ptr holds size valid u16s.
            let src = unsafe { ov_slice(data_ptr.cast::<u16>(), size) };
            OvFloats::Owned(src.iter().map(|&s| f16::from_bits(s).to_f32()).collect())
        }
        ET_BF16 => {
            // SAFETY: tensor element type is ET_BF16 and size matches its element count, so data_ptr holds size valid u16s.
            let src = unsafe { ov_slice(data_ptr.cast::<u16>(), size) };
            OvFloats::Owned(src.iter().map(|&s| f32::from_bits((s as u32) << 16)).collect())
        }
        _ => return Err(format!("output {name} is not floating point")),
    };
    Ok((dims, floats))
}

fn model_ports(api: &OvApi, model: *mut c_void, input: bool) -> Result<Vec<TensorSpec>, String> {
    let (size_fn, by_index_fn) = if input {
        (api.ov_model_inputs_size, api.ov_model_const_input_by_index)
    } else {
        (api.ov_model_outputs_size, api.ov_model_const_output_by_index)
    };
    read_ports_with(api, model, size_fn, by_index_fn, input)
}

fn compiled_ports(
    api: &OvApi,
    compiled: *mut c_void,
    input: bool,
) -> Result<Vec<TensorSpec>, String> {
    let (size_fn, by_index_fn) = if input {
        (
            api.ov_compiled_model_inputs_size
                .ok_or_else(|| "ov_compiled_model_inputs_size unavailable".to_string())?,
            api.ov_compiled_model_input_by_index
                .ok_or_else(|| "ov_compiled_model_input_by_index unavailable".to_string())?,
        )
    } else {
        (
            api.ov_compiled_model_outputs_size
                .ok_or_else(|| "ov_compiled_model_outputs_size unavailable".to_string())?,
            api.ov_compiled_model_output_by_index
                .ok_or_else(|| "ov_compiled_model_output_by_index unavailable".to_string())?,
        )
    };
    read_ports_with(api, compiled, size_fn, by_index_fn, input)
}

fn read_ports_with(
    api: &OvApi,
    obj: *mut c_void,
    size_fn: unsafe extern "C" fn(*mut c_void, *mut usize) -> c_int,
    by_index_fn: unsafe extern "C" fn(*mut c_void, usize, *mut *mut c_void) -> c_int,
    input: bool,
) -> Result<Vec<TensorSpec>, String> {
    let mut n: usize = 0;
    // SAFETY: obj is a live OpenVINO model or compiled model handle and n is a valid stack out-pointer.
    api.check(unsafe { size_fn(obj, &mut n) }, "ports")?;
    let mut list = Vec::with_capacity(n);
    for i in 0..n {
        let mut port: *mut c_void = std::ptr::null_mut();
        // SAFETY: obj is live, i < n, and port is freed by ov_output_const_port_free below.
        api.check(unsafe { by_index_fn(obj, i, &mut port) }, "port")?;
        let mut name_ptr: *mut c_char = std::ptr::null_mut();
        // SAFETY: port is a live OpenVINO port handle and name_ptr receives an OpenVINO-allocated C string.
        let name = if unsafe { (api.ov_port_get_any_name)(port, &mut name_ptr) } == OV_OK {
            // SAFETY: ov_port_get_any_name succeeded and allocated name_ptr via OpenVINO.
            unsafe { api.take_string(name_ptr) }
        } else {
            format!("{}{i}", if input { "in" } else { "out" })
        };
        let mut et: c_int = 0;
        // SAFETY: port is a live OpenVINO port handle and et is a valid stack out-pointer.
        unsafe { (api.ov_port_get_element_type)(port, &mut et) };
        let mut shape = OvShape {
            rank: 0,
            dims: std::ptr::null_mut(),
        };
        // SAFETY: port is a live OpenVINO port handle and shape is freed by ov_shape_free if populated.
        let dims = if unsafe { (api.ov_const_port_get_shape)(port, &mut shape) } == OV_OK {
            // SAFETY: ov_const_port_get_shape succeeded and populated shape.dims with shape.rank (non-negative) i64 values.
            let d = unsafe { ov_slice(shape.dims, shape.rank as usize) }.to_vec();
            // SAFETY: shape was populated by ov_const_port_get_shape above and is freed once here.
            unsafe { (api.ov_shape_free)(&mut shape) };
            d
        } else {
            vec![-1]
        };
        // SAFETY: port was returned by by_index_fn above and is freed once here.
        unsafe { (api.ov_output_const_port_free)(port) };
        list.push(TensorSpec {
            name,
            ty: map_element_type(et),
            shape: dims,
        });
    }
    Ok(list)
}

pub fn map_element_type(et: c_int) -> TensorType {
    match et {
        ET_F32 => TensorType::Float32,
        ET_I64 => TensorType::Int64,
        ET_I32 => TensorType::Int32,
        ET_F16 => TensorType::Float16,
        _ => TensorType::Other,
    }
}

pub fn parse_device_luid(text: &str) -> Option<u64> {
    let t = text.trim();
    if t.len() != 16 {
        return None;
    }
    u64::from_str_radix(t, 16).ok().map(u64::swap_bytes).filter(|l| *l != 0)
}

fn get_prop(api: &OvApi, core: *mut c_void, device: &str, key: &str) -> Option<String> {
    let dev_c = CString::new(device).ok()?;
    let key_c = CString::new(key).ok()?;
    let mut val_ptr: *mut c_char = std::ptr::null_mut();
    // SAFETY: core is a live ov_core_t handle, dev_c and key_c are NUL-terminated, and val_ptr is freed via take_string.
    if unsafe { (api.ov_core_get_property)(core, dev_c.as_ptr(), key_c.as_ptr(), &mut val_ptr) }
        == OV_OK
    {
        // SAFETY: ov_core_get_property succeeded and allocated val_ptr via OpenVINO.
        Some(unsafe { api.take_string(val_ptr) })
    } else {
        None
    }
}

fn note_devices(api: &OvApi, compiled: *const c_void, device: &DeviceInfo) {
    let Some(get) = api.ov_compiled_model_get_property.filter(|_| super::proof::watching()) else {
        return;
    };
    let mut value: *mut c_char = std::ptr::null_mut();
    // SAFETY: compiled is a live compiled model, the key is NUL-terminated and value is freed via take_string.
    if unsafe { get(compiled, c"EXECUTION_DEVICES".as_ptr(), &mut value) } == OV_OK {
        // SAFETY: the call succeeded and allocated value via OpenVINO.
        let names = unsafe { api.take_string(value) };
        let parts = names.split_whitespace().map(|n| (n.trim_matches(['(', ')']).to_string(), 1)).collect();
        super::proof::note(device, parts);
    }
}

fn wide_null(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain(Some(0)).collect()
}

unsafe fn ov_slice<'a, T>(p: *const T, n: usize) -> &'a [T] {
    if p.is_null() || n == 0 {
        &[]
    } else {
        // SAFETY: caller guarantees p is non-null, properly aligned for T, and valid for n initialized elements for 'a.
        unsafe { std::slice::from_raw_parts(p, n) }
    }
}

unsafe fn ov_slice_mut<'a, T>(p: *mut T, n: usize) -> &'a mut [T] {
    if p.is_null() || n == 0 {
        &mut []
    } else {
        // SAFETY: caller guarantees p is non-null, properly aligned for T, and exclusively writable for n elements for 'a.
        unsafe { std::slice::from_raw_parts_mut(p, n) }
    }
}
