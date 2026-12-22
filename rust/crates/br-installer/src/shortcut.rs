// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Start menu shortcut (`BetterRecall.lnk`) creation and removal via `IShellLinkW` + `IPersistFile`.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::Once;

use br_contracts::InstallLayout;
use windows::Win32::Foundation::{MAX_PATH, RPC_E_CHANGED_MODE, S_FALSE, S_OK};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoIncrementMTAUsage,
    CoInitializeEx, CoUninitialize, IPersistFile, STGM_READ,
};
use windows::Win32::UI::Shell::{IShellLinkW, SLGP_RAWPATH, ShellLink};
use windows::core::{Interface, PCWSTR};

use crate::InstallError;
use crate::ctx::Ctx;

pub const SHORTCUT_NAME: &str = "BetterRecall.lnk";

pub fn shortcut_path(ctx: &Ctx) -> PathBuf {
    ctx.start_menu_dir.join(SHORTCUT_NAME)
}

pub fn create_shortcut(ctx: &Ctx) -> Result<PathBuf, InstallError> {
    fs::create_dir_all(&ctx.start_menu_dir).map_err(|e| {
        InstallError::io(
            format!("creating Start menu folder {}", ctx.start_menu_dir.display()),
            e,
        )
    })?;

    let lnk_path = shortcut_path(ctx);
    let target = ctx.install_dir.join(InstallLayout::AGENT_EXE);
    let target_w = to_wide_nul(&target);
    let dir_w = to_wide_nul(&br_contracts::DataPaths::ensure_run_dir(&ctx.home));
    let desc_w: Vec<u16> = "BetterRecall".encode_utf16().chain(Some(0)).collect();
    let lnk_w = to_wide_nul(&lnk_path);

    let _com = ComGuard::init()?;
    // SAFETY: COM is initialized on this thread by _com and ShellLink is an in-proc COM class.
    let link: IShellLinkW = unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }
        .map_err(|e| InstallError::Other(format!("CoCreateInstance(ShellLink) failed: {e}")))?;

    // SAFETY: link is a valid IShellLinkW interface and all wide string buffers are NUL-terminated and alive across the calls.
    unsafe {
        link.SetPath(PCWSTR(target_w.as_ptr()))
            .map_err(|e| InstallError::Other(format!("IShellLinkW::SetPath failed: {e}")))?;
        link.SetWorkingDirectory(PCWSTR(dir_w.as_ptr()))
            .map_err(|e| {
                InstallError::Other(format!("IShellLinkW::SetWorkingDirectory failed: {e}"))
            })?;
        link.SetDescription(PCWSTR(desc_w.as_ptr()))
            .map_err(|e| InstallError::Other(format!("IShellLinkW::SetDescription failed: {e}")))?;
        link.SetIconLocation(PCWSTR(target_w.as_ptr()), 0)
            .map_err(|e| {
                InstallError::Other(format!("IShellLinkW::SetIconLocation failed: {e}"))
            })?;
    }

    let persist: IPersistFile = link
        .cast()
        .map_err(|e| InstallError::Other(format!("QueryInterface(IPersistFile) failed: {e}")))?;
    // SAFETY: persist is a valid IPersistFile interface and lnk_w is NUL-terminated UTF-16 alive across the call.
    unsafe {
        persist
            .Save(PCWSTR(lnk_w.as_ptr()), true)
            .map_err(|e| InstallError::Other(format!("IPersistFile::Save failed: {e}")))?;
    }

    Ok(lnk_path)
}

pub fn remove_shortcut(ctx: &Ctx) -> Result<(), InstallError> {
    let path = shortcut_path(ctx);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(InstallError::io(
            format!("removing shortcut {}", path.display()),
            e,
        )),
    }
}

pub fn read_shortcut_target(lnk_path: &Path) -> Result<PathBuf, InstallError> {
    let lnk_w = to_wide_nul(lnk_path);
    let _com = ComGuard::init()?;
    // SAFETY: COM is initialized on this thread by _com and ShellLink is an in-proc COM class.
    let link: IShellLinkW = unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }
        .map_err(|e| InstallError::Other(format!("CoCreateInstance(ShellLink) failed: {e}")))?;
    let persist: IPersistFile = link
        .cast()
        .map_err(|e| InstallError::Other(format!("QueryInterface(IPersistFile) failed: {e}")))?;
    // SAFETY: persist is a valid IPersistFile interface and lnk_w is NUL-terminated UTF-16 alive across the call.
    unsafe {
        persist
            .Load(PCWSTR(lnk_w.as_ptr()), STGM_READ)
            .map_err(|e| InstallError::Other(format!("IPersistFile::Load failed: {e}")))?;
    }
    let mut buf = vec![0u16; MAX_PATH as usize * 2];
    // SAFETY: link is loaded, buf is a writable UTF-16 slice, and the optional WIN32_FIND_DATAW pointer is null.
    unsafe {
        link.GetPath(&mut buf, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32)
            .map_err(|e| InstallError::Other(format!("IShellLinkW::GetPath failed: {e}")))?;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Ok(PathBuf::from(OsString::from_wide(&buf[..end])))
}

fn to_wide_nul(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn init() -> Result<Self, InstallError> {
        // LOCK: keeps COM open for the whole process. When the last thread closes COM while another one looks up a shell path, an Explorer DLL ends the process.
        static KEEP_COM: Once = Once::new();
        KEEP_COM.call_once(|| {
            // SAFETY: CoIncrementMTAUsage takes no input; its cookie is not given back on purpose.
            let _ = unsafe { CoIncrementMTAUsage() };
        });
        // SAFETY: CoInitializeEx takes no pointers and initializes COM in STA mode on this thread.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr == S_OK || hr == S_FALSE {
            Ok(Self { should_uninit: true })
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self {
                should_uninit: false,
            })
        } else {
            Err(InstallError::Other(format!(
                "CoInitializeEx failed: {hr:?}"
            )))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: should_uninit is true only when CoInitializeEx succeeded on this thread, balancing the refcount once.
            unsafe { CoUninitialize() };
        }
    }
}
