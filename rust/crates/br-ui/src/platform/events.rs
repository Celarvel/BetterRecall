// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

use std::ffi::c_void;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::ptr;
use std::thread::{self, JoinHandle};

use br_contracts::{DataPaths, LineProtocol, PipeNames};
use br_core::{CancelToken, PipeClient, PipeConnectResult, PipeKind, PipeLineReader, PipeServer, ProcessInfo};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HLOCAL, LocalFree, WAIT_OBJECT_0,
};
use windows::Win32::Security::Authorization::{
    EXPLICIT_ACCESS_W, GRANT_ACCESS, SetEntriesInAclW, TRUSTEE_IS_SID, TRUSTEE_IS_USER, TRUSTEE_W,
};
use windows::Win32::Security::{
    ACL, GetTokenInformation, InitializeSecurityDescriptor, NO_INHERITANCE, PSECURITY_DESCRIPTOR,
    SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR, SetSecurityDescriptorDacl, TOKEN_QUERY, TOKEN_USER,
    TokenUser,
};
use windows::Win32::Storage::FileSystem::SYNCHRONIZE;
use windows::Win32::System::SystemServices::SECURITY_DESCRIPTOR_REVISION;
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, GetCurrentProcess, INFINITE, MUTEX_ALL_ACCESS,
    OpenEventW, OpenProcessToken, ResetEvent, SetEvent, WaitForMultipleObjects,
};
use windows::core::{PCWSTR, PWSTR};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppSignal {
    ShowLauncher,
    Activate(Vec<String>),
    Quit,
}

#[derive(Debug, Clone)]
pub struct EventNames {
    pub mutex_name: String,
    pub show_launcher_event: String,
    pub quit_event: String,
    pub activation_pipe: String,
}

impl EventNames {
    pub fn for_current_home(mock: bool) -> Self {
        let home = DataPaths::home();
        let instance_key = PipeNames::ui_instance_key_for(&home);
        let sid = ProcessInfo::current_sid().to_string();
        if mock {
            Self {
                mutex_name: r"Local\BetterRecall.UI.Gpui.mock".to_string(),
                show_launcher_event: r"Local\BetterRecall.UI.ShowLauncher.mock".to_string(),
                quit_event: r"Local\BetterRecall.UI.Quit.mock".to_string(),
                activation_pipe: format!("{instance_key}.act.{sid}.mock"),
            }
        } else {
            Self {
                mutex_name: format!(r"Local\{instance_key}"),
                show_launcher_event: PipeNames::show_launcher_event_for(&home),
                quit_event: PipeNames::ui_quit_event_for(&home),
                activation_pipe: format!("{instance_key}.act.{sid}"),
            }
        }
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(Some(0))
        .collect()
}

struct OwnedHandle(HANDLE);

impl OwnedHandle {
    fn raw(&self) -> HANDLE {
        self.0
    }

    fn into_raw(mut self) -> HANDLE {
        let h = self.0;
        self.0 = HANDLE::default();
        h
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

struct OwnedLocalAcl(*mut ACL);

impl Drop for OwnedLocalAcl {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = LocalFree(Some(HLOCAL(self.0.cast::<c_void>())));
            }
        }
    }
}

/// Build a `SECURITY_ATTRIBUTES` whose DACL grants `access_mask` exclusively to the
/// current process's user SID, then invoke `f` while the descriptor and ACL remain alive.
fn with_user_only_sa<T>(
    access_mask: u32,
    f: impl FnOnce(&SECURITY_ATTRIBUTES) -> Result<T, String>,
) -> Result<T, String> {
    let mut raw_token = HANDLE::default();
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw_token) }
        .map_err(|e| format!("OpenProcessToken: {e}"))?;
    let token = OwnedHandle(raw_token);

    let mut needed = 0u32;
    let _ = unsafe { GetTokenInformation(token.raw(), TokenUser, None, 0, &mut needed) };
    // Use a `u64`-backed buffer so casting to `TOKEN_USER` meets pointer/struct alignment.
    let word_count = (needed as usize).div_ceil(size_of::<u64>()).max(8);
    let mut buf = vec![0u64; word_count];
    let buf_bytes = (buf.len() * size_of::<u64>()) as u32;
    unsafe {
        GetTokenInformation(
            token.raw(),
            TokenUser,
            Some(buf.as_mut_ptr().cast::<c_void>()),
            buf_bytes,
            &mut needed,
        )
    }
    .map_err(|e| format!("GetTokenInformation(TokenUser): {e}"))?;
    drop(token);

    let token_user = unsafe { &*(buf.as_ptr().cast::<TOKEN_USER>()) };
    let user_sid = token_user.User.Sid;

    let ea = EXPLICIT_ACCESS_W {
        grfAccessPermissions: access_mask,
        grfAccessMode: GRANT_ACCESS,
        grfInheritance: NO_INHERITANCE,
        Trustee: TRUSTEE_W {
            pMultipleTrustee: ptr::null_mut(),
            MultipleTrusteeOperation: Default::default(),
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_USER,
            ptstrName: PWSTR(user_sid.0.cast::<u16>()),
        },
    };

    let mut dacl_ptr: *mut ACL = ptr::null_mut();
    let acl_err = unsafe { SetEntriesInAclW(Some(&[ea]), None, &mut dacl_ptr) };
    if acl_err.0 != 0 {
        return Err(format!("SetEntriesInAclW failed: {}", acl_err.0));
    }
    let _dacl_guard = OwnedLocalAcl(dacl_ptr);

    let mut sd = SECURITY_DESCRIPTOR::default();
    let p_sd = PSECURITY_DESCRIPTOR((&mut sd as *mut SECURITY_DESCRIPTOR).cast::<c_void>());
    unsafe { InitializeSecurityDescriptor(p_sd, SECURITY_DESCRIPTOR_REVISION) }
        .map_err(|e| format!("InitializeSecurityDescriptor: {e}"))?;
    unsafe { SetSecurityDescriptorDacl(p_sd, true, Some(dacl_ptr), false) }
        .map_err(|e| format!("SetSecurityDescriptorDacl: {e}"))?;

    let sa = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: p_sd.0,
        bInheritHandle: false.into(),
    };

    f(&sa)
}

/// Holds the process-wide single-instance mutex until dropped.
pub struct SingleInstanceGuard {
    _handle: OwnedHandle,
}

/// Acquire the per-home single-instance mutex with a current-user-only DACL.
/// If another instance already holds it, forward `forward_args` (or signal `ShowLauncher`
/// on fallback / empty args) and return `None`.
pub fn acquire_single_instance(names: &EventNames, forward_args: &[String]) -> Option<SingleInstanceGuard> {
    let wide = to_wide(&names.mutex_name);
    let created = with_user_only_sa(MUTEX_ALL_ACCESS.0, |sa| {
        let handle = unsafe { CreateMutexW(Some(sa), false, PCWSTR(wide.as_ptr())) }
            .map_err(|e| format!("CreateMutexW({}): {e}", names.mutex_name))?;
        let already_exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        Ok((OwnedHandle(handle), already_exists))
    });

    match created {
        Ok((handle, true)) => {
            if forward_args.is_empty() || !try_forward_activation(&names.activation_pipe, forward_args) {
                signal_existing_launcher(&names.show_launcher_event);
            }
            drop(handle);
            None
        }
        Ok((handle, false)) => Some(SingleInstanceGuard { _handle: handle }),
        Err(err) => {
            eprintln!("br-ui: failed to acquire single-instance mutex: {err}");
            None
        }
    }
}

fn try_forward_activation(pipe_name: &str, args: &[String]) -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let exe_str = exe.to_string_lossy().into_owned();
    let (res, client_opt) = PipeClient::connect(pipe_name, &exe_str, 500, &CancelToken::none());
    if res != PipeConnectResult::Ok {
        return false;
    }
    let Some(mut client) = client_opt else {
        return false;
    };
    let Ok(payload) = serde_json::to_string(args) else {
        return false;
    };
    client.write_line(&payload, &CancelToken::none()).is_ok()
}

fn signal_existing_launcher(event_name: &str) {
    let wide = to_wide(event_name);
    if let Ok(evt) = unsafe { OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(wide.as_ptr())) } {
        unsafe {
            let _ = SetEvent(evt);
            let _ = CloseHandle(evt);
        }
    }
}

/// Create a named event whose DACL grants `SYNCHRONIZE | EVENT_MODIFY_STATE` to the
/// current user SID only, matching `LauncherSignal.cs`. Returns `(handle, already_exists)`.
fn create_user_only_event(name: &str, manual_reset: bool) -> Result<(OwnedHandle, bool), String> {
    let wide_name = to_wide(name);
    with_user_only_sa(SYNCHRONIZE.0 | EVENT_MODIFY_STATE.0, |sa| {
        let handle =
            unsafe { CreateEventW(Some(sa), manual_reset, false, PCWSTR(wide_name.as_ptr())) }
                .map_err(|e| format!("CreateEventW({name}): {e}"))?;
        let already_exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        Ok((OwnedHandle(handle), already_exists))
    })
}

#[derive(Clone, Copy)]
struct SendHandle(usize);
impl SendHandle {
    fn from_handle(h: HANDLE) -> Self {
        Self(h.0 as usize)
    }
    fn as_handle(self) -> HANDLE {
        HANDLE(self.0 as *mut c_void)
    }
}

/// Background thread listening on `ShowLauncher`, `Quit`, and the activation-forwarding pipe.
pub struct EventListener {
    stop_event: SendHandle,
    thread: Option<JoinHandle<()>>,
    activation_server: Option<PipeServer>,
}

impl EventListener {
    pub fn start(names: &EventNames, tx: async_channel::Sender<AppSignal>) -> Result<Self, String> {
        let (show_evt, _) = create_user_only_event(&names.show_launcher_event, false)?;
        // Auto-reset so a signaled Quit event is consumed once; also clear any stale signal
        // if an existing kernel object was opened while this instance owns the mutex.
        let (quit_evt, quit_already_exists) = create_user_only_event(&names.quit_event, false)?;
        if quit_already_exists {
            unsafe {
                let _ = ResetEvent(quit_evt.raw());
            }
        }
        let stop_evt = OwnedHandle(
            unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
                .map_err(|e| format!("CreateEventW(stop): {e}"))?,
        );

        let show_s = SendHandle::from_handle(show_evt.raw());
        let quit_s = SendHandle::from_handle(quit_evt.raw());
        let stop_s = SendHandle::from_handle(stop_evt.raw());
        let tx_events = tx.clone();

        let thread = thread::Builder::new()
            .name("br-ui-events".into())
            .spawn(move || {
                let handles = [show_s.as_handle(), quit_s.as_handle(), stop_s.as_handle()];
                loop {
                    let res = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
                    if res == WAIT_OBJECT_0 {
                        let _ = tx_events.try_send(AppSignal::ShowLauncher);
                    } else if res.0 == WAIT_OBJECT_0.0 + 1 {
                        let _ = tx_events.try_send(AppSignal::Quit);
                        break;
                    } else {
                        break;
                    }
                }
                unsafe {
                    let _ = CloseHandle(show_s.as_handle());
                    let _ = CloseHandle(quit_s.as_handle());
                }
            })
            .map_err(|e| format!("spawn event thread: {e}"))?;

        let activation_server = start_activation_pipe(&names.activation_pipe, tx);

        // Ownership transferred to the background thread (`show_evt`, `quit_evt`) and `Self` (`stop_evt`).
        let _ = show_evt.into_raw();
        let _ = quit_evt.into_raw();
        let _ = stop_evt.into_raw();

        Ok(Self {
            stop_event: stop_s,
            thread: Some(thread),
            activation_server,
        })
    }
}

fn start_activation_pipe(
    pipe_name: &str,
    tx: async_channel::Sender<AppSignal>,
) -> Option<PipeServer> {
    let self_exe = std::env::current_exe().ok()?.to_string_lossy().into_owned();
    // Only another copy of this same exe may forward its arguments here.
    let server = PipeServer::new(
        pipe_name,
        PipeKind::Ui,
        move |peer_exe| ProcessInfo::same_path(peer_exe, Some(&self_exe)),
        move |conn, ct| {
            let mut reader = PipeLineReader::new(conn.stream, 4096);
            if let Ok(Some(line)) = reader.read_line(
                LineProtocol::MAX_UI_REQUEST_BYTES,
                Some(std::time::Duration::from_secs(5)),
                &ct,
            ) && let Ok(args) = serde_json::from_str::<Vec<String>>(&line)
            {
                let _ = tx.try_send(AppSignal::Activate(args));
            }
        },
        None,
    );
    server.start().ok()?;
    Some(server)
}

impl Drop for EventListener {
    fn drop(&mut self) {
        if let Some(srv) = self.activation_server.take() {
            srv.stop();
        }
        unsafe {
            let _ = SetEvent(self.stop_event.as_handle());
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        unsafe {
            let _ = CloseHandle(self.stop_event.as_handle());
        }
    }
}
