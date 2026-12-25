// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! The command line of a running process, and which windows of the UI program are small ones.

use std::ffi::c_void;

use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::LibraryLoader::GetProcAddress;
use windows::core::PCWSTR;

use crate::InstallLayout;

pub fn split_command_line(line: &str) -> Vec<String> {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::UI::Shell::CommandLineToArgvW;
    let w: Vec<u16> = line.encode_utf16().chain(Some(0)).collect();
    let mut n = 0i32;
    // SAFETY: w is NUL-terminated UTF-16 alive for the call and n is a valid out-pointer; argv is freed via LocalFree below.
    let argv = unsafe { CommandLineToArgvW(PCWSTR(w.as_ptr()), &mut n) };
    if argv.is_null() {
        return Vec::new();
    }
    // SAFETY: argv is a non-null array of n PWSTR entries allocated by CommandLineToArgvW and alive until LocalFree below.
    let args = (0..n.max(0) as usize)
        .map(|i| unsafe { (*argv.add(i)).to_string().unwrap_or_default() })
        .collect();
    // SAFETY: argv was allocated by CommandLineToArgvW via LocalAlloc and is freed once here.
    unsafe {
        let _ = LocalFree(Some(HLOCAL(argv as *mut c_void)));
    }
    args
}

pub fn process_command_line(pid: u32) -> Option<String> {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    type NtQueryInformationProcess =
        unsafe extern "system" fn(HANDLE, u32, *mut c_void, u32, *mut u32) -> i32;
    const PROCESS_COMMAND_LINE_INFORMATION: u32 = 60;
    // SAFETY: NtQueryInformationProcess matches the ntdll ABI; buf is 8-byte-aligned with len bytes, UNICODE_STRING points into buf on NTSTATUS >= 0, and h is closed before return.
    unsafe {
        let ntdll = GetModuleHandleW(windows::core::w!("ntdll.dll")).ok()?;
        let proc = GetProcAddress(ntdll, windows::core::s!("NtQueryInformationProcess"))?;
        let query = std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            NtQueryInformationProcess,
        >(proc);
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut len = 0u32;
        let _ = query(
            h,
            PROCESS_COMMAND_LINE_INFORMATION,
            std::ptr::null_mut(),
            0,
            &mut len,
        );
        let mut out = None;
        if len > 0 && len < 1 << 20 {
            let mut buf = vec![0u64; (len as usize).div_ceil(8) + 1];
            let status = query(
                h,
                PROCESS_COMMAND_LINE_INFORMATION,
                buf.as_mut_ptr().cast(),
                (buf.len() * 8) as u32,
                &mut len,
            );
            if status >= 0 {
                let bytes = *(buf.as_ptr() as *const u16);
                let text = *(buf.as_ptr().cast::<u8>().add(8) as *const *const u16);
                if !text.is_null() {
                    let slice = std::slice::from_raw_parts(text, bytes as usize / 2);
                    out = Some(String::from_utf16_lossy(slice));
                }
            }
        }
        let _ = CloseHandle(h);
        out
    }
}

fn starts_side_window(args: &[String]) -> bool {
    args.get(1).is_some_and(|a| InstallLayout::UI_SIDE_FLAGS.contains(&a.as_str()))
}

// PRIVACY: a UI process whose command line cannot be read counts as the main window, which stays tied to the agent.
pub fn is_side_window(ui_pid: u32) -> bool {
    process_command_line(ui_pid).is_some_and(|c| starts_side_window(&split_command_line(&c)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_small_windows_are_side_windows() {
        let _why = br_testwhy::why!("0.8.0 r5 3 and 4: a small question window that something else than the agent started ended BetterRecall when it was closed, and Setup took it for the main window; its command line tells them apart");
        let side = |line: &str| starts_side_window(&split_command_line(line));
        for flag in InstallLayout::UI_SIDE_FLAGS {
            assert!(side(&format!(r#""C:\a b\BetterRecall.UI.exe" {flag} p1"#)), "{flag}");
        }
        assert!(!side(r#""C:\a b\BetterRecall.UI.exe""#));
        assert!(!side(r"BetterRecall.UI.exe --show"));
        assert!(!side(r"BetterRecall.UI.exe --page --program-ask"), "only the first argument decides, as in the window");
        assert!(!is_side_window(std::process::id()));

        let mut child = std::process::Command::new(r"C:\Windows\System32\cmd.exe")
            .args([InstallLayout::UI_ASK_FLAG, "/k"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let running = is_side_window(child.id());
        let _ = child.kill();
        let _ = child.wait();
        assert!(running, "read from the running process");
    }
}
