// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

pub mod amd_checked;
pub mod compile_cache;
pub mod device_selection;
pub mod dxgi;
pub mod gpu_selection;
pub mod nsfw_plan;
pub mod nsfw_precision;
pub mod onnx;
pub mod openvino;
pub mod winml_catalog;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use libloading::os::windows::Library as WinLibrary;
use serde::{Deserialize, Serialize};
use windows::Win32::System::LibraryLoader::{
    LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
};

use crate::protocol::WorkerError;

pub const PLUGIN_EP_PREFIX: &str = "Plugin:";
pub const EXPERIMENTAL_SUFFIX: &str = " (Experimental)";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DeviceKind {
    Npu,
    Gpu,
    Cpu,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    pub kind: DeviceKind,
    pub id: String,
    pub name: String,
    pub ep: String,
    pub integrated: Option<bool>,
}

impl DeviceInfo {
    pub fn new(
        kind: DeviceKind,
        id: impl Into<String>,
        name: impl Into<String>,
        ep: impl Into<String>,
        integrated: Option<bool>,
    ) -> Self {
        Self {
            kind,
            id: id.into(),
            name: name.into(),
            ep: ep.into(),
            integrated,
        }
    }

    pub fn is_experimental(&self) -> bool {
        self.ep.starts_with(PLUGIN_EP_PREFIX)
    }

    pub fn label(&self) -> &'static str {
        match self.kind {
            DeviceKind::Npu => "NPU",
            DeviceKind::Gpu => "GPU",
            DeviceKind::Cpu => "CPU",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TensorType {
    Float32,
    Int64,
    Int32,
    Float16,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TensorSpec {
    pub name: String,
    pub ty: TensorType,
    pub shape: Vec<i64>,
}

pub fn match_input(specs: &[TensorSpec], t: &HostTensor) -> Option<usize> {
    if let Some(i) = specs.iter().position(|s| s.name == t.name) {
        return Some(i);
    }
    let floats = t.floats.is_some();
    let rank = t.shape.len();
    let fits = |s: &TensorSpec| {
        let float_spec = matches!(s.ty, TensorType::Float32 | TensorType::Float16);
        let int_spec = matches!(s.ty, TensorType::Int64 | TensorType::Int32);
        (floats && float_spec || !floats && int_spec) && (s.shape.len() == rank || s.shape == [-1])
    };
    let mut hits = specs.iter().enumerate().filter(|(_, s)| fits(s));
    let first = hits.next()?.0;
    if hits.next().is_some() {
        return None;
    }
    Some(first)
}

impl TensorSpec {
    pub fn is_static(&self) -> bool {
        self.shape.iter().all(|&d| d > 0)
    }

    pub fn elements(&self) -> i64 {
        self.shape.iter().fold(1i64, |a, &b| a * b.max(1))
    }
}

#[derive(Debug, Clone)]
pub struct HostTensor {
    pub name: String,
    pub shape: Vec<i64>,
    pub floats: Option<Vec<f32>>,
    pub longs: Option<Vec<i64>>,
}

impl HostTensor {
    pub fn f(name: impl Into<String>, data: Vec<f32>, shape: &[i64]) -> Self {
        Self {
            name: name.into(),
            shape: shape.to_vec(),
            floats: Some(data),
            longs: None,
        }
    }

    pub fn l(name: impl Into<String>, data: Vec<i64>, shape: &[i64]) -> Self {
        Self {
            name: name.into(),
            shape: shape.to_vec(),
            floats: None,
            longs: Some(data),
        }
    }
}

impl zeroize::Zeroize for HostTensor {
    fn zeroize(&mut self) {
        if let Some(ref mut f) = self.floats {
            f.zeroize();
        }
        if let Some(ref mut l) = self.longs {
            l.zeroize();
        }
    }
}

// PRIVACY: HostTensor buffers hold user screen pixels, token IDs, and embeddings;
//  zeroize on drop so sensitive screen-derived data does not linger in freed heap memory.
impl Drop for HostTensor {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.zeroize();
    }
}

pub trait IInferenceSession: Send + Sync {
    fn device(&self) -> &DeviceInfo;
    fn inputs(&self) -> &[TensorSpec];
    fn outputs(&self) -> &[TensorSpec];

    fn run(&self, inputs: &[HostTensor]) -> Result<HashMap<String, HostTensor>, WorkerError>;

    fn run_with(&self, inputs: &[HostTensor], read: OutputReader<'_>) -> Result<(), WorkerError> {
        let out = self.run(inputs)?;
        let floats = out.values().next().and_then(|t| Some((t.shape.as_slice(), t.floats.as_deref()?)));
        let (shape, floats) = floats.ok_or_else(|| WorkerError::DeviceFailed("output missing".into()))?;
        read(shape, floats)
    }
}

pub type OutputReader<'a> = &'a mut dyn FnMut(&[i64], &[f32]) -> Result<(), WorkerError>;

pub trait IInferenceBackend: Send + Sync {
    fn name(&self) -> &str;
    fn version(&self) -> &str;
    fn npu_driver_version(&self) -> &str;
    fn gpu_driver_version(&self) -> &str {
        ""
    }
    fn devices(&self) -> &[DeviceInfo];
    fn is_onnx_backend(&self) -> bool {
        false
    }
    fn is_openvino_backend(&self) -> bool {
        false
    }

    fn load(
        &self,
        model_path: &Path,
        device: &DeviceInfo,
        cache_dir: Option<&Path>,
        static_shapes: Option<&HashMap<String, Vec<i64>>>,
    ) -> Result<Box<dyn IInferenceSession>, WorkerError>;
}

pub fn find_native_dll(file_name: &str) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let exe_dir = exe.parent()?;
    let local = exe_dir.join(file_name);
    if local.is_file() {
        return Some(local);
    }
    // PRIVACY: release builds only load native DLLs from the verified executable directory.
    #[cfg(any(debug_assertions, feature = "dev-native-search"))]
    if !exe
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case("BetterRecall.Worker.exe"))
    {
        return find_dev_native_dll(file_name, exe_dir);
    }
    None
}

#[cfg(any(debug_assertions, feature = "dev-native-search"))]
fn find_dev_native_dll(file_name: &str, exe_dir: &Path) -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("BR_NATIVE_DIR") {
        let p = PathBuf::from(dir).join(file_name);
        if p.is_file() {
            return Some(p);
        }
    }

    for anchor in [Some(PathBuf::from(env!("CARGO_MANIFEST_DIR"))), Some(exe_dir.to_path_buf())]
        .into_iter()
        .flatten()
    {
        let mut cur: Option<&Path> = Some(anchor.as_path());
        while let Some(d) = cur {
            let bin_dir = d.join("artifacts").join("bin").join("BetterRecall.Worker");
            if bin_dir.is_dir()
                && let Ok(entries) = std::fs::read_dir(&bin_dir)
            {
                for entry in entries.flatten() {
                    let cand = entry.path().join(file_name);
                    if cand.is_file() {
                        return Some(cand);
                    }
                }
            }
            cur = d.parent();
        }
    }

    for anchor in [
        Some(PathBuf::from(env!("CARGO_MANIFEST_DIR"))),
        Some(exe_dir.to_path_buf()),
    ]
    .into_iter()
    .flatten()
    {
        let mut cur: Option<&Path> = Some(anchor.as_path());
        while let Some(d) = cur {
            let cand = d
                .join("artifacts")
                .join("native")
                .join("openvino-genai")
                .join(file_name);
            if cand.is_file() {
                return Some(cand);
            }
            cur = d.parent();
        }
    }
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        let pkgs = PathBuf::from(profile).join(".nuget").join("packages");
        if file_name.eq_ignore_ascii_case("onnxruntime.dll") {
            let cand = pkgs
                .join("microsoft.ml.onnxruntime.directml")
                .join("1.24.4")
                .join("runtimes")
                .join("win-x64")
                .join("native")
                .join(file_name);
            if cand.is_file() {
                return Some(cand);
            }
        } else if file_name.eq_ignore_ascii_case("openvino_c.dll") {
            let ov_pkg = pkgs.join("openvino.runtime.win");
            if let Ok(entries) = std::fs::read_dir(&ov_pkg) {
                let mut dirs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
                dirs.sort();
                for ver in dirs.into_iter().rev() {
                    let cand = ver
                        .join("runtimes")
                        .join("win-x64")
                        .join("native")
                        .join(file_name);
                    if cand.is_file() {
                        return Some(cand);
                    }
                }
            }
        }
    }
    None
}

pub fn load_native_library(path: &Path) -> Result<libloading::Library, libloading::Error> {
    #[cfg(any(debug_assertions, feature = "dev-native-search"))]
    if let Ok(exe) = std::env::current_exe()
        && let (Some(exe_dir), Some(dll_dir)) = (exe.parent(), path.parent())
        && exe_dir != dll_dir
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::System::LibraryLoader::SetDllDirectoryW;
        use windows::core::PCWSTR;
        let wide: Vec<u16> = dll_dir.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: wide is a NUL-terminated UTF-16 buffer valid for the duration of the call;
        //  SetDllDirectoryW copies the path internally (debug-only dev helper).
        unsafe {
            let _ = SetDllDirectoryW(PCWSTR(wide.as_ptr()));
        }
    }
    let flags = LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR.0 | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS.0;
    // SAFETY: path points to a trusted bundled native DLL; LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR
    //  and DEFAULT_DIRS restrict dependency resolution to the DLL directory and system dirs.
    let win_lib = unsafe { WinLibrary::load_with_flags(path, flags) }?;
    Ok(win_lib.into())
}
