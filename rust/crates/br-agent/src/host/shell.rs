// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Startup registry registration and UI launcher (`Shell.cs`).

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};

use br_contracts::{DataPaths, InstallLayout, PipeNames, full_path};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
    REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW,
};
use windows::Win32::System::Threading::{
    EVENT_MODIFY_STATE, OpenEventW, SetEvent,
};
use windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;
use windows::core::PCWSTR;

use crate::native::{get_process_image_path, list_processes, to_wide_z};
use crate::util::AgentLog;

pub struct StartupRegistration;

impl StartupRegistration {
    const RUN_KEY: &'static str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const APP_KEY: &'static str = r"Software\BetterRecall";
    const VALUE_NAME: &'static str = "BetterRecall";

    pub fn is_installed(install_dir: &Path, home: &Path) -> bool {
        Self::is_installed_with_default_check(install_dir, DataPaths::is_default_home(home))
    }

    pub fn is_installed_with_default_check(install_dir: &Path, is_default_home: bool) -> bool {
        is_default_home && install_dir.join(InstallLayout::INSTALL_MARKER).is_file()
    }

    pub fn autostart_exe(install_dir: &Path) -> PathBuf {
        InstallLayout::full(install_dir, InstallLayout::AGENT_EXE)
    }

    pub fn register(install_dir: &Path) -> Result<(), String> {
        let exe = Self::autostart_exe(install_dir);
        let cmd = format!("\"{}\"", exe.to_string_lossy());
        let run_cur = reg_get_string(HKEY_CURRENT_USER, Self::RUN_KEY, Self::VALUE_NAME);
        if run_cur.as_deref() != Some(cmd.as_str()) {
            reg_set_string(HKEY_CURRENT_USER, Self::RUN_KEY, Self::VALUE_NAME, &cmd)?;
        }
        let inst_str = install_dir.to_string_lossy();
        let app_cur = reg_get_string(HKEY_CURRENT_USER, Self::APP_KEY, "InstallPath");
        if app_cur.as_deref() != Some(inst_str.as_ref()) {
            reg_set_string(HKEY_CURRENT_USER, Self::APP_KEY, "InstallPath", &inst_str)?;
        }
        AgentLog::info("startup registration updated");
        Ok(())
    }

    pub fn unregister() {
        let key_w = to_wide_z(Self::RUN_KEY);
        let val_w = to_wide_z(Self::VALUE_NAME);
        let mut hkey = HKEY::default();
        // SAFETY: key_w is NUL-terminated UTF-16 alive for the call and hkey is a valid out-pointer closed below.
        if unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(key_w.as_ptr()),
                Some(0),
                KEY_SET_VALUE,
                &mut hkey,
            )
        }
        .is_ok()
        {
            // SAFETY: hkey was opened above, val_w is NUL-terminated UTF-16 alive for the call, and hkey is closed once here.
            unsafe {
                let _ = RegDeleteValueW(hkey, PCWSTR(val_w.as_ptr()));
                let _ = RegCloseKey(hkey);
            }
        }
    }

    pub fn read_setup_value(name: &str) -> Option<String> {
        Some(reg_get_string(HKEY_CURRENT_USER, Self::APP_KEY, name)?.trim().to_string())
    }

    pub fn write_setup_value(name: &str, value: &str) -> Result<(), String> {
        reg_set_string(HKEY_CURRENT_USER, Self::APP_KEY, name, value)
    }

    pub fn clear_setup_value(name: &str) {
        let key_w = to_wide_z(Self::APP_KEY);
        let val_w = to_wide_z(name);
        let mut hkey = HKEY::default();
        // SAFETY: key_w is NUL-terminated UTF-16 alive for the call and hkey is a valid out-pointer closed below.
        if unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(key_w.as_ptr()),
                Some(0),
                KEY_SET_VALUE,
                &mut hkey,
            )
        }
        .is_ok()
        {
            // SAFETY: hkey was opened above, val_w is NUL-terminated UTF-16 alive for the call, and hkey is closed once here.
            unsafe {
                let _ = RegDeleteValueW(hkey, PCWSTR(val_w.as_ptr()));
                let _ = RegCloseKey(hkey);
            }
        }
    }
}

pub struct UiLauncher;

impl UiLauncher {
    pub fn show_launcher(install_dir: &Path, home: &Path) -> bool {
        Self::allow_running_ui(install_dir);
        let ev_name = PipeNames::show_launcher_event_for(home);
        let ev_w = to_wide_z(&ev_name);
        // SAFETY: ev_w is NUL-terminated UTF-16 alive for the call and the returned handle is closed below.
        if let Ok(ev) = unsafe { OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(ev_w.as_ptr())) } {
            // SAFETY: ev is a valid owned event handle opened with EVENT_MODIFY_STATE.
            let ok = unsafe { SetEvent(ev) }.is_ok();
            // SAFETY: ev was opened above and is closed once here.
            unsafe {
                let _ = CloseHandle(ev);
            }
            return ok;
        }
        Self::start(install_dir, &[])
    }

    pub fn start(install_dir: &Path, args: &[&str]) -> bool {
        Self::spawn(install_dir, args).is_some()
    }

    pub fn spawn(install_dir: &Path, args: &[&str]) -> Option<Child> {
        let exe = InstallLayout::full(install_dir, InstallLayout::UI_EXE);
        Self::allow_running_ui(install_dir);
        if !exe.is_file() {
            AgentLog::warn("UI exe not found");
            return None;
        }
        if !br_core::install_integrity::verify_install_file(install_dir, InstallLayout::UI_EXE) {
            br_core::install_integrity::show_failure_dialog_async(
                br_core::install_integrity::failure_message_for(InstallLayout::UI_EXE),
            );
            return None;
        }
        let mut cmd = Command::new(&exe);
        cmd.args(args)
            .current_dir(DataPaths::ensure_run_dir(&DataPaths::home()));
        match cmd.spawn() {
            Ok(child) => {
                // SAFETY: AllowSetForegroundWindow takes only a PID value with no pointer preconditions.
                unsafe {
                    let _ = AllowSetForegroundWindow(child.id());
                }
                Some(child)
            }
            Err(e) => {
                AgentLog::warn_err("UI launch", &e.to_string());
                None
            }
        }
    }

    fn allow_running_ui(install_dir: &Path) {
        let exe = InstallLayout::full(install_dir, InstallLayout::UI_EXE);
        let Some(exe_name) = exe.file_name().and_then(|n| n.to_str()) else {
            return;
        };
        let exe_str = exe.to_string_lossy();
        for (pid, name) in list_processes() {
            if !name.eq_ignore_ascii_case(exe_name) {
                continue;
            }
            if let Some(path) = get_process_image_path(pid) {
                let full = full_path(Path::new(&path)).unwrap_or_else(|_| PathBuf::from(&path));
                if full.to_string_lossy().eq_ignore_ascii_case(&exe_str) {
                    // SAFETY: AllowSetForegroundWindow takes only a PID value with no pointer preconditions.
                    unsafe {
                        let _ = AllowSetForegroundWindow(pid);
                    }
                }
            }
        }
    }
}

pub(crate) fn reg_get_string(root: HKEY, subkey: &str, value_name: &str) -> Option<String> {
    let key_w = to_wide_z(subkey);
    let val_w = to_wide_z(value_name);
    let mut hkey = HKEY::default();
    // SAFETY: key_w is NUL-terminated UTF-16 alive for the call and hkey is a valid out-pointer closed below.
    unsafe {
        RegOpenKeyExW(
            root,
            PCWSTR(key_w.as_ptr()),
            Some(0),
            KEY_QUERY_VALUE,
            &mut hkey,
        )
    }
    .ok()
    .ok()?;

    let mut ty = REG_VALUE_TYPE::default();
    let mut bytes = 0u32;
    // SAFETY: hkey is open, val_w is NUL-terminated UTF-16, and passing None queries type and required byte length into ty and bytes.
    let query_res = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(val_w.as_ptr()),
            None,
            Some(&mut ty),
            None,
            Some(&mut bytes),
        )
    };
    if query_res.is_err() || ty != REG_SZ || bytes < 2 {
        // SAFETY: hkey was opened by RegOpenKeyExW above and is closed once on this early-exit path.
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        return None;
    }
    let mut buf = vec![0u16; (bytes as usize).div_ceil(2)];
    // SAFETY: hkey is open, val_w is NUL-terminated UTF-16, and buf has at least bytes writable bytes matching the length pointer.
    let ok = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(val_w.as_ptr()),
            None,
            Some(&mut ty),
            Some(buf.as_mut_ptr().cast::<u8>()),
            Some(&mut bytes),
        )
    }
    .is_ok();
    // SAFETY: hkey was opened by RegOpenKeyExW above and is closed once here.
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    if !ok {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(OsString::from_wide(&buf[..len]).to_string_lossy().into_owned())
}

pub(crate) fn reg_get_dword(root: HKEY, subkey: &str, value_name: &str) -> Option<u32> {
    let key_w = to_wide_z(subkey);
    let val_w = to_wide_z(value_name);
    let mut hkey = HKEY::default();
    // SAFETY: key_w is NUL-terminated UTF-16 alive for the call and hkey is a valid out-pointer closed below.
    unsafe {
        RegOpenKeyExW(
            root,
            PCWSTR(key_w.as_ptr()),
            Some(0),
            KEY_QUERY_VALUE,
            &mut hkey,
        )
    }
    .ok()
    .ok()?;
    let mut val = 0u32;
    let mut bytes = std::mem::size_of::<u32>() as u32;
    // SAFETY: hkey is open, val_w is NUL-terminated UTF-16, and val has size_of::<u32>() writable bytes matching bytes.
    let ok = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(val_w.as_ptr()),
            None,
            None,
            Some((&raw mut val).cast::<u8>()),
            Some(&mut bytes),
        )
    }
    .is_ok();
    // SAFETY: hkey was opened by RegOpenKeyExW above and is closed once here.
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    if ok { Some(val) } else { None }
}

fn reg_set_string(root: HKEY, subkey: &str, value_name: &str, value: &str) -> Result<(), String> {
    let key_w = to_wide_z(subkey);
    let val_w = to_wide_z(value_name);
    let data_w = to_wide_z(value);
    let mut hkey = HKEY::default();
    // SAFETY: key_w is NUL-terminated UTF-16 alive for the call and hkey is a valid out-pointer closed below.
    unsafe {
        RegCreateKeyExW(
            root,
            PCWSTR(key_w.as_ptr()),
            Some(0),
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut hkey,
            None,
        )
    }
    .ok()
    .map_err(|e| format!("RegCreateKeyExW: {e}"))?;

    // SAFETY: data_w is an initialized Vec<u16> of data_w.len() elements, so reinterpreting it as data_w.len() * 2 u8 bytes is valid for reading.
    let bytes = unsafe {
        std::slice::from_raw_parts(data_w.as_ptr().cast::<u8>(), data_w.len() * 2)
    };
    // SAFETY: hkey is open with KEY_SET_VALUE, val_w is NUL-terminated UTF-16, and bytes covers the NUL-terminated UTF-16 REG_SZ payload.
    let res = unsafe { RegSetValueExW(hkey, PCWSTR(val_w.as_ptr()), Some(0), REG_SZ, Some(bytes)) };
    // SAFETY: hkey was opened by RegCreateKeyExW above and is closed once here.
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    res.ok().map_err(|e| format!("RegSetValueExW: {e}"))
}
