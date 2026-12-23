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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExternalEditor {
    VsCode(std::path::PathBuf),
    Default,
    Notepad,
}

pub fn external_editor() -> &'static ExternalEditor {
    static EDITOR: std::sync::OnceLock<ExternalEditor> = std::sync::OnceLock::new();
    EDITOR.get_or_init(detect_external_editor)
}

pub fn edit_in_label() -> &'static str {
    match external_editor() {
        ExternalEditor::VsCode(_) => "Edit in VS Code",
        ExternalEditor::Default => "Edit in your default editor",
        ExternalEditor::Notepad => "Edit in Notepad",
    }
}

fn detect_external_editor() -> ExternalEditor {
    let mut candidates = Vec::new();
    if let Some(d) = std::env::var_os("LOCALAPPDATA") {
        candidates.push(std::path::PathBuf::from(d).join("Programs").join("Microsoft VS Code").join("Code.exe"));
    }
    for var in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(d) = std::env::var_os(var) {
            candidates.push(std::path::PathBuf::from(d).join("Microsoft VS Code").join("Code.exe"));
        }
    }
    if let Some(p) = candidates.into_iter().find(|p| p.is_file()) {
        return ExternalEditor::VsCode(p);
    }
    match toml_handler() {
        Some(exe) if !exe.to_ascii_lowercase().ends_with("notepad.exe") && !is_app_picker(&exe) => ExternalEditor::Default,
        _ => ExternalEditor::Notepad,
    }
}

fn toml_handler() -> Option<String> {
    [w!("edit"), w!("open")].into_iter().find_map(|verb| handler(w!(".toml"), verb))
}

pub fn has_video_app() -> bool {
    !handler(w!(".mp4"), PCWSTR::null()).is_some_and(|exe| is_app_picker(&exe))
}

fn is_app_picker(exe: &str) -> bool {
    exe.to_ascii_lowercase().ends_with(r"\openwith.exe")
}

fn handler(ext: PCWSTR, verb: PCWSTR) -> Option<String> {
    use windows::Win32::UI::Shell::{ASSOCF_NONE, ASSOCSTR_EXECUTABLE, AssocQueryStringW};
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: ext is a static UTF-16 literal, verb is one or null; buf holds len writable UTF-16 units.
    let hr = unsafe {
        AssocQueryStringW(
            ASSOCF_NONE,
            ASSOCSTR_EXECUTABLE,
            ext,
            verb,
            Some(windows::core::PWSTR(buf.as_mut_ptr())),
            &mut len,
        )
    };
    let end = buf.iter().position(|&c| c == 0).unwrap_or(0);
    (hr.is_ok() && end > 0).then(|| String::from_utf16_lossy(&buf[..end]))
}

fn shell_open(file: PCWSTR, args: PCWSTR, verb: PCWSTR) -> bool {
    // SAFETY: file, args and verb are NUL-terminated UTF-16 strings alive across the call (or null).
    let h = unsafe { ShellExecuteW(None, verb, file, args, PCWSTR::null(), SW_SHOWNORMAL) };
    (h.0 as isize) > 32
}

fn open_in_editor_blocking(path: &str) -> Result<(), String> {
    if let ExternalEditor::VsCode(code) = external_editor() {
        let exe: Vec<u16> = code.as_os_str().to_string_lossy().encode_utf16().chain(Some(0)).collect();
        let args: Vec<u16> = format!("\"{path}\"").encode_utf16().chain(Some(0)).collect();
        if shell_open(PCWSTR(exe.as_ptr()), PCWSTR(args.as_ptr()), w!("open")) {
            return Ok(());
        }
    }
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
