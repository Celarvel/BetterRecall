// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use std::ffi::c_void;
use std::mem::size_of;

use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{PCWSTR, w};

#[link(name = "ntdll")]
unsafe extern "system" {
    fn RtlGetVersion(lp_version_information: *mut OSVERSIONINFOW) -> i32;
}

fn run_off_ui_thread(what: &'static str, job: impl FnOnce() -> Result<(), String> + Send + 'static) -> Result<(), String> {
    std::thread::Builder::new()
        .name(format!("shell-{what}"))
        .spawn(move || {
            // SAFETY: called once on this fresh thread before any COM use; balanced by CoUninitialize below.
            let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
            if let Err(e) = job() {
                eprintln!("br-ui: {what} failed: {e}");
            }
            if com.is_ok() {
                // SAFETY: pairs with the successful CoInitializeEx on this thread.
                unsafe { CoUninitialize() };
            }
        })
        .map(|_| ())
        .map_err(|e| format!("could not start {what} thread: {e}"))
}

pub fn open_url(url: &str) -> Result<(), String> {
    let url = url.to_owned();
    run_off_ui_thread("open-url", move || open_url_blocking(&url))
}

pub fn open_in_editor(path: &str) -> Result<(), String> {
    let path = path.to_owned();
    run_off_ui_thread("open-editor", move || open_in_editor_blocking(&path))
}

fn open_url_blocking(url: &str) -> Result<(), String> {
    let wide: Vec<u16> = url.encode_utf16().chain(Some(0)).collect();
    // SAFETY: wide is NUL-terminated UTF-16 alive across the call and verb is a static UTF-16 literal.
    let h = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    let code = h.0 as isize;
    if code > 32 {
        Ok(())
    } else {
        Err(format!("ShellExecuteW failed with code {code}"))
    }
}

fn open_in_editor_blocking(path: &str) -> Result<(), String> {
    let wide_path: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
    // SAFETY: wide_path is NUL-terminated UTF-16 alive across the call and verb is a static UTF-16 literal.
    let h = unsafe {
        ShellExecuteW(
            None,
            w!("edit"),
            PCWSTR(wide_path.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if (h.0 as isize) > 32 {
        return Ok(());
    }
    let quoted = format!("\"{path}\"");
    let wide_args: Vec<u16> = quoted.encode_utf16().chain(Some(0)).collect();
    // SAFETY: wide_args is NUL-terminated UTF-16 alive across the call and verb/file are static UTF-16 literals.
    let h2 = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            w!("notepad.exe"),
            PCWSTR(wide_args.as_ptr()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    let code = h2.0 as isize;
    if code > 32 {
        Ok(())
    } else {
        Err(format!("ShellExecuteW failed with code {code}"))
    }
}

pub fn windows_build_string() -> String {
    let mut info = OSVERSIONINFOW {
        dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    // SAFETY: info.dwOSVersionInfoSize matches sizeof(OSVERSIONINFOW) and info is a valid stack out-pointer.
    let status = unsafe { RtlGetVersion(&mut info) };
    if status != 0 {
        return "unknown".to_string();
    }

    let mut ubr: u32 = 0;
    let mut ubr_size = size_of::<u32>() as u32;
    // SAFETY: key and value names are static UTF-16 literals and ubr holds ubr_size writable bytes for a DWORD.
    let err = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion"),
            w!("UBR"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut ubr as *mut u32).cast::<c_void>()),
            Some(&mut ubr_size),
        )
    };
    if err.is_ok() {
        format!(
            "{}.{}.{}.{}",
            info.dwMajorVersion, info.dwMinorVersion, info.dwBuildNumber, ubr
        )
    } else {
        format!(
            "{}.{}.{}",
            info.dwMajorVersion, info.dwMinorVersion, info.dwBuildNumber
        )
    }
}
