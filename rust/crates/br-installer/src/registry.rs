// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! HKCU Uninstall, Run, and InstallPath registry entries (prefixed by `ctx.reg_prefix`).

use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use br_contracts::edition::{SETUP_EDITION_VALUE, SETUP_MODELS_LATER_VALUE};
use br_contracts::languages::SETUP_LANGUAGE_VALUE;
use br_contracts::settings::SETUP_THEME_VALUE;
use br_contracts::{DataPaths, Edition, InstallLayout};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, WIN32_ERROR};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_READ, KEY_SET_VALUE, KEY_WRITE,
    REG_OPTION_NON_VOLATILE, REG_DWORD, REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW,
    RegDeleteKeyW, RegDeleteTreeW, RegDeleteValueW, RegEnumKeyExW, RegEnumValueW, RegOpenKeyExW,
    RegQueryInfoKeyW, RegQueryValueExW, RegSetValueExW,
};
use windows::core::{PCWSTR, PWSTR};

use crate::InstallError;
use crate::ctx::Ctx;
use crate::install::{ModelMode, SETUP_EXE};
use crate::running::{normalized_dir_prefix, path_is_under_prefix};

pub const UNINSTALL_SUBKEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Uninstall\BetterRecall";
pub const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
pub const STARTUP_APPROVED_RUN_SUBKEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
pub const NOTIFY_ICON_SUBKEY: &str = r"Control Panel\NotifyIconSettings";
pub const TRACE_VALUE_SUBKEYS: [&str; 6] = [
    r"Software\Classes\Local Settings\Software\Microsoft\Windows\Shell\MuiCache",
    r"Software\Microsoft\Windows NT\CurrentVersion\AppCompatFlags\Compatibility Assistant\Store",
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\FeatureUsage\AppSwitched",
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\FeatureUsage\ShowJumpView",
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\FeatureUsage\AppLaunch",
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\FeatureUsage\AppBadgeUpdated",
];
const LOCAL_APP_DATA_GUID: &str = "{f1b32785-6fba-4fcf-9d55-7b8e7f157091}";
pub const RUNONCE_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\RunOnce";
pub const CLEANUP_VALUE_NAME: &str = "BetterRecallCleanup";
pub const APP_SUBKEY: &str = r"Software\BetterRecall";
pub const MODEL_MODE_VALUE: &str = "ModelMode";

pub const DISPLAY_NAME: &str = "BetterRecall";
pub fn display_name(eval_build: bool) -> String {
    if eval_build {
        format!("{DISPLAY_NAME} ({})", br_integrity::EVAL_OWNER)
    } else {
        DISPLAY_NAME.to_string()
    }
}

pub const PUBLISHER: &str = "Celarvel";
pub const URL_INFO_ABOUT: &str = "https://celarvel.com";
pub const HELP_LINK: &str = "https://github.com/Celarvel/BetterRecall/issues";

pub fn register(ctx: &Ctx, version: &str) -> Result<(), InstallError> {
    let install_str = ctx.install_dir.to_string_lossy().into_owned();
    let agent_exe = ctx.install_dir.join(InstallLayout::AGENT_EXE);
    let setup_exe = ctx.install_dir.join(SETUP_EXE);

    let display_icon = format!("\"{}\",0", agent_exe.display());
    let uninstall_cmd = format!("\"{}\" /uninstall", setup_exe.display());
    let quiet_uninstall_cmd = format!("\"{}\" /uninstall /S", setup_exe.display());
    let modify_cmd = format!("\"{}\" /modify", setup_exe.display());
    let estimated_kib = estimated_size_kib(&ctx.install_dir);

    let uninstall_key = ctx.reg_key(UNINSTALL_SUBKEY);
    {
        let hkey = create_key(&uninstall_key)?;
        set_reg_sz(hkey.0, "DisplayName", &display_name(br_integrity::is_eval_build()))?;
        set_reg_sz(hkey.0, "DisplayVersion", version)?;
        set_reg_sz(hkey.0, "Publisher", PUBLISHER)?;
        set_reg_sz(hkey.0, "InstallLocation", &install_str)?;
        set_reg_sz(hkey.0, "DisplayIcon", &display_icon)?;
        set_reg_sz(hkey.0, "UninstallString", &uninstall_cmd)?;
        set_reg_sz(hkey.0, "QuietUninstallString", &quiet_uninstall_cmd)?;
        set_reg_sz(hkey.0, "ModifyPath", &modify_cmd)?;
        set_reg_dword(hkey.0, "NoRepair", 1)?;
        set_reg_dword(hkey.0, "EstimatedSize", estimated_kib)?;
        set_reg_sz(hkey.0, "URLInfoAbout", URL_INFO_ABOUT)?;
        set_reg_sz(hkey.0, "HelpLink", HELP_LINK)?;
    }

    let run_key = ctx.reg_key(RUN_SUBKEY);
    {
        let hkey = create_key(&run_key)?;
        let run_val = format!("\"{}\"", agent_exe.display());
        set_reg_sz(hkey.0, "BetterRecall", &run_val)?;
    }

    let app_key = ctx.reg_key(APP_SUBKEY);
    {
        let hkey = create_key(&app_key)?;
        set_reg_sz(hkey.0, "InstallPath", &install_str)?;
    }

    Ok(())
}

pub fn write_model_mode(ctx: &Ctx, mode: ModelMode) -> Result<(), InstallError> {
    write_reg_sz(&ctx.reg_key(APP_SUBKEY), MODEL_MODE_VALUE, mode.as_str())
}

pub fn read_model_mode(ctx: &Ctx) -> Option<ModelMode> {
    let raw = read_reg_sz(&ctx.reg_key(APP_SUBKEY), MODEL_MODE_VALUE).ok()??;
    ModelMode::parse(&raw)
}

pub fn write_models_later(ctx: &Ctx, later: bool) -> Result<(), InstallError> {
    write_reg_sz(&ctx.reg_key(APP_SUBKEY), SETUP_MODELS_LATER_VALUE, if later { "1" } else { "0" })
}

pub fn write_setup_edition(ctx: &Ctx, edition: Edition) -> Result<(), InstallError> {
    write_reg_sz(&ctx.reg_key(APP_SUBKEY), SETUP_EDITION_VALUE, edition.as_str())
}

pub fn read_setup_edition(ctx: &Ctx) -> Option<Edition> {
    let raw = read_reg_sz(&ctx.reg_key(APP_SUBKEY), SETUP_EDITION_VALUE).ok()??;
    let raw = raw.trim();
    if raw.eq_ignore_ascii_case("lite") || raw.eq_ignore_ascii_case("full") {
        Some(Edition::parse(raw))
    } else {
        None
    }
}

pub fn write_setup_language(ctx: &Ctx, code: &str) -> Result<(), InstallError> {
    write_reg_sz(&ctx.reg_key(APP_SUBKEY), SETUP_LANGUAGE_VALUE, code)
}

pub fn clear_setup_language(ctx: &Ctx) {
    clear_app_value(ctx, SETUP_LANGUAGE_VALUE);
}

pub fn hand_over_setup_theme(ctx: &Ctx, picked_dark: Option<bool>) -> Result<(), InstallError> {
    if DataPaths::settings_file(&ctx.home).exists() {
        clear_setup_theme(ctx);
        return Ok(());
    }
    match picked_dark {
        Some(dark) => write_reg_sz(
            &ctx.reg_key(APP_SUBKEY),
            SETUP_THEME_VALUE,
            if dark { "dark" } else { "light" },
        ),
        None => Ok(()),
    }
}

pub fn clear_setup_theme(ctx: &Ctx) {
    clear_app_value(ctx, SETUP_THEME_VALUE);
}

fn clear_app_value(ctx: &Ctx, name: &str) {
    let key = ctx.reg_key(APP_SUBKEY);
    if let Ok(Some(hkey)) = open_key_opt(&key, KEY_SET_VALUE) {
        let _ = delete_value_opt(hkey.0, name);
    }
    let _ = delete_key_if_empty(&key);
}

pub fn registered_install_dirs(ctx: &Ctx) -> Vec<PathBuf> {
    [(APP_SUBKEY, "InstallPath"), (UNINSTALL_SUBKEY, "InstallLocation")]
        .into_iter()
        .filter_map(|(key, name)| read_reg_sz(&ctx.reg_key(key), name).ok().flatten())
        .map(|v| PathBuf::from(v.trim().trim_matches('"')))
        .collect()
}

pub fn cleanup_value_name(folder_name: &str) -> String {
    let id = folder_name.strip_prefix(crate::swap::OLD_PREFIX).unwrap_or(folder_name);
    format!("{CLEANUP_VALUE_NAME}.{id}")
}

pub fn write_run_once_cleanup(ctx: &Ctx, folder_name: &str, command: &str) -> Result<(), InstallError> {
    write_reg_sz(&ctx.reg_key(RUNONCE_SUBKEY), &cleanup_value_name(folder_name), command)
}

pub fn delete_key_if_empty(subkey: &str) -> Result<(), InstallError> {
    let Some(hkey) = open_key_opt(subkey, KEY_READ)? else {
        return Ok(());
    };
    let mut subkeys = 0u32;
    let mut values = 0u32;
    // SAFETY: hkey.0 is an open registry key handle and subkeys and values are valid out-pointers.
    let err = unsafe {
        RegQueryInfoKeyW(
            hkey.0,
            None,
            None,
            None,
            Some(&mut subkeys),
            None,
            None,
            Some(&mut values),
            None,
            None,
            None,
            None,
        )
    };
    drop(hkey);
    if err.is_ok() && subkeys == 0 && values == 0 {
        let wide = to_wide_nul(subkey);
        // SAFETY: wide is a NUL-terminated UTF-16 subkey path alive across the call.
        let del_err = unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(wide.as_ptr())) };
        if del_err.is_err() && del_err != ERROR_FILE_NOT_FOUND && del_err != ERROR_PATH_NOT_FOUND {
            return Err(reg_err(format!("deleting empty registry key HKCU\\{subkey}"), del_err));
        }
    }
    Ok(())
}

pub fn unregister(ctx: &Ctx) -> Result<(), InstallError> {
    delete_key_tree(&ctx.reg_key(UNINSTALL_SUBKEY))?;

    delete_key_tree(&ctx.reg_key(APP_SUBKEY))?;

    let run_key = ctx.reg_key(RUN_SUBKEY);
    let mut run_value_left = false;
    if let Some(hkey) = open_key_opt(&run_key, KEY_QUERY_VALUE | KEY_SET_VALUE)?
        && let Some(val) = query_reg_sz_opt(hkey.0, "BetterRecall")?
    {
        if run_value_points_into(&val, &ctx.install_dir) {
            delete_value_opt(hkey.0, "BetterRecall")?;
        } else {
            run_value_left = true;
        }
    }
    if !run_value_left
        && let Some(hkey) = open_key_opt(&ctx.reg_key(STARTUP_APPROVED_RUN_SUBKEY), KEY_SET_VALUE)?
    {
        delete_value_opt(hkey.0, "BetterRecall")?;
    }

    Ok(())
}

// PRIVACY: uninstall clears Windows shell, AppCompat, and NotifyIcon registry traces pointing at BetterRecall binaries.
pub fn remove_shell_traces(ctx: &Ctx, local_app_data: &Path) -> usize {
    let mut removed = 0;
    for sub in TRACE_VALUE_SUBKEYS {
        let key = ctx.reg_key(sub);
        let Ok(Some(hkey)) = open_key_opt(&key, KEY_QUERY_VALUE | KEY_SET_VALUE) else {
            continue;
        };
        for name in enum_value_names(hkey.0) {
            if is_trace_of(&name, &ctx.install_dir, local_app_data)
                && delete_value_opt(hkey.0, &name).is_ok()
            {
                removed += 1;
            }
        }
    }
    let icons = ctx.reg_key(NOTIFY_ICON_SUBKEY);
    if let Ok(Some(hkey)) = open_key_opt(&icons, KEY_READ) {
        for sub in enum_subkey_names(hkey.0) {
            let path = format!("{icons}\\{sub}");
            let exe = read_reg_sz(&path, "ExecutablePath").ok().flatten();
            if exe.is_some_and(|e| is_trace_of(&e, &ctx.install_dir, local_app_data))
                && delete_key_tree(&path).is_ok()
            {
                removed += 1;
            }
        }
    }
    removed
}

pub fn is_trace_of(entry: &str, install_dir: &Path, local_app_data: &Path) -> bool {
    let entry = entry.to_lowercase();
    let dir = install_dir
        .to_string_lossy()
        .trim_end_matches(['\\', '/'])
        .to_lowercase();
    if dir.len() > 3 && entry.starts_with(&format!("{dir}\\")) {
        return true;
    }
    let lad = local_app_data
        .to_string_lossy()
        .trim_end_matches(['\\', '/'])
        .to_lowercase();
    if lad.len() > 3
        && let Some(rest) = dir.strip_prefix(&lad)
        && entry.starts_with(&format!("{LOCAL_APP_DATA_GUID}{rest}\\"))
    {
        return true;
    }
    let file = entry.rsplit('\\').next().unwrap_or("");
    (file.starts_with("betterrecall-setup-") || file.starts_with("betterrecall-uninstall-"))
        && file.contains(".exe")
}

fn enum_value_names(hkey: HKEY) -> Vec<String> {
    let mut names = Vec::new();
    let mut buf = vec![0u16; 32768];
    for index in 0.. {
        let mut len = buf.len() as u32;
        // SAFETY: hkey is an open registry key handle and buf has len writable UTF-16 code units.
        let err = unsafe {
            RegEnumValueW(
                hkey,
                index,
                Some(PWSTR(buf.as_mut_ptr())),
                &mut len,
                None,
                None,
                None,
                None,
            )
        };
        if err.is_err() {
            break;
        }
        names.push(String::from_utf16_lossy(&buf[..len as usize]));
    }
    names
}

fn enum_subkey_names(hkey: HKEY) -> Vec<String> {
    let mut names = Vec::new();
    let mut buf = vec![0u16; 256];
    for index in 0.. {
        let mut len = buf.len() as u32;
        // SAFETY: hkey is an open registry key handle and buf has len writable UTF-16 code units.
        let err = unsafe {
            RegEnumKeyExW(
                hkey,
                index,
                Some(PWSTR(buf.as_mut_ptr())),
                &mut len,
                None,
                None,
                None,
                None,
            )
        };
        if err.is_err() {
            break;
        }
        names.push(String::from_utf16_lossy(&buf[..len as usize]));
    }
    names
}

pub fn delete_key_tree(subkey: &str) -> Result<(), InstallError> {
    let wide = to_wide_nul(subkey);
    // SAFETY: wide is a NUL-terminated UTF-16 subkey path alive across the call.
    let err = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(wide.as_ptr())) };
    if err.is_ok() || err == ERROR_FILE_NOT_FOUND || err == ERROR_PATH_NOT_FOUND {
        Ok(())
    } else {
        Err(reg_err(format!("deleting registry key HKCU\\{subkey}"), err))
    }
}

pub fn read_reg_sz(subkey: &str, name: &str) -> Result<Option<String>, InstallError> {
    let Some(hkey) = open_key_opt(subkey, KEY_READ)? else {
        return Ok(None);
    };
    query_reg_sz_opt(hkey.0, name)
}

pub fn read_reg_dword(subkey: &str, name: &str) -> Result<Option<u32>, InstallError> {
    let Some(hkey) = open_key_opt(subkey, KEY_READ)? else {
        return Ok(None);
    };
    let wide_name = to_wide_nul(name);
    let mut ty = REG_VALUE_TYPE(0);
    let mut val = 0u32;
    let mut len = std::mem::size_of::<u32>() as u32;
    // SAFETY: hkey.0 is open, wide_name is NUL-terminated UTF-16, and val has len writable bytes for a u32.
    let err = unsafe {
        RegQueryValueExW(
            hkey.0,
            PCWSTR(wide_name.as_ptr()),
            None,
            Some(&mut ty),
            Some((&mut val as *mut u32).cast::<u8>()),
            Some(&mut len),
        )
    };
    if err == ERROR_FILE_NOT_FOUND || err == ERROR_PATH_NOT_FOUND {
        return Ok(None);
    }
    if err.is_err() {
        return Err(reg_err(
            format!("reading DWORD '{name}' from HKCU\\{subkey}"),
            err,
        ));
    }
    if ty != REG_DWORD || len as usize != std::mem::size_of::<u32>() {
        return Ok(None);
    }
    Ok(Some(val))
}

pub fn write_reg_sz(subkey: &str, name: &str, value: &str) -> Result<(), InstallError> {
    let hkey = create_key(subkey)?;
    set_reg_sz(hkey.0, name, value)
}

fn run_value_points_into(value: &str, install_dir: &Path) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return false;
    }
    let exe_str = if let Some(rest) = trimmed.strip_prefix('"') {
        rest.split('"').next().unwrap_or("")
    } else {
        trimmed.split_whitespace().next().unwrap_or("")
    };
    if exe_str.is_empty() {
        return false;
    }
    let prefix = normalized_dir_prefix(install_dir);
    path_is_under_prefix(Path::new(exe_str), &prefix)
}

fn estimated_size_kib(dir: &Path) -> u32 {
    let total = dir_size_bytes(dir);
    let kib = total.div_ceil(1024);
    u32::try_from(kib).unwrap_or(u32::MAX)
}

fn dir_size_bytes(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_file() {
            total = total.saturating_add(meta.len());
        } else if meta.is_dir() {
            total = total.saturating_add(dir_size_bytes(&entry.path()));
        }
    }
    total
}

fn create_key(subkey: &str) -> Result<OwnedKey, InstallError> {
    let wide = to_wide_nul(subkey);
    let mut hkey = HKEY::default();
    // SAFETY: wide is a NUL-terminated UTF-16 subkey path alive across the call and hkey is a valid out-pointer.
    let err = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(wide.as_ptr()),
            Some(0),
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        )
    };
    if err.is_err() {
        return Err(reg_err(
            format!("creating registry key HKCU\\{subkey}"),
            err,
        ));
    }
    Ok(OwnedKey(hkey))
}

fn open_key_opt(
    subkey: &str,
    access: windows::Win32::System::Registry::REG_SAM_FLAGS,
) -> Result<Option<OwnedKey>, InstallError> {
    let wide = to_wide_nul(subkey);
    let mut hkey = HKEY::default();
    // SAFETY: wide is a NUL-terminated UTF-16 subkey path alive across the call and hkey is a valid out-pointer.
    let err = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(wide.as_ptr()),
            Some(0),
            access,
            &mut hkey,
        )
    };
    if err == ERROR_FILE_NOT_FOUND || err == ERROR_PATH_NOT_FOUND {
        return Ok(None);
    }
    if err.is_err() {
        return Err(reg_err(
            format!("opening registry key HKCU\\{subkey}"),
            err,
        ));
    }
    Ok(Some(OwnedKey(hkey)))
}

fn set_reg_sz(hkey: HKEY, name: &str, value: &str) -> Result<(), InstallError> {
    let wide_name = to_wide_nul(name);
    let wide_val = to_wide_nul(value);
    // SAFETY: wide_val is an initialized contiguous Vec<u16> of wide_val.len() * 2 bytes, read-only for the slice lifetime.
    let bytes = unsafe {
        std::slice::from_raw_parts(wide_val.as_ptr().cast::<u8>(), wide_val.len() * 2)
    };
    // SAFETY: hkey is open with write access, wide_name is NUL-terminated UTF-16, and bytes is the NUL-terminated UTF-16 value.
    let err = unsafe {
        RegSetValueExW(
            hkey,
            PCWSTR(wide_name.as_ptr()),
            Some(0),
            REG_SZ,
            Some(bytes),
        )
    };
    if err.is_err() {
        return Err(reg_err(format!("writing registry string '{name}'"), err));
    }
    Ok(())
}

fn set_reg_dword(hkey: HKEY, name: &str, value: u32) -> Result<(), InstallError> {
    let wide_name = to_wide_nul(name);
    let bytes = value.to_le_bytes();
    // SAFETY: hkey is open with write access, wide_name is NUL-terminated UTF-16, and bytes holds the 4-byte DWORD.
    let err = unsafe {
        RegSetValueExW(
            hkey,
            PCWSTR(wide_name.as_ptr()),
            Some(0),
            REG_DWORD,
            Some(&bytes),
        )
    };
    if err.is_err() {
        return Err(reg_err(format!("writing registry DWORD '{name}'"), err));
    }
    Ok(())
}

fn query_reg_sz_opt(hkey: HKEY, name: &str) -> Result<Option<String>, InstallError> {
    let wide_name = to_wide_nul(name);
    let mut ty = REG_VALUE_TYPE(0);
    let mut byte_len = 0u32;
    // SAFETY: hkey is open, wide_name is NUL-terminated UTF-16, and ty and byte_len are valid out-pointers.
    let err = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(wide_name.as_ptr()),
            None,
            Some(&mut ty),
            None,
            Some(&mut byte_len),
        )
    };
    if err == ERROR_FILE_NOT_FOUND || err == ERROR_PATH_NOT_FOUND {
        return Ok(None);
    }
    if err.is_err() {
        return Err(reg_err(format!("querying registry string '{name}'"), err));
    }
    if ty != REG_SZ {
        return Ok(None);
    }
    let u16_len = (byte_len as usize).div_ceil(2);
    let mut buf = vec![0u16; u16_len];
    let mut actual = (buf.len() * 2) as u32;
    // SAFETY: hkey is open, wide_name is NUL-terminated UTF-16, and buf has actual writable bytes.
    let err = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(wide_name.as_ptr()),
            None,
            Some(&mut ty),
            Some(buf.as_mut_ptr().cast::<u8>()),
            Some(&mut actual),
        )
    };
    if err.is_err() {
        return Err(reg_err(format!("reading registry string '{name}'"), err));
    }
    let words = (actual as usize) / 2;
    let slice = &buf[..words.min(buf.len())];
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    Ok(Some(
        OsString::from_wide(&slice[..end])
            .to_string_lossy()
            .into_owned(),
    ))
}

fn delete_value_opt(hkey: HKEY, name: &str) -> Result<(), InstallError> {
    let wide_name = to_wide_nul(name);
    // SAFETY: hkey is open with KEY_SET_VALUE and wide_name is NUL-terminated UTF-16 alive across the call.
    let err = unsafe { RegDeleteValueW(hkey, PCWSTR(wide_name.as_ptr())) };
    if err.is_ok() || err == ERROR_FILE_NOT_FOUND || err == ERROR_PATH_NOT_FOUND {
        Ok(())
    } else {
        Err(reg_err(format!("deleting registry value '{name}'"), err))
    }
}

fn to_wide_nul(s: &str) -> Vec<u16> {
    OsString::from(s).encode_wide().chain(Some(0)).collect()
}

fn reg_err(context: String, err: WIN32_ERROR) -> InstallError {
    InstallError::io(context, io::Error::from_raw_os_error(err.0 as i32))
}

struct OwnedKey(HKEY);

impl Drop for OwnedKey {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: self.0 is an owned open registry key handle, verified non-invalid above and closed once on drop.
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }
}
