// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Machine-level Developer Mode registry flag (`HKLM\SOFTWARE\Celarvel\BetterRecall\DeveloperMode`)
//! and elevated PowerShell (UAC) creation helper behind a testable trait.

use std::sync::atomic::{AtomicBool, Ordering};

/// Abstraction over the machine-level Developer Mode registry flag so tests and mock UI never
/// touch `HKLM` and never start PowerShell.
pub trait DevModeMachineFlag: Send + Sync {
    /// True when the machine flag exists and is enabled.
    fn is_present(&self) -> bool;

    /// Runs elevated (UAC) creation of the machine flag.
    fn create_elevated(&self) -> Result<(), String>;

    /// Deletes the machine flag without elevation (allowed by the user's Delete ACL right).
    fn delete(&self) -> Result<(), String>;
}

/// Real Windows implementation backed by `HKLM\SOFTWARE\Celarvel\BetterRecall\DeveloperMode`
/// and `ShellExecuteExW("runas", powershell.exe, ...)`.
pub struct WindowsDevModeMachineFlag;

impl DevModeMachineFlag for WindowsDevModeMachineFlag {
    fn is_present(&self) -> bool {
        br_contracts::developer::machine_flag_present()
    }

    fn create_elevated(&self) -> Result<(), String> {
        create_flag_elevated_windows()
    }

    fn delete(&self) -> Result<(), String> {
        br_contracts::developer::delete_machine_flag().map_err(|e| e.to_string())
    }
}

/// In-memory implementation for `--mock-no-shell` and unit tests (never touches `HKLM` or
/// launches PowerShell).
pub struct MemoryDevModeMachineFlag {
    present: AtomicBool,
    fail_uac: AtomicBool,
    leave_absent_after_uac: AtomicBool,
    fail_delete: AtomicBool,
}

impl MemoryDevModeMachineFlag {
    pub fn new(initial: bool) -> Self {
        Self {
            present: AtomicBool::new(initial),
            fail_uac: AtomicBool::new(false),
            leave_absent_after_uac: AtomicBool::new(false),
            fail_delete: AtomicBool::new(false),
        }
    }

    #[cfg(test)]
    pub fn set_fail_uac(&self, fail: bool) {
        self.fail_uac.store(fail, Ordering::Release);
    }

    #[cfg(test)]
    pub fn set_leave_absent_after_uac(&self, absent: bool) {
        self.leave_absent_after_uac.store(absent, Ordering::Release);
    }

    #[cfg(test)]
    pub fn set_fail_delete(&self, fail: bool) {
        self.fail_delete.store(fail, Ordering::Release);
    }
}

impl DevModeMachineFlag for MemoryDevModeMachineFlag {
    fn is_present(&self) -> bool {
        self.present.load(Ordering::Acquire)
    }

    fn create_elevated(&self) -> Result<(), String> {
        if self.fail_uac.load(Ordering::Acquire) {
            return Err("administrator approval was not given".to_string());
        }
        if !self.leave_absent_after_uac.load(Ordering::Acquire) {
            self.present.store(true, Ordering::Release);
        }
        Ok(())
    }

    fn delete(&self) -> Result<(), String> {
        if self.fail_delete.load(Ordering::Acquire) {
            return Err("simulated registry delete failure".to_string());
        }
        self.present.store(false, Ordering::Release);
        Ok(())
    }
}

#[cfg(windows)]
fn create_flag_elevated_windows() -> Result<(), String> {
    use std::ffi::OsString;
    use std::mem::size_of;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::PathBuf;

    use windows::Win32::Foundation::{CloseHandle, HWND, WAIT_OBJECT_0};
    use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
    use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows::core::{PCWSTR, w};

    let sid = br_contracts::PipeNames::user_sid()
        .map_err(|e| format!("could not read current user SID: {e}"))?;
    let script = br_contracts::developer::build_enable_flag_script(&sid)
        .map_err(|e| format!("could not build elevation script: {e}"))?;
    let encoded = br_contracts::developer::encode_powershell_command(&script);

    // Resolve %SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe from GetSystemDirectoryW
    // (absolute path, never a PATH lookup and never one of our own executables).
    let mut sys_buf = [0u16; 260];
    let sys_len = unsafe { GetSystemDirectoryW(Some(&mut sys_buf)) } as usize;
    if sys_len == 0 || sys_len >= sys_buf.len() {
        return Err("GetSystemDirectoryW failed".to_string());
    }
    let sys_dir = PathBuf::from(OsString::from_wide(&sys_buf[..sys_len]));
    let ps_exe = sys_dir.join(r"WindowsPowerShell\v1.0\powershell.exe");

    let file_wide: Vec<u16> = ps_exe
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let params = format!(
        "-NoProfile -NonInteractive -ExecutionPolicy Bypass -EncodedCommand {encoded}"
    );
    let params_wide: Vec<u16> = params.encode_utf16().chain(std::iter::once(0)).collect();

    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        hwnd: HWND::default(),
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file_wide.as_ptr()),
        lpParameters: PCWSTR(params_wide.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };

    unsafe { ShellExecuteExW(&mut info) }
        .map_err(|e| format!("ShellExecuteExW(runas) failed: {e}"))?;

    if info.hProcess.is_invalid() {
        return Err("ShellExecuteExW did not return a process handle".to_string());
    }

    const TIMEOUT_MS: u32 = 120_000;
    let wait = unsafe { WaitForSingleObject(info.hProcess, TIMEOUT_MS) };
    let mut exit_code: u32 = 1;
    let got_code = if wait == WAIT_OBJECT_0 {
        unsafe { GetExitCodeProcess(info.hProcess, &mut exit_code) }.is_ok()
    } else {
        false
    };
    let _ = unsafe { CloseHandle(info.hProcess) };

    if wait != WAIT_OBJECT_0 {
        return Err("elevated PowerShell timed out".to_string());
    }
    if !got_code || exit_code != 0 {
        return Err(format!("elevated PowerShell exited with code {exit_code}"));
    }
    Ok(())
}

#[cfg(not(windows))]
fn create_flag_elevated_windows() -> Result<(), String> {
    Err("UAC elevation is only supported on Windows".to_string())
}
