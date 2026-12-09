// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Peer process token/image inspection and clock-step-aware PID reuse protection (`ProcessInfo.cs`).

use std::ffi::{OsString, c_void};
use std::os::windows::ffi::OsStringExt;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use br_contracts::{InstallLayout, PipeNames};
use chrono::{DateTime, Duration, Utc};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, HLOCAL, HMODULE, LocalFree};
use windows::Win32::System::ProcessStatus::{K32EnumProcessModules, K32GetMappedFileNameW};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TOKEN_MANDATORY_LABEL,
    TOKEN_QUERY, TOKEN_USER, TokenIntegrityLevel, TokenIsAppContainer, TokenUser,
};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32,
    PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ,
    QueryFullProcessImageNameW,
};
use windows::core::PWSTR;

use crate::log::Log;
use crate::win32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerInfo {
    pub pid: i32,
    pub session: u32,
    pub sid: Option<String>,
    pub integrity_rid: i32,
    pub app_container: bool,
    pub image: Option<String>,
    pub created_utc: Option<DateTime<Utc>>,
}

struct OwnedHandle(HANDLE);
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: OwnedHandle exclusively owns self.0 and closes it once on drop.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

pub struct ProcessInfo;

impl ProcessInfo {
    pub const STEP_TOLERANCE_SECS: i64 = 10;

    pub fn current_session() -> u32 {
        static OWN_SESSION: OnceLock<u32> = OnceLock::new();
        *OWN_SESSION.get_or_init(|| {
            win32::process_id_to_session_id(win32::current_process_id()).unwrap_or(u32::MAX)
        })
    }

    pub fn current_sid() -> &'static str {
        static OWN_SID: OnceLock<String> = OnceLock::new();
        OWN_SID
            .get_or_init(|| PipeNames::user_sid().expect("current process user SID"))
            .as_str()
    }

    pub fn current_pid() -> i32 {
        win32::current_process_id() as i32
    }

    pub fn current_image() -> Option<String> {
        std::env::current_exe()
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
    }

    pub fn session_of(pid: i32) -> u32 {
        if pid < 0 {
            return u32::MAX;
        }
        win32::process_id_to_session_id(pid as u32).unwrap_or(u32::MAX)
    }

    pub fn image_still_at_path(pid: i32, path: &str) -> Option<bool> {
        if pid <= 0 {
            return None;
        }
        // SAFETY: OpenProcess returns a handle immediately wrapped in OwnedHandle.
        let h = unsafe {
            OpenProcess(
                PROCESS_QUERY_INFORMATION | PROCESS_VM_READ,
                false,
                pid as u32,
            )
        }
        .ok()?;
        let _guard = OwnedHandle(h);
        let mut module = HMODULE::default();
        let mut needed = 0u32;
        // SAFETY: h is an open process handle and module/needed are valid stack out-pointers sized to one HMODULE.
        let ok = unsafe {
            K32EnumProcessModules(
                h,
                &mut module,
                std::mem::size_of::<HMODULE>() as u32,
                &mut needed,
            )
        };
        if !ok.as_bool() || module.is_invalid() {
            return None;
        }
        let mut buf = vec![0u16; 32_768];
        // SAFETY: h is open, module is a valid module handle from K32EnumProcessModules, and buf is a valid writable u16 slice.
        let n = unsafe { K32GetMappedFileNameW(h, module.0 as *const c_void, &mut buf) } as usize;
        if n == 0 {
            return None;
        }
        let mut mapped: Vec<u16> = r"\\?\GLOBALROOT".encode_utf16().collect();
        mapped.extend_from_slice(&buf[..n]);
        let running = file_identity(&OsString::from_wide(&mapped))?;
        let at_path = file_identity(std::ffi::OsStr::new(path))?;
        Some(running == at_path)
    }

    pub fn image_path_by_pid(pid: i32) -> Option<String> {
        if pid < 0 {
            return None;
        }
        // SAFETY: OpenProcess returns a limited-query handle immediately wrapped in OwnedHandle.
        let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid as u32) }.ok()?;
        let _guard = OwnedHandle(h);
        image_path_handle(h)
    }

    fn system_started() -> Option<DateTime<Utc>> {
        static SYS_STARTED: OnceLock<Option<DateTime<Utc>>> = OnceLock::new();
        *SYS_STARTED.get_or_init(|| {
            // SAFETY: OpenProcess on System PID 4 returns a handle immediately wrapped in OwnedHandle if permitted.
            let pid4 = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, 4) }
                .ok()
                .and_then(|h| {
                    let _guard = OwnedHandle(h);
                    created_utc_handle(h)
                });
            if pid4.is_none() {
                Log::info("boot time not readable (standard user): clock-step checks count from now");
            }
            Some(Self::boot_anchor(pid4, Utc::now(), win32::tick_count64()))
        })
    }

    pub fn boot_anchor(
        pid4_started: Option<DateTime<Utc>>,
        wall_now_utc: DateTime<Utc>,
        ms_since_boot: i64,
    ) -> DateTime<Utc> {
        pid4_started.unwrap_or_else(|| wall_now_utc - Duration::milliseconds(ms_since_boot))
    }

    fn global_step_clock() -> &'static StepClock {
        static STEPS: OnceLock<StepClock> = OnceLock::new();
        STEPS.get_or_init(|| {
            StepClock::new(Some(Box::new(|step| {
                let secs = step.num_milliseconds() as f64 / 1000.0;
                Log::info(&format!(
                    "clock stepped back about {secs:.0} s: pid-reuse checks accept process start times up to that far ahead until the clock catches up"
                ));
            })))
        })
    }

    pub fn start_bound(wall_now_utc: DateTime<Utc>) -> DateTime<Utc> {
        Self::global_step_clock().bound(wall_now_utc, win32::tick_count64(), Self::system_started())
    }

    pub fn start_bound_fresh(
        wall_now_utc: DateTime<Utc>,
        ms_since_boot: i64,
        system_started_utc: Option<DateTime<Utc>>,
    ) -> DateTime<Utc> {
        StepClock::new(None).bound(wall_now_utc, ms_since_boot, system_started_utc)
    }

    pub fn image_path_if_started_before(pid: i32, not_after_utc: DateTime<Utc>) -> Option<String> {
        if pid < 0 {
            return None;
        }
        // SAFETY: OpenProcess returns a limited-query handle immediately wrapped in OwnedHandle.
        let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid as u32) }.ok()?;
        let _guard = OwnedHandle(h);
        let created = created_utc_handle(h)?;
        if created > not_after_utc {
            return None;
        }
        image_path_handle(h)
    }

    pub fn image_path_while(pid: i32, still_connected: impl Fn() -> bool) -> Option<String> {
        if pid <= 0 {
            return None;
        }
        // SAFETY: OpenProcess returns a limited-query handle immediately wrapped in OwnedHandle.
        let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid as u32) }.ok()?;
        let _guard = OwnedHandle(h);
        if !still_connected() {
            return None;
        }
        image_path_handle(h)
    }

    pub fn read(pid: i32, session: u32) -> PeerInfo {
        if pid < 0 {
            return PeerInfo {
                pid,
                session,
                sid: None,
                integrity_rid: -1,
                app_container: true,
                image: None,
                created_utc: None,
            };
        }
        // SAFETY: OpenProcess returns a limited-query handle immediately wrapped in OwnedHandle.
        let Ok(h) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid as u32) })
        else {
            return PeerInfo {
                pid,
                session,
                sid: None,
                integrity_rid: -1,
                app_container: true,
                image: None,
                created_utc: None,
            };
        };
        let _proc_guard = OwnedHandle(h);
        let image = image_path_handle(h);
        // PRIVACY: if a peer's executable was moved or replaced after startup, drop its image path so peer trust fails closed.
        let image = match image {
            Some(path) if ProcessInfo::image_still_at_path(pid, &path) == Some(false) => {
                Log::warn(&format!(
                    "pipe client {pid}: its program was moved away from {path} after it started"
                ));
                None
            }
            other => other,
        };
        let created_utc = created_utc_handle(h);

        let mut sid: Option<String> = None;
        let mut rid: i32 = -1;
        let mut app_container = true;

        let mut token = HANDLE::default();
        // SAFETY: h is an open process handle and token is immediately wrapped in OwnedHandle on success.
        if unsafe { OpenProcessToken(h, TOKEN_QUERY, &mut token) }.is_ok() {
            let _tok_guard = OwnedHandle(token);
            let mut buf = vec![0u8; 1024];
            let mut ret = 0u32;

            // SAFETY: token is open with TOKEN_QUERY and buf is a 1024-byte writable output buffer.
            if unsafe {
                GetTokenInformation(
                    token,
                    TokenUser,
                    Some(buf.as_mut_ptr().cast::<c_void>()),
                    buf.len() as u32,
                    &mut ret,
                )
            }
            .is_ok()
            {
                // SAFETY: GetTokenInformation succeeded and initialized TOKEN_USER at the start of buf (1024-byte heap allocation is pointer-aligned on Windows).
                let user = unsafe { &*(buf.as_ptr().cast::<TOKEN_USER>()) };
                let mut pwstr = PWSTR::null();
                // SAFETY: user.User.Sid points into buf while buf is alive; pwstr receives a LocalAlloc string freed below.
                if unsafe { ConvertSidToStringSidW(user.User.Sid, &mut pwstr) }.is_ok()
                    && !pwstr.0.is_null()
                {
                    // SAFETY: pwstr is a non-null LocalAlloc NUL-terminated UTF-16 string freed once via LocalFree here.
                    unsafe {
                        let mut len = 0usize;
                        while *pwstr.0.add(len) != 0 {
                            len += 1;
                        }
                        let slice = std::slice::from_raw_parts(pwstr.0, len);
                        sid = Some(OsString::from_wide(slice).to_string_lossy().into_owned());
                        let _ = LocalFree(Some(HLOCAL(pwstr.0.cast::<c_void>())));
                    }
                }
            }

            // SAFETY: token is open with TOKEN_QUERY and buf is a 1024-byte writable output buffer.
            if unsafe {
                GetTokenInformation(
                    token,
                    TokenIntegrityLevel,
                    Some(buf.as_mut_ptr().cast::<c_void>()),
                    buf.len() as u32,
                    &mut ret,
                )
            }
            .is_ok()
            {
                // SAFETY: GetTokenInformation succeeded and initialized TOKEN_MANDATORY_LABEL at the start of buf (1024-byte heap allocation is pointer-aligned on Windows).
                let label = unsafe { &*(buf.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()) };
                let psid = label.Label.Sid;
                if !psid.0.is_null() {
                    // SAFETY: psid is a valid SID stored inside buf; sub-authority count and last index are bounds-checked before dereferencing.
                    unsafe {
                        let count_ptr = GetSidSubAuthorityCount(psid);
                        if !count_ptr.is_null() && *count_ptr > 0 {
                            let sub_ptr = GetSidSubAuthority(psid, (*count_ptr - 1) as u32);
                            if !sub_ptr.is_null() {
                                rid = *sub_ptr as i32;
                            }
                        }
                    }
                }
            }

            let mut is_ac: u32 = 1;
            // SAFETY: token is open with TOKEN_QUERY and is_ac is a valid stack u32 matching TokenIsAppContainer size.
            if unsafe {
                GetTokenInformation(
                    token,
                    TokenIsAppContainer,
                    Some((&raw mut is_ac).cast::<c_void>()),
                    std::mem::size_of::<u32>() as u32,
                    &mut ret,
                )
            }
            .is_ok()
            {
                app_container = is_ac != 0;
            }
        }

        PeerInfo {
            pid,
            session,
            sid,
            integrity_rid: rid,
            app_container,
            image,
            created_utc,
        }
    }

    pub fn normalize(path: &str) -> String {
        InstallLayout::real_path(Path::new(path))
            .to_string_lossy()
            .trim_end_matches('\\')
            .to_string()
    }

    pub fn same_path(a: Option<&str>, b: Option<&str>) -> bool {
        let (Some(a), Some(b)) = (a, b) else {
            return false;
        };
        Self::normalize(a).eq_ignore_ascii_case(&Self::normalize(b))
    }
}

fn file_identity(path: &std::ffi::OsStr) -> Option<(u64, [u8; 16])> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_INFO, FILE_READ_ATTRIBUTES,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FileIdInfo,
        GetFileInformationByHandleEx, OPEN_EXISTING,
    };
    let wide: Vec<u16> = path.encode_wide().chain(std::iter::once(0)).collect();
    // SAFETY: wide is NUL-terminated UTF-16; returned handle is immediately wrapped in OwnedHandle.
    let file = unsafe {
        CreateFileW(
            windows::core::PCWSTR(wide.as_ptr()),
            FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
    }
    .ok()?;
    let _guard = OwnedHandle(file);
    let mut info = FILE_ID_INFO::default();
    // SAFETY: file is open and info is a valid stack FILE_ID_INFO sized to match FileIdInfo.
    unsafe {
        GetFileInformationByHandleEx(
            file,
            FileIdInfo,
            std::ptr::from_mut(&mut info).cast::<c_void>(),
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
    }
    .ok()?;
    Some((info.VolumeSerialNumber, info.FileId.Identifier))
}

fn image_path_handle(h: HANDLE) -> Option<String> {
    let mut buf = vec![0u16; 32_768];
    let mut size = buf.len() as u32;
    // SAFETY: h is an open process handle and buf/size describe a valid writable UTF-16 buffer.
    unsafe {
        QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut size)
    }
    .ok()?;
    Some(
        OsString::from_wide(&buf[..size as usize])
            .to_string_lossy()
            .into_owned(),
    )
}

fn created_utc_handle(h: HANDLE) -> Option<DateTime<Utc>> {
    let mut created = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: h is an open process handle and all four FILETIME pointers reference valid stack variables.
    unsafe { GetProcessTimes(h, &mut created, &mut exit, &mut kernel, &mut user) }.ok()?;
    let ticks = ((created.dwHighDateTime as u64) << 32) | (created.dwLowDateTime as u64);
    if ticks == 0 {
        return None;
    }
    filetime_to_utc(ticks)
}

fn filetime_to_utc(ticks: u64) -> Option<DateTime<Utc>> {
    const EPOCH_DIFF_SECS: i64 = 11_644_473_600;
    let total_secs = (ticks / 10_000_000) as i64 - EPOCH_DIFF_SECS;
    let nanos = ((ticks % 10_000_000) * 100) as u32;
    DateTime::<Utc>::from_timestamp(total_secs, nanos)
}

struct StepClockState {
    gap: Duration,
    until: Option<DateTime<Utc>>,
}

pub struct StepClock {
    gate: Mutex<StepClockState>,
    on_step: Option<Box<dyn Fn(Duration) + Send + Sync>>,
}

impl StepClock {
    pub fn new(on_step: Option<Box<dyn Fn(Duration) + Send + Sync>>) -> Self {
        Self {
            gate: Mutex::new(StepClockState {
                gap: Duration::zero(),
                until: None,
            }),
            on_step,
        }
    }

    pub fn bound(
        &self,
        wall_now_utc: DateTime<Utc>,
        ms_since_boot: i64,
        system_started_utc: Option<DateTime<Utc>>,
    ) -> DateTime<Utc> {
        let Some(boot) = system_started_utc else {
            return wall_now_utc;
        };
        let gap = (boot + Duration::milliseconds(ms_since_boot)).signed_duration_since(wall_now_utc);
        let tolerance = Duration::seconds(ProcessInfo::STEP_TOLERANCE_SECS);
        let mut step: Option<Duration> = None;
        let bound = {
            let mut st = self.gate.lock().unwrap_or_else(|e| e.into_inner());
            if gap > st.gap + tolerance {
                let s = gap - st.gap;
                step = Some(s);
                let next = wall_now_utc + s;
                st.until = Some(match st.until {
                    Some(u) if u > next => u,
                    _ => next,
                });
                st.gap = gap;
            } else if gap < st.gap {
                st.gap = gap;
            }
            match st.until {
                Some(until) if wall_now_utc < until => until,
                _ => wall_now_utc,
            }
        };
        // LOCK: release StepClock gate before invoking the logging callback.
        if let (Some(s), Some(cb)) = (step, &self.on_step) {
            cb(s);
        }
        bound
    }
}
