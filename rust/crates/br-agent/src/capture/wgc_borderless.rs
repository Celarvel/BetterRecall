// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Windows Graphics Capture screenshot-border consent gate and registry watcher (0.4.6 C3.B1-B2).

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::Foundation::Metadata::ApiInformation;
use windows::Graphics::Capture::{GraphicsCaptureAccess, GraphicsCaptureAccessKind};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_SUCCESS, HANDLE, RPC_E_CHANGED_MODE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_NOTIFY, KEY_READ,
    REG_NOTIFY_CHANGE_LAST_SET, REG_NOTIFY_CHANGE_NAME, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
    RegCloseKey, RegGetValueW, RegNotifyChangeKeyValue, RegOpenKeyExW,
};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects};
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
use windows::core::{HSTRING, PCWSTR};

use crate::native::to_wide_z;
use crate::util::AgentLog;

const CONSENT_SUBKEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\graphicsCaptureWithoutBorder";
const CONSENT_NONPACKAGED_SUBKEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\graphicsCaptureWithoutBorder\NonPackaged";
const POLICY_SUBKEY: &str = r"Software\Policies\Microsoft\Windows\AppPrivacy";
const POLICY_VALUE: &str = "LetAppsAccessGraphicsCaptureWithoutBorder";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Borderless {
    Allowed,
    OffDevice,
    OffUser,
    OffDesktopApps,
    OffPolicy,
    NoApi,
    Unknown,
}

impl Borderless {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allowed => "allowed",
            Self::OffDevice => "off-device",
            Self::OffUser => "off-user",
            Self::OffDesktopApps => "off-desktop",
            Self::OffPolicy => "off-policy",
            Self::NoApi => "no-api",
            Self::Unknown => "unknown",
        }
    }

    pub const fn as_u8(self) -> u8 {
        match self {
            Self::Allowed => 1,
            Self::OffDevice => 2,
            Self::OffUser => 3,
            Self::OffDesktopApps => 4,
            Self::OffPolicy => 5,
            Self::NoApi => 6,
            Self::Unknown => 7,
        }
    }

    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Allowed,
            2 => Self::OffDevice,
            3 => Self::OffUser,
            4 => Self::OffDesktopApps,
            5 => Self::OffPolicy,
            6 => Self::NoApi,
            _ => Self::Unknown,
        }
    }

    pub const fn as_blocked_u8(self) -> u8 {
        match self {
            Self::Allowed | Self::NoApi => 0,
            Self::OffDevice => 1,
            Self::OffUser => 2,
            Self::OffDesktopApps => 3,
            Self::OffPolicy => 4,
            Self::Unknown => 5,
        }
    }

    pub const fn from_blocked_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::OffDevice),
            2 => Some(Self::OffUser),
            3 => Some(Self::OffDesktopApps),
            4 => Some(Self::OffPolicy),
            5 => Some(Self::Unknown),
            _ => None,
        }
    }

    pub const fn warning_code(self) -> Option<&'static str> {
        match self {
            Self::OffDevice => Some("capture-border-off:device"),
            Self::OffUser => Some("capture-border-off:apps"),
            Self::OffDesktopApps => Some("capture-border-off:desktop"),
            Self::Unknown => Some("capture-border-off:unknown"),
            Self::OffPolicy => Some("capture-border-policy"),
            Self::Allowed | Self::NoApi => None,
        }
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct ConsentRegs {
    pub device: Option<bool>,
    pub user: Option<bool>,
    pub desktop: Option<bool>,
    pub policy: Option<u32>,
}

pub const fn regs_block(r: &ConsentRegs) -> Option<Borderless> {
    if matches!(r.policy, Some(2)) {
        return Some(Borderless::OffPolicy);
    }
    if matches!(r.policy, Some(1)) {
        return None;
    }
    if matches!(r.device, Some(false)) {
        return Some(Borderless::OffDevice);
    }
    if matches!(r.user, Some(false)) {
        return Some(Borderless::OffUser);
    }
    if matches!(r.desktop, Some(false)) {
        return Some(Borderless::OffDesktopApps);
    }
    None
}

pub const fn decide(api: bool, r: &ConsentRegs, request: Option<i32>) -> Borderless {
    if !api {
        return Borderless::NoApi;
    }
    if matches!(request, Some(4)) {
        return Borderless::Allowed;
    }
    match regs_block(r) {
        Some(b) => b,
        None => Borderless::Unknown,
    }
}

pub trait BorderlessState: Send + Sync {
    fn state(&self) -> Borderless;
}

pub trait BorderlessGateOps: BorderlessState {
    fn as_state(&self) -> &dyn BorderlessState;
    fn evaluate(&self) -> Borderless;
    fn ensure_watching(&self);
}

struct RoMtaGuard(bool);

impl RoMtaGuard {
    fn enter() -> Self {
        // SAFETY: initializes WinRT MTA on the calling thread; `RoUninitialize` is paired in `Drop` only when this returns `Ok(())`.
        match unsafe { RoInitialize(RO_INIT_MULTITHREADED) } {
            Ok(()) => Self(true),
            Err(e) if e.code() == RPC_E_CHANGED_MODE => Self(false),
            Err(_) => Self(false),
        }
    }
}

impl Drop for RoMtaGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: matches the preceding successful `RoInitialize` on this thread.
            unsafe { RoUninitialize() };
        }
    }
}

pub fn api_present() -> bool {
    static PRESENT: OnceLock<bool> = OnceLock::new();
    *PRESENT.get_or_init(|| {
        let _ro = RoMtaGuard::enter();
        let session = HSTRING::from("Windows.Graphics.Capture.GraphicsCaptureSession");
        let prop = HSTRING::from("IsBorderRequired");
        let access = HSTRING::from("Windows.Graphics.Capture.GraphicsCaptureAccess");
        let has_prop = ApiInformation::IsPropertyPresent(&session, &prop).unwrap_or(false);
        let has_access = ApiInformation::IsTypePresent(&access).unwrap_or(false);
        has_prop && has_access
    })
}

fn read_reg_allow(root: HKEY, subkey: &str) -> Option<bool> {
    let subkey_w = to_wide_z(subkey);
    let val_w = to_wide_z("Value");
    let mut buf = [0u16; 32];
    let mut cb = (buf.len() * std::mem::size_of::<u16>()) as u32;
    // SAFETY: `subkey_w`/`val_w` are NUL-terminated UTF-16, `buf` is writable for `cb` bytes, and `root` is a valid predefined HKEY.
    let err = unsafe {
        RegGetValueW(
            root,
            PCWSTR(subkey_w.as_ptr()),
            PCWSTR(val_w.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut cb),
        )
    };
    if err != ERROR_SUCCESS {
        return None;
    }
    let chars = (cb as usize / 2).min(buf.len());
    let s = String::from_utf16_lossy(&buf[..chars]);
    let trimmed = s.trim_end_matches('\0').trim();
    if trimmed.eq_ignore_ascii_case("Allow") {
        Some(true)
    } else if trimmed.eq_ignore_ascii_case("Deny") {
        Some(false)
    } else {
        None
    }
}

fn read_reg_dword(root: HKEY, subkey: &str, name: &str) -> Option<u32> {
    let subkey_w = to_wide_z(subkey);
    let name_w = to_wide_z(name);
    let mut data: u32 = 0;
    let mut cb = std::mem::size_of::<u32>() as u32;
    // SAFETY: `subkey_w`/`name_w` are NUL-terminated UTF-16, `data` is a writable u32 matching `cb`, and `root` is a valid predefined HKEY.
    let err = unsafe {
        RegGetValueW(
            root,
            PCWSTR(subkey_w.as_ptr()),
            PCWSTR(name_w.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut data).cast()),
            Some(&mut cb),
        )
    };
    if err == ERROR_SUCCESS {
        Some(data)
    } else {
        None
    }
}

pub fn read_consent_regs() -> ConsentRegs {
    let hklm_np = read_reg_allow(HKEY_LOCAL_MACHINE, CONSENT_NONPACKAGED_SUBKEY);
    let mut device = read_reg_allow(HKEY_LOCAL_MACHINE, CONSENT_SUBKEY);
    if hklm_np == Some(false) {
        device = Some(false);
    }
    let user = read_reg_allow(HKEY_CURRENT_USER, CONSENT_SUBKEY);
    let desktop = read_reg_allow(HKEY_CURRENT_USER, CONSENT_NONPACKAGED_SUBKEY);
    let policy = read_reg_dword(HKEY_LOCAL_MACHINE, POLICY_SUBKEY, POLICY_VALUE);
    ConsentRegs {
        device,
        user,
        desktop,
        policy,
    }
}

fn request_borderless_access() -> Option<i32> {
    let (tx, rx) = std::sync::mpsc::channel();
    let _ = thread::Builder::new()
        .name("BetterRecall.WgcBorderAccess".to_string())
        .spawn(move || {
            let _ro = RoMtaGuard::enter();
            let status =
                GraphicsCaptureAccess::RequestAccessAsync(GraphicsCaptureAccessKind::Borderless)
                    .ok()
                    .and_then(|op| op.join().ok())
                    .map(|s| s.0);
            let _ = tx.send(status);
        });
    rx.recv_timeout(Duration::from_secs(5)).ok().flatten()
}

fn open_nearest_key(root: HKEY, subkey: &str) -> Option<HKEY> {
    let mut current = subkey;
    loop {
        let wide = to_wide_z(current);
        let mut hkey = HKEY::default();
        // SAFETY: `wide` is NUL-terminated UTF-16, `root` is a valid predefined HKEY, and `hkey` is a valid out-pointer.
        let err = unsafe {
            RegOpenKeyExW(
                root,
                PCWSTR(wide.as_ptr()),
                None,
                KEY_READ | KEY_NOTIFY,
                &mut hkey,
            )
        };
        if err == ERROR_SUCCESS {
            return Some(hkey);
        }
        match current.rsplit_once('\\') {
            Some((parent, _)) if !parent.is_empty() => current = parent,
            _ => return None,
        }
    }
}

struct OwnedEvent(isize);

impl OwnedEvent {
    fn new_manual_reset(initial: bool) -> Option<Self> {
        // SAFETY: CreateEventW with default security attributes and unnamed event has no pointer preconditions.
        let h = unsafe { CreateEventW(None, true, initial, None) }.ok()?;
        Some(Self(h.0 as isize))
    }

    fn new_auto_reset() -> Option<Self> {
        // SAFETY: CreateEventW with default security attributes and unnamed event has no pointer preconditions.
        let h = unsafe { CreateEventW(None, false, false, None) }.ok()?;
        Some(Self(h.0 as isize))
    }

    fn handle(&self) -> HANDLE {
        HANDLE(self.0 as *mut c_void)
    }

    fn signal(&self) {
        // SAFETY: `self.0` holds a live event handle owned by this `OwnedEvent`.
        unsafe {
            let _ = SetEvent(self.handle());
        }
    }
}

impl Drop for OwnedEvent {
    fn drop(&mut self) {
        if self.0 != 0 {
            // SAFETY: `self.0` is an owned Win32 event handle closed only here on Drop.
            unsafe {
                let _ = CloseHandle(self.handle());
            }
        }
    }
}

struct WatcherExitGuard(Arc<(Mutex<bool>, Condvar)>);

impl Drop for WatcherExitGuard {
    fn drop(&mut self) {
        let (lock, cv) = &*self.0;
        *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
        cv.notify_all();
    }
}

pub struct BorderlessGate {
    state: AtomicU8,
    regs: Mutex<ConsentRegs>,
    last_logged: Mutex<Option<Borderless>>,
    stop_flag: AtomicBool,
    stop_event: Option<OwnedEvent>,
    exited: Arc<(Mutex<bool>, Condvar)>,
    watcher: Mutex<Option<JoinHandle<()>>>,
    weak_self: Mutex<std::sync::Weak<Self>>,
    wake: Arc<dyn Fn() + Send + Sync>,
    test_skip_reg_watch: AtomicBool,
}

impl BorderlessGate {
    pub fn new(wake: Arc<dyn Fn() + Send + Sync>) -> Arc<Self> {
        let gate = Arc::new(Self {
            state: AtomicU8::new(Borderless::Unknown.as_u8()),
            regs: Mutex::new(ConsentRegs::default()),
            last_logged: Mutex::new(None),
            stop_flag: AtomicBool::new(false),
            stop_event: OwnedEvent::new_manual_reset(false),
            exited: Arc::new((Mutex::new(false), Condvar::new())),
            watcher: Mutex::new(None),
            weak_self: Mutex::new(std::sync::Weak::new()),
            wake,
            test_skip_reg_watch: AtomicBool::new(false),
        });
        *gate.weak_self.lock().unwrap_or_else(|e| e.into_inner()) = Arc::downgrade(&gate);
        gate
    }

    pub fn state(&self) -> Borderless {
        Borderless::from_u8(self.state.load(Ordering::Acquire))
    }

    pub fn regs(&self) -> ConsentRegs {
        *self.regs.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn evaluate(&self) -> Borderless {
        let api = api_present();
        let regs = read_consent_regs();
        let blocked_by_reg = regs_block(&regs).is_some();
        let req = if api && !blocked_by_reg {
            request_borderless_access()
        } else {
            None
        };
        let next = decide(api, &regs, req);
        let prev = Borderless::from_u8(self.state.swap(next.as_u8(), Ordering::AcqRel));
        *self.regs.lock().unwrap_or_else(|e| e.into_inner()) = regs;

        let mut last = self.last_logged.lock().unwrap_or_else(|e| e.into_inner());
        if *last != Some(next) {
            *last = Some(next);
            drop(last);
            AgentLog::info(&Self::format_log_line(next, &regs, req, api, blocked_by_reg));
        }

        if prev != next && next == Borderless::Allowed {
            (self.wake)();
        }
        next
    }

    fn format_log_line(
        state: Borderless,
        regs: &ConsentRegs,
        req: Option<i32>,
        api: bool,
        blocked_by_reg: bool,
    ) -> String {
        let fmt_opt = |b: Option<bool>| match b {
            Some(true) => "Allow",
            Some(false) => "Deny",
            None => "unset",
        };
        let fmt_pol = |p: Option<u32>| match p {
            Some(v) => v.to_string(),
            None => "unset".to_string(),
        };
        let fmt_req = match req {
            Some(4) => "Allowed".to_string(),
            Some(v) => format!("status({v})"),
            None if !api || blocked_by_reg => "skipped".to_string(),
            None => "error".to_string(),
        };
        format!(
            "screenshot border: {} (device {}, apps {}, desktop apps {}, policy {}, request {fmt_req})",
            state.as_str(),
            fmt_opt(regs.device),
            fmt_opt(regs.user),
            fmt_opt(regs.desktop),
            fmt_pol(regs.policy),
        )
    }

    pub fn ensure_watching(&self) {
        if self.stop_flag.load(Ordering::Acquire) {
            return;
        }
        let mut slot = self.watcher.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_some() {
            return;
        }
        let Some(ref stop_ev) = self.stop_event else {
            return;
        };
        let stop_raw = stop_ev.0;
        let weak = self
            .weak_self
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let exited = self.exited.clone();
        let skip_reg = self.test_skip_reg_watch.load(Ordering::Acquire);
        *exited.0.lock().unwrap_or_else(|e| e.into_inner()) = false;
        *slot = thread::Builder::new()
            .name("BetterRecall.WgcBorderWatch".to_string())
            .spawn(move || run_watcher(weak, stop_raw, exited, skip_reg))
            .ok();
    }

    pub fn stop_within(&self, limit: Duration) -> bool {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(ref ev) = self.stop_event {
            ev.signal();
        }
        let mut clean = true;
        // LOCK: take the JoinHandle and release `watcher` before waiting on `exited` and joining so stop cannot deadlock.
        if let Some(h) = self.watcher.lock().unwrap_or_else(|e| e.into_inner()).take()
            && h.thread().id() != thread::current().id()
        {
            let deadline = Instant::now() + limit;
            let (lock, cv) = &*self.exited;
            let mut done = lock.lock().unwrap_or_else(|e| e.into_inner());
            while !*done {
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    break;
                }
                let (next, res) = cv.wait_timeout(done, rem).unwrap_or_else(|e| e.into_inner());
                done = next;
                if res.timed_out() && !*done {
                    break;
                }
            }
            if *done {
                drop(done);
                let _ = h.join();
            } else {
                drop(done);
                clean = false;
                AgentLog::warn(&format!(
                    "wgc border watcher did not stop within {} ms; detached",
                    limit.as_millis()
                ));
                drop(h);
            }
        }
        clean
    }

    pub fn stop(&self) {
        let _ = self.stop_within(Duration::from_secs(1));
    }

    pub fn set_skip_reg_watch_for_test(&self, skip: bool) {
        self.test_skip_reg_watch.store(skip, Ordering::Release);
    }
}

impl Drop for BorderlessGate {
    fn drop(&mut self) {
        self.stop();
    }
}

impl BorderlessState for BorderlessGate {
    fn state(&self) -> Borderless {
        BorderlessGate::state(self)
    }
}

impl BorderlessGateOps for BorderlessGate {
    fn as_state(&self) -> &dyn BorderlessState {
        self
    }

    fn evaluate(&self) -> Borderless {
        BorderlessGate::evaluate(self)
    }

    fn ensure_watching(&self) {
        BorderlessGate::ensure_watching(self);
    }
}

fn arm_notify(key: HKEY, event: HANDLE) {
    // SAFETY: `key` is an open registry key with KEY_NOTIFY and `event` is a live auto-reset event handle.
    unsafe {
        let _ = RegNotifyChangeKeyValue(
            key,
            true,
            REG_NOTIFY_CHANGE_NAME | REG_NOTIFY_CHANGE_LAST_SET,
            Some(event),
            true,
        );
    }
}

fn run_watcher(
    weak: std::sync::Weak<BorderlessGate>,
    stop_raw: isize,
    exited: Arc<(Mutex<bool>, Condvar)>,
    skip_reg: bool,
) {
    let _guard = WatcherExitGuard(exited);
    let stop_handle = HANDLE(stop_raw as *mut c_void);

    let mut keys: Vec<HKEY> = Vec::new();
    let mut events: Vec<OwnedEvent> = Vec::new();
    if !skip_reg {
        for (root, path) in [
            (HKEY_LOCAL_MACHINE, CONSENT_SUBKEY),
            (HKEY_CURRENT_USER, CONSENT_SUBKEY),
            (HKEY_CURRENT_USER, CONSENT_NONPACKAGED_SUBKEY),
            (HKEY_LOCAL_MACHINE, POLICY_SUBKEY),
        ] {
            if let (Some(k), Some(ev)) = (open_nearest_key(root, path), OwnedEvent::new_auto_reset()) {
                arm_notify(k, ev.handle());
                keys.push(k);
                events.push(ev);
            }
        }
    }

    let mut handles: Vec<HANDLE> = events.iter().map(OwnedEvent::handle).collect();
    handles.push(stop_handle);
    let stop_idx = handles.len() - 1;

    loop {
        let Some(gate) = weak.upgrade() else {
            break;
        };
        if gate.stop_flag.load(Ordering::Acquire) {
            break;
        }
        // SAFETY: every handle in `handles` is a live event handle (`events` owned locally, `stop_handle` kept alive by `gate` Arc).
        let wait = unsafe { WaitForMultipleObjects(&handles, false, 30_000) };
        if gate.stop_flag.load(Ordering::Acquire) || wait.0 == WAIT_OBJECT_0.0 + stop_idx as u32 {
            break;
        }
        if wait == WAIT_TIMEOUT {
            if gate.state() != Borderless::Allowed {
                gate.evaluate();
            }
            continue;
        }
        if let Some(idx) = wait
            .0
            .checked_sub(WAIT_OBJECT_0.0)
            .map(|v| v as usize)
            .filter(|&i| i < stop_idx)
        {
            arm_notify(keys[idx], events[idx].handle());
            gate.evaluate();
            continue;
        }
        if gate.stop_flag.load(Ordering::Acquire) {
            break;
        }
        thread::sleep(Duration::from_millis(250));
    }

    for k in keys {
        // SAFETY: each `k` is an owned HKEY opened by `open_nearest_key` and closed once here after waiting ends.
        unsafe {
            let _ = RegCloseKey(k);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_deny_wins() {
        let _why = br_testwhy::why!("documented: Group Policy deny overrides all user switches for borderless WGC consent (agents.md 3.2); prevents bypassing policy");
        let r = ConsentRegs {
            device: Some(true),
            user: Some(true),
            desktop: Some(true),
            policy: Some(2),
        };
        assert_eq!(Some(Borderless::OffPolicy), regs_block(&r));
        assert_eq!(Borderless::OffPolicy, decide(true, &r, None));
    }

    #[test]
    fn policy_allow_ignores_user_switches() {
        let _why = br_testwhy::why!("documented: Group Policy force-allow overrides off user switches for borderless WGC consent (agents.md 3.2)");
        let r = ConsentRegs {
            device: Some(false),
            user: Some(false),
            desktop: Some(false),
            policy: Some(1),
        };
        assert_eq!(None, regs_block(&r));
    }

    #[test]
    fn first_off_switch_is_named_device_then_user_then_desktop() {
        let _why = br_testwhy::why!("documented: borderless WGC warning code reports the highest off switch in device > apps > desktop order (agents.md 2.2, 3.2)");
        assert_eq!(
            Some(Borderless::OffDevice),
            regs_block(&ConsentRegs {
                device: Some(false),
                user: Some(false),
                desktop: Some(false),
                policy: None,
            })
        );
        assert_eq!(
            Some(Borderless::OffUser),
            regs_block(&ConsentRegs {
                device: Some(true),
                user: Some(false),
                desktop: Some(false),
                policy: None,
            })
        );
        assert_eq!(
            Some(Borderless::OffDesktopApps),
            regs_block(&ConsentRegs {
                device: Some(true),
                user: Some(true),
                desktop: Some(false),
                policy: None,
            })
        );
    }

    #[test]
    fn request_allowed_is_the_authority() {
        let _why = br_testwhy::why!("documented: WinRT RequestAccessAsync Allowed is authoritative for borderless WGC consent (agents.md 3.2)");
        let r = ConsentRegs {
            device: Some(false),
            user: Some(false),
            desktop: Some(false),
            policy: None,
        };
        assert_eq!(Borderless::Allowed, decide(true, &r, Some(4)));
    }

    #[test]
    fn denied_with_allow_regs_is_unknown() {
        let _why = br_testwhy::why!("documented: WinRT denial despite allowed registry switches reports capture-border-off:unknown and blocks WGC (agents.md 2.2, 3.2)");
        let r = ConsentRegs {
            device: Some(true),
            user: Some(true),
            desktop: Some(true),
            policy: None,
        };
        assert_eq!(Borderless::Unknown, decide(true, &r, Some(2)));
        assert_eq!(Borderless::Unknown, decide(true, &r, None));
    }

    #[test]
    fn no_api_is_no_api() {
        let _why = br_testwhy::why!("documented: OS without borderless WGC API returns NoApi so WGC never starts with a yellow border (agents.md 3.2)");
        let r = ConsentRegs {
            device: Some(true),
            user: Some(true),
            desktop: Some(true),
            policy: None,
        };
        assert_eq!(Borderless::NoApi, decide(false, &r, Some(4)));
    }

    #[test]
    fn missing_values_do_not_block() {
        let _why = br_testwhy::why!("documented: absent registry privacy values must not spuriously block borderless WGC consent (agents.md 3.2)");
        assert_eq!(None, regs_block(&ConsentRegs::default()));
    }

    #[test]
    fn watcher_stops_on_quit_within_a_second() {
        let _why = br_testwhy::why!("LOCK: BorderlessGate::stop_within releases watcher mutex before joining so registry watcher cannot deadlock or hang quit (agents.md 3.2)");
        let gate = BorderlessGate::new(Arc::new(|| {}));
        gate.set_skip_reg_watch_for_test(true);
        gate.ensure_watching();
        let t0 = Instant::now();
        assert!(gate.stop_within(Duration::from_secs(1)));
        assert!(t0.elapsed() < Duration::from_secs(1));
    }
}
