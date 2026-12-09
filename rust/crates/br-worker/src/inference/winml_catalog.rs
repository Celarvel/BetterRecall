// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! AMD execution providers from the Windows ML catalog (0.5.0, Experimental).

use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use crate::hosting::Log;
use crate::inference::{find_native_dll, load_native_library};

pub const CATALOG_DLL: &str = "Microsoft.Windows.AI.MachineLearning.dll";
pub const AMD_PROVIDERS: [&str; 2] = ["VitisAIExecutionProvider", "AMDGPUExecutionProvider"];
pub const MIN_BUILD: u32 = 26100;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReadyState {
    Ready,
    NotReady,
    NotPresent,
    Unknown,
}

impl ReadyState {
    pub fn from_raw(v: i32) -> Self {
        match v {
            0 => Self::Ready,
            1 => Self::NotReady,
            2 => Self::NotPresent,
            _ => Self::Unknown,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::NotReady => "not ready",
            Self::NotPresent => "not present",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogProvider {
    pub name: String,
    pub version: String,
    pub package_family_name: String,
    pub library_path: String,
    pub ready: ReadyState,
}

pub fn is_amd(name: &str) -> bool {
    AMD_PROVIDERS.contains(&name)
}

pub fn build_supported(build: u32) -> bool {
    build >= MIN_BUILD
}

pub fn amd_only(all: Vec<CatalogProvider>) -> Vec<CatalogProvider> {
    all.into_iter().filter(|p| is_amd(&p.name)).collect()
}

pub fn needs_ensure_ready(p: &CatalogProvider) -> bool {
    matches!(p.ready, ReadyState::NotReady | ReadyState::NotPresent)
}

#[repr(C)]
struct RawInfo {
    name: *const c_char,
    version: *const c_char,
    package_family_name: *const c_char,
    library_path: *const c_char,
    package_root_path: *const c_char,
    ready_state: i32,
    certification: i32,
}

type Hresult = i32;
type EnumCallback = unsafe extern "system" fn(*mut c_void, *const RawInfo, *mut c_void) -> i32;
type CreateFn = unsafe extern "system" fn(*mut *mut c_void) -> Hresult;
type ReleaseFn = unsafe extern "system" fn(*mut c_void);
type EnumFn = unsafe extern "system" fn(*mut c_void, EnumCallback, *mut c_void) -> Hresult;
type FindFn = unsafe extern "system" fn(
    *mut c_void,
    *const c_char,
    *const c_char,
    *mut *mut c_void,
) -> Hresult;
type EnsureReadyFn = unsafe extern "system" fn(*mut c_void) -> Hresult;

fn text(p: *const c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
    }
}

unsafe extern "system" fn collect(_ep: *mut c_void, info: *const RawInfo, ctx: *mut c_void) -> i32 {
    if info.is_null() || ctx.is_null() {
        return 1;
    }
    let out = unsafe { &mut *(ctx as *mut Vec<CatalogProvider>) };
    let i = unsafe { &*info };
    out.push(CatalogProvider {
        name: text(i.name),
        version: text(i.version),
        package_family_name: text(i.package_family_name),
        library_path: text(i.library_path),
        ready: ReadyState::from_raw(i.ready_state),
    });
    1
}

fn library() -> Result<&'static libloading::Library, String> {
    static LIB: OnceLock<Result<libloading::Library, String>> = OnceLock::new();
    LIB.get_or_init(|| {
        let path =
            find_native_dll(CATALOG_DLL).ok_or_else(|| format!("{CATALOG_DLL} not found"))?;
        load_native_library(&path).map_err(|e| format!("{CATALOG_DLL} did not load: {e}"))
    })
    .as_ref()
    .map_err(Clone::clone)
}

struct Catalog {
    handle: *mut c_void,
    release: ReleaseFn,
}

impl Catalog {
    fn open(lib: &libloading::Library) -> Result<Self, String> {
        let create: libloading::Symbol<'_, CreateFn> =
            unsafe { lib.get(b"WinMLEpCatalogCreate") }.map_err(|e| e.to_string())?;
        let release: libloading::Symbol<'_, ReleaseFn> =
            unsafe { lib.get(b"WinMLEpCatalogRelease") }.map_err(|e| e.to_string())?;
        let mut handle: *mut c_void = std::ptr::null_mut();
        let hr = unsafe { create(&mut handle) };
        if hr < 0 || handle.is_null() {
            return Err(format!("WinMLEpCatalogCreate 0x{:08X}", hr as u32));
        }
        Ok(Self {
            handle,
            release: *release,
        })
    }
}

impl Drop for Catalog {
    fn drop(&mut self) {
        unsafe { (self.release)(self.handle) };
    }
}

pub fn windows_build() -> u32 {
    use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
    type RtlGetVersion = unsafe extern "system" fn(*mut OSVERSIONINFOW) -> i32;
    let Ok(ntdll) = (unsafe { libloading::Library::new("ntdll.dll") }) else {
        return 0;
    };
    let Ok(get) = (unsafe { ntdll.get::<RtlGetVersion>(b"RtlGetVersion") }) else {
        return 0;
    };
    let mut info = OSVERSIONINFOW {
        dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    if unsafe { get(&mut info) } < 0 {
        return 0;
    }
    info.dwBuildNumber
}

pub fn enumerate() -> Result<Vec<CatalogProvider>, String> {
    let build = windows_build();
    if !build_supported(build) {
        return Err(format!("Windows build {build} is older than {MIN_BUILD}"));
    }
    let lib = library()?;
    let catalog = Catalog::open(lib)?;
    let enum_fn: libloading::Symbol<'_, EnumFn> =
        unsafe { lib.get(b"WinMLEpCatalogEnumProviders") }.map_err(|e| e.to_string())?;
    let mut out: Vec<CatalogProvider> = Vec::new();
    let hr = unsafe { enum_fn(catalog.handle, collect, &mut out as *mut _ as *mut c_void) };
    if hr < 0 {
        return Err(format!("WinMLEpCatalogEnumProviders 0x{:08X}", hr as u32));
    }
    Ok(out)
}

pub fn amd_providers() -> &'static [CatalogProvider] {
    static AMD: OnceLock<Vec<CatalogProvider>> = OnceLock::new();
    AMD.get_or_init(|| match enumerate() {
        Ok(all) => {
            let found = amd_only(all);
            if found.is_empty() {
                Log::info("amd: Windows ML lists no AMD execution provider on this PC");
            }
            for p in &found {
                Log::info(&format!(
                    "amd: {} {} ({}) at {}",
                    p.name,
                    p.version,
                    p.ready.as_str(),
                    p.library_path
                ));
            }
            found
        }
        Err(why) => {
            Log::info(&format!("amd: unavailable ({why})"));
            Vec::new()
        }
    })
}

fn ensure_ready(name: &str, package_family_name: &str) -> Result<(), String> {
    let lib = library()?;
    let catalog = Catalog::open(lib)?;
    let find: libloading::Symbol<'_, FindFn> =
        unsafe { lib.get(b"WinMLEpCatalogFindProvider") }.map_err(|e| e.to_string())?;
    let ensure: libloading::Symbol<'_, EnsureReadyFn> =
        unsafe { lib.get(b"WinMLEpEnsureReady") }.map_err(|e| e.to_string())?;
    let c_name = CString::new(name).map_err(|e| e.to_string())?;
    let c_pfn = CString::new(package_family_name).map_err(|e| e.to_string())?;
    let pfn_ptr = if package_family_name.is_empty() {
        std::ptr::null()
    } else {
        c_pfn.as_ptr()
    };
    let mut ep: *mut c_void = std::ptr::null_mut();
    let hr = unsafe { find(catalog.handle, c_name.as_ptr(), pfn_ptr, &mut ep) };
    if hr < 0 || ep.is_null() {
        return Err(format!("WinMLEpCatalogFindProvider 0x{:08X}", hr as u32));
    }
    let hr = unsafe { ensure(ep) };
    if hr < 0 {
        return Err(format!("WinMLEpEnsureReady 0x{:08X}", hr as u32));
    }
    Ok(())
}

pub fn ensure_ready_in_background(providers: &[CatalogProvider]) {
    static STARTED: AtomicBool = AtomicBool::new(false);
    let todo: Vec<(String, String)> = providers
        .iter()
        .filter(|p| needs_ensure_ready(p))
        .map(|p| (p.name.clone(), p.package_family_name.clone()))
        .collect();
    if todo.is_empty() || STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("amd-ep-ready".to_string())
        .spawn(move || {
            for (name, pfn) in todo {
                match ensure_ready(&name, &pfn) {
                    Ok(()) => Log::info(&format!(
                        "amd: {name} is ready; the next worker start uses it"
                    )),
                    Err(why) => Log::warn(&format!("amd: {name} could not be made ready ({why})")),
                }
            }
        });
    if let Err(e) = spawned {
        Log::warn(&format!("amd: ensure-ready thread did not start: {e}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider(name: &str, ready: ReadyState) -> CatalogProvider {
        CatalogProvider {
            name: name.to_string(),
            version: "1.0".to_string(),
            package_family_name: String::new(),
            library_path: String::new(),
            ready,
        }
    }

    #[test]
    fn only_amd_providers_are_kept() {
        let all = vec![
            provider("OpenVINOExecutionProvider", ReadyState::Ready),
            provider("VitisAIExecutionProvider", ReadyState::NotPresent),
            provider("NvTensorRTRTXExecutionProvider", ReadyState::Ready),
            provider("AMDGPUExecutionProvider", ReadyState::Ready),
            provider("WebGpuExecutionProvider", ReadyState::Ready),
        ];
        let names: Vec<String> = amd_only(all).into_iter().map(|p| p.name).collect();
        assert_eq!(
            vec!["VitisAIExecutionProvider", "AMDGPUExecutionProvider"],
            names
        );
    }

    #[test]
    fn ready_states_map_and_only_missing_ones_get_ensure_ready() {
        assert_eq!(ReadyState::Ready, ReadyState::from_raw(0));
        assert_eq!(ReadyState::NotReady, ReadyState::from_raw(1));
        assert_eq!(ReadyState::NotPresent, ReadyState::from_raw(2));
        assert_eq!(ReadyState::Unknown, ReadyState::from_raw(7));
        assert!(!needs_ensure_ready(&provider(
            "VitisAIExecutionProvider",
            ReadyState::Ready
        )));
        assert!(needs_ensure_ready(&provider(
            "VitisAIExecutionProvider",
            ReadyState::NotReady
        )));
        assert!(needs_ensure_ready(&provider(
            "AMDGPUExecutionProvider",
            ReadyState::NotPresent
        )));
        assert!(!needs_ensure_ready(&provider(
            "AMDGPUExecutionProvider",
            ReadyState::Unknown
        )));
    }

    #[test]
    fn windows_24h2_is_the_minimum() {
        assert!(!build_supported(22631));
        assert!(build_supported(26100));
        assert!(build_supported(26200));
        assert!(windows_build() > 0);
    }
}
