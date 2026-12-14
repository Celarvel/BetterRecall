// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! AMD execution providers from the Windows ML catalog (0.5.0, Experimental).

use std::ffi::{CStr, CString, c_char, c_void};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use br_contracts::AmdEpStatus;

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

pub fn status_after_enumerate(result: &Result<Vec<CatalogProvider>, String>, build: u32) -> AmdEpStatus {
    use br_contracts::{AMD_EP_DOWNLOADING, AMD_EP_READY, AMD_EP_UNAVAILABLE, AMD_EP_UNSUPPORTED};
    match result {
        Err(_) if !build_supported(build) => AmdEpStatus::new(AMD_EP_UNSUPPORTED, None),
        Err(why) => AmdEpStatus::new(AMD_EP_UNAVAILABLE, Some(why.clone())),
        Ok(found) if found.is_empty() => AmdEpStatus::new(AMD_EP_UNAVAILABLE, None),
        Ok(found) if found.iter().any(needs_ensure_ready) => AmdEpStatus::new(AMD_EP_DOWNLOADING, None),
        Ok(_) => AmdEpStatus::new(AMD_EP_READY, None),
    }
}

pub fn status_after_ensure(failures: &[String]) -> AmdEpStatus {
    match failures.first() {
        None => AmdEpStatus::new(br_contracts::AMD_EP_DOWNLOADED, None),
        Some(why) => AmdEpStatus::new(br_contracts::AMD_EP_FAILED, Some(why.clone())),
    }
}

struct StatusSink {
    path: Option<PathBuf>,
    last: Option<AmdEpStatus>,
}

fn status_sink() -> &'static Mutex<StatusSink> {
    static SINK: OnceLock<Mutex<StatusSink>> = OnceLock::new();
    SINK.get_or_init(|| Mutex::new(StatusSink { path: None, last: None }))
}

fn write_status(path: &std::path::Path, st: &AmdEpStatus) {
    let write = || -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = PathBuf::from(format!("{}.tmp", path.display()));
        std::fs::write(&tmp, serde_json::to_vec(st).map_err(std::io::Error::other)?)?;
        std::fs::rename(&tmp, path)
    };
    if let Err(e) = write() {
        Log::warn(&format!("amd-ep-status.json write failed: {}", e.kind()));
    }
}

pub fn set_status_path(path: PathBuf) {
    let mut sink = status_sink().lock().unwrap_or_else(|e| e.into_inner());
    match sink.last.clone() {
        Some(st) => write_status(&path, &st),
        None => {
            let _ = std::fs::remove_file(&path);
        }
    }
    sink.path = Some(path);
}

pub fn publish_status(st: AmdEpStatus) {
    let mut sink = status_sink().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(ref path) = sink.path {
        write_status(path, &st);
    }
    sink.last = Some(st);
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
        // SAFETY: caller passes a non-null NUL-terminated C string from WinML RawInfo valid during the enum callback.
        unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
    }
}

unsafe extern "system" fn collect(_ep: *mut c_void, info: *const RawInfo, ctx: *mut c_void) -> i32 {
    if info.is_null() || ctx.is_null() {
        return 1;
    }
    // SAFETY: enumerate passes a valid &mut Vec<CatalogProvider> as ctx and WinML invokes collect synchronously on the same thread.
    let out = unsafe { &mut *(ctx as *mut Vec<CatalogProvider>) };
    // SAFETY: info is non-null and points to a valid RawInfo struct provided by WinMLEpCatalogEnumProviders.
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
        // SAFETY: WinMLEpCatalogCreate is an exported stdcall function in the verified Windows ML DLL matching CreateFn.
        let create: libloading::Symbol<'_, CreateFn> =
            unsafe { lib.get(b"WinMLEpCatalogCreate") }.map_err(|e| e.to_string())?;
        // SAFETY: WinMLEpCatalogRelease is an exported stdcall function in the static Windows ML DLL matching ReleaseFn.
        let release: libloading::Symbol<'_, ReleaseFn> =
            unsafe { lib.get(b"WinMLEpCatalogRelease") }.map_err(|e| e.to_string())?;
        let mut handle: *mut c_void = std::ptr::null_mut();
        // SAFETY: handle is a valid stack out-pointer and any non-null handle is freed by Catalog::drop.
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
        // SAFETY: Catalog exclusively owns self.handle and self.release lives in the static LIB OnceLock.
        unsafe { (self.release)(self.handle) };
    }
}

pub fn windows_build() -> u32 {
    use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
    type RtlGetVersion = unsafe extern "system" fn(*mut OSVERSIONINFOW) -> i32;
    // SAFETY: ntdll.dll is always loaded in every Windows process.
    let Ok(ntdll) = (unsafe { libloading::Library::new("ntdll.dll") }) else {
        return 0;
    };
    // SAFETY: RtlGetVersion is a standard ntdll.dll export matching the RtlGetVersion signature.
    let Ok(get) = (unsafe { ntdll.get::<RtlGetVersion>(b"RtlGetVersion") }) else {
        return 0;
    };
    let mut info = OSVERSIONINFOW {
        dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    // SAFETY: info is a valid stack OSVERSIONINFOW with dwOSVersionInfoSize initialized to its exact size.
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
    // SAFETY: WinMLEpCatalogEnumProviders is exported by the Windows ML DLL with signature EnumFn.
    let enum_fn: libloading::Symbol<'_, EnumFn> =
        unsafe { lib.get(b"WinMLEpCatalogEnumProviders") }.map_err(|e| e.to_string())?;
    let mut out: Vec<CatalogProvider> = Vec::new();
    // SAFETY: catalog.handle is live and out stays pinned on the stack for the synchronous enumeration callback.
    let hr = unsafe { enum_fn(catalog.handle, collect, &mut out as *mut _ as *mut c_void) };
    if hr < 0 {
        return Err(format!("WinMLEpCatalogEnumProviders 0x{:08X}", hr as u32));
    }
    Ok(out)
}

pub fn amd_providers() -> &'static [CatalogProvider] {
    static AMD: OnceLock<Vec<CatalogProvider>> = OnceLock::new();
    AMD.get_or_init(|| {
        let result = enumerate().map(amd_only);
        publish_status(status_after_enumerate(&result, windows_build()));
        result_providers(result)
    })
}

fn result_providers(result: Result<Vec<CatalogProvider>, String>) -> Vec<CatalogProvider> {
    match result {
        Ok(found) => {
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
    }
}

fn ensure_ready(name: &str, package_family_name: &str) -> Result<(), String> {
    let lib = library()?;
    let catalog = Catalog::open(lib)?;
    // SAFETY: WinMLEpCatalogFindProvider is exported by the Windows ML DLL with signature FindFn.
    let find: libloading::Symbol<'_, FindFn> =
        unsafe { lib.get(b"WinMLEpCatalogFindProvider") }.map_err(|e| e.to_string())?;
    // SAFETY: WinMLEpEnsureReady is exported by the Windows ML DLL with signature EnsureReadyFn.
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
    // SAFETY: catalog.handle is live, c_name is NUL-terminated, pfn_ptr is null or NUL-terminated, and ep is a valid out-pointer.
    let hr = unsafe { find(catalog.handle, c_name.as_ptr(), pfn_ptr, &mut ep) };
    if hr < 0 || ep.is_null() {
        return Err(format!("WinMLEpCatalogFindProvider 0x{:08X}", hr as u32));
    }
    // SAFETY: ep is a non-null provider handle returned by WinMLEpCatalogFindProvider while catalog is still alive.
    let hr = unsafe { ensure(ep) };
    if hr < 0 {
        return Err(format!("WinMLEpEnsureReady 0x{:08X}", hr as u32));
    }
    Ok(())
}

// PRIVACY: only invoked when inference.amdExperimental is on, because WinMLEpEnsureReady may fetch provider packages from Windows Store.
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
            let mut failures = Vec::new();
            for (name, pfn) in todo {
                match ensure_ready(&name, &pfn) {
                    Ok(()) => Log::info(&format!(
                        "amd: {name} is ready; the next worker start uses it"
                    )),
                    Err(why) => {
                        Log::warn(&format!("amd: {name} could not be made ready ({why})"));
                        failures.push(why);
                    }
                }
            }
            publish_status(status_after_ensure(&failures));
        });
    if let Err(e) = spawned {
        Log::warn(&format!("amd: ensure-ready thread did not start: {e}"));
        publish_status(status_after_ensure(&[e.to_string()]));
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
        let _why = br_testwhy::why!("documented: WinML catalog keeps only VitisAIExecutionProvider and AMDGPUExecutionProvider for AMD experimental mode (agents.md 3.3)");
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
        let _why = br_testwhy::why!("documented: PRIVACY (winml_catalog.rs) only NotReady and NotPresent WinML providers trigger Store WinMLEpEnsureReady (agents.md 3.3)");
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
    fn status_follows_the_catalog_and_the_download() {
        let _why = br_testwhy::why!("documented: amd-ep-status.json state transitions map catalog and WinMLEpEnsureReady results to documented status values (agents.md 3.3)");
        use br_contracts::{
            AMD_EP_DOWNLOADED, AMD_EP_DOWNLOADING, AMD_EP_FAILED, AMD_EP_READY, AMD_EP_UNAVAILABLE,
            AMD_EP_UNSUPPORTED,
        };
        let old = status_after_enumerate(&Err("Windows build 22631 is older than 26100".to_string()), 22631);
        assert_eq!(AMD_EP_UNSUPPORTED, old.state);
        let missing = status_after_enumerate(&Err("dll missing".to_string()), 26100);
        assert_eq!(AMD_EP_UNAVAILABLE, missing.state);
        assert_eq!(Some("dll missing"), missing.detail.as_deref());
        assert_eq!(AMD_EP_UNAVAILABLE, status_after_enumerate(&Ok(Vec::new()), 26100).state);
        let pending = vec![
            provider("VitisAIExecutionProvider", ReadyState::NotPresent),
            provider("AMDGPUExecutionProvider", ReadyState::Ready),
        ];
        assert_eq!(AMD_EP_DOWNLOADING, status_after_enumerate(&Ok(pending), 26100).state);
        let ready = vec![provider("AMDGPUExecutionProvider", ReadyState::Ready)];
        assert_eq!(AMD_EP_READY, status_after_enumerate(&Ok(ready), 26100).state);
        assert_eq!(AMD_EP_DOWNLOADED, status_after_ensure(&[]).state);
        let failed = status_after_ensure(&["WinMLEpEnsureReady 0x80070005".to_string()]);
        assert_eq!(AMD_EP_FAILED, failed.state);
        assert_eq!(Some("WinMLEpEnsureReady 0x80070005"), failed.detail.as_deref());
    }

    #[test]
    fn windows_24h2_is_the_minimum() {
        let _why = br_testwhy::why!("documented: WinML AMD experimental providers require Windows 11 24H2 build 26100 or newer (agents.md 3.3)");
        assert!(!build_supported(22631));
        assert!(build_supported(26100));
        assert!(build_supported(26200));
        assert!(windows_build() > 0);
    }
}
