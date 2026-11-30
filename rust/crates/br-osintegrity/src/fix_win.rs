// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Real [`SystemWriter`] for the elevated fix helper, and the token elevation test.

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

use windows::Win32::Foundation::{
    CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SERVICE_DISABLED, ERROR_SUCCESS,
    HANDLE, WIN32_ERROR,
};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, CoInitializeEx, CoInitializeSecurity, EOAC_NONE,
    RPC_C_AUTHN_LEVEL_DEFAULT, RPC_C_IMP_LEVEL_IMPERSONATE,
};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_SET_VALUE, KEY_WOW64_64KEY, REG_DWORD,
    REG_EXPAND_SZ, REG_MULTI_SZ, REG_OPTION_NON_VOLATILE, REG_SAM_FLAGS, REG_SZ, REG_VALUE_TYPE,
    RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW,
};
use windows::Win32::System::Restore::{
    BEGIN_SYSTEM_CHANGE, END_SYSTEM_CHANGE, MODIFY_SETTINGS, RESTOREPOINTINFOW, STATEMGRSTATUS,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::{BOOL, PCWSTR, s, w};

use crate::fix::{RegData, SystemWriter};
use crate::win::{OwnedHkey, query_reg_raw, to_wide_z};

/// Real writer: `HKLM` 64-bit registry view, `std::process` for commands, `SRSetRestorePointW`.
#[derive(Debug, Default, Clone, Copy)]
pub struct WindowsWriter;

/// True when this process runs with an elevated (full administrator) token.
pub fn process_is_elevated() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some((&raw mut elevation).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elevation.TokenIsElevated != 0
    }
}

fn reg_err(ctx: &str, err: WIN32_ERROR) -> String {
    format!(r"HKLM\{ctx}: error {}", err.0)
}

fn open_hklm(key: &str, access: REG_SAM_FLAGS) -> Result<Option<OwnedHkey>, String> {
    let key_w = to_wide_z(key);
    let mut hkey = HKEY::default();
    let err = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(key_w.as_ptr()),
            Some(0),
            access | KEY_WOW64_64KEY,
            &mut hkey,
        )
    };
    if err == ERROR_SUCCESS {
        Ok(Some(OwnedHkey(hkey)))
    } else if err == ERROR_FILE_NOT_FOUND || err == ERROR_PATH_NOT_FOUND {
        Ok(None)
    } else {
        Err(reg_err(key, err))
    }
}

fn utf16_units(bytes: &[u8]) -> Vec<u16> {
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|p| u16::from_le_bytes(*p))
        .collect()
}

fn decode_sz(bytes: &[u8]) -> String {
    let mut units = utf16_units(bytes);
    while units.last() == Some(&0) {
        units.pop();
    }
    String::from_utf16_lossy(&units)
}

fn decode(kind: REG_VALUE_TYPE, bytes: Vec<u8>) -> RegData {
    if kind == REG_SZ {
        RegData::Sz(decode_sz(&bytes))
    } else if kind == REG_EXPAND_SZ {
        RegData::ExpandSz(decode_sz(&bytes))
    } else if kind == REG_MULTI_SZ {
        let mut units = utf16_units(&bytes);
        while units.last() == Some(&0) {
            units.pop();
        }
        let list = if units.is_empty() {
            Vec::new()
        } else {
            units
                .split(|&c| c == 0)
                .map(String::from_utf16_lossy)
                .collect()
        };
        RegData::MultiSz(list)
    } else if kind == REG_DWORD && bytes.len() == 4 {
        RegData::Dword(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    } else {
        RegData::Raw {
            reg_type: kind.0,
            bytes,
        }
    }
}

fn wide_bytes(units: impl Iterator<Item = u16>) -> Vec<u8> {
    units.flat_map(u16::to_le_bytes).collect()
}

fn encode(data: &RegData) -> (REG_VALUE_TYPE, Vec<u8>) {
    match data {
        RegData::Sz(s) => (REG_SZ, wide_bytes(s.encode_utf16().chain([0]))),
        RegData::ExpandSz(s) => (REG_EXPAND_SZ, wide_bytes(s.encode_utf16().chain([0]))),
        RegData::MultiSz(v) => {
            let mut units: Vec<u16> = Vec::new();
            for item in v {
                units.extend(item.encode_utf16());
                units.push(0);
            }
            units.push(0);
            if v.is_empty() {
                units.push(0);
            }
            (REG_MULTI_SZ, wide_bytes(units.into_iter()))
        }
        RegData::Dword(d) => (REG_DWORD, d.to_le_bytes().to_vec()),
        RegData::Raw { reg_type, bytes } => (REG_VALUE_TYPE(*reg_type), bytes.clone()),
    }
}

type SrSetRestorePointW =
    unsafe extern "system" fn(*const RESTOREPOINTINFOW, *mut STATEMGRSTATUS) -> BOOL;

/// Loads `SRSetRestorePointW` at run time: `srclient.dll` is missing where System Restore is not
/// installed (Server SKUs), and a load-time import would stop the CLI from starting there.
fn sr_set_restore_point(event: u32, sequence: i64, description: &str) -> Result<i64, String> {
    unsafe {
        let module = LoadLibraryExW(w!("srclient.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
            .map_err(|_| "System Restore is not available on this Windows".to_string())?;
        let Some(proc) = GetProcAddress(module, s!("SRSetRestorePointW")) else {
            return Err("System Restore is not available on this Windows".to_string());
        };
        let func: SrSetRestorePointW = std::mem::transmute(proc);

        let mut info = RESTOREPOINTINFOW {
            dwEventType: windows::Win32::System::Restore::RESTOREPOINTINFO_EVENT_TYPE(event),
            dwRestorePtType: MODIFY_SETTINGS,
            llSequenceNumber: sequence,
            ..Default::default()
        };
        let mut desc = [0u16; 256];
        for (slot, unit) in desc.iter_mut().zip(description.encode_utf16().take(255)) {
            *slot = unit;
        }
        info.szDescription = desc;
        let mut status = STATEMGRSTATUS::default();
        if func(&info, &mut status).as_bool() {
            Ok(status.llSequenceNumber)
        } else {
            let code = status.nStatus;
            if code == ERROR_SERVICE_DISABLED {
                Err("System Restore is off".to_string())
            } else {
                Err(format!("SRSetRestorePointW failed (error {})", code.0))
            }
        }
    }
}

impl SystemWriter for WindowsWriter {
    fn reg_get(&self, key: &str, name: &str) -> Result<Option<RegData>, String> {
        let Some(h) = open_hklm(key, KEY_QUERY_VALUE)? else {
            return Ok(None);
        };
        let raw =
            query_reg_raw(h.0, name, &format!(r"HKLM\{key}\{name}")).map_err(|e| e.to_string())?;
        Ok(raw.map(|(kind, bytes)| decode(kind, bytes)))
    }

    fn reg_set(&self, key: &str, name: &str, data: &RegData) -> Result<(), String> {
        let key_w = to_wide_z(key);
        let name_w = to_wide_z(name);
        let mut hkey = HKEY::default();
        let err = unsafe {
            RegCreateKeyExW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(key_w.as_ptr()),
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE | KEY_WOW64_64KEY,
                None,
                &mut hkey,
                None,
            )
        };
        if err != ERROR_SUCCESS {
            return Err(reg_err(key, err));
        }
        let h = OwnedHkey(hkey);
        let (kind, bytes) = encode(data);
        let err = unsafe { RegSetValueExW(h.0, PCWSTR(name_w.as_ptr()), None, kind, Some(&bytes)) };
        if err == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(reg_err(&format!(r"{key}\{name}"), err))
        }
    }

    fn reg_delete(&self, key: &str, name: &str) -> Result<(), String> {
        let Some(h) = open_hklm(key, KEY_SET_VALUE)? else {
            return Ok(());
        };
        let name_w = to_wide_z(name);
        let err = unsafe { RegDeleteValueW(h.0, PCWSTR(name_w.as_ptr())) };
        if err == ERROR_SUCCESS || err == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            Err(reg_err(&format!(r"{key}\{name}"), err))
        }
    }

    fn run(&self, argv: &[String]) -> Result<i32, String> {
        let Some((exe, args)) = argv.split_first() else {
            return Err("empty command".to_string());
        };
        let status = Command::new(exe)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| format!("{exe} could not be started: {e}"))?;
        Ok(status.code().unwrap_or(-1))
    }

    fn read_file(&self, path: &Path) -> Result<Option<Vec<u8>>, String> {
        match fs::read(path) {
            Ok(b) => Ok(Some(b)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    fn write_file(&self, path: &Path, contents: &[u8]) -> Result<(), String> {
        fs::write(path, contents).map_err(|e| format!("{}: {e}", path.display()))
    }

    fn begin_restore_point(&self, description: &str) -> Result<i64, String> {
        unsafe {
            // SRSetRestorePointW talks to the System Restore service over COM.
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let _ = CoInitializeSecurity(
                None,
                -1,
                None,
                None,
                RPC_C_AUTHN_LEVEL_DEFAULT,
                RPC_C_IMP_LEVEL_IMPERSONATE,
                None,
                EOAC_NONE,
                None,
            );
        }
        sr_set_restore_point(BEGIN_SYSTEM_CHANGE.0, 0, description)
    }

    fn end_restore_point(&self, sequence: i64) -> Result<(), String> {
        sr_set_restore_point(END_SYSTEM_CHANGE.0, sequence, "").map(|_| ())
    }
}
