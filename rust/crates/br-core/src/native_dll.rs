// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Locating and loading bundled native DLLs (exe folder only in release builds).

use std::path::{Path, PathBuf};

use libloading::Library;
use libloading::os::windows::Library as WinLibrary;
use windows::Win32::System::LibraryLoader::{
    LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
};

/// Debug-only NuGet cache fallback: `%USERPROFILE%\.nuget\packages\<package>\<pinned>\runtimes\win-x64\native\`.
#[derive(Debug, Clone, Copy)]
pub struct NugetNative {
    pub package: &'static str,
    pub pinned: &'static str,
}

/// Release: `<exe dir>\<file_name>` only. Debug (unless the exe is staged as `BetterRecall.Agent.exe`):
/// then `BR_NATIVE_DIR`, then `nuget` (pinned, then newest version), then `repo_native_dir`.
#[cfg_attr(not(debug_assertions), allow(unused_variables))]
pub fn find_native_dll(
    file_name: &str,
    nuget: Option<NugetNative>,
    repo_native_dir: Option<&Path>,
) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let exe_dir = exe.parent()?;
    let local = exe_dir.join(file_name);
    if local.is_file() {
        return Some(local);
    }

    #[cfg(not(debug_assertions))]
    {
        None
    }

    #[cfg(debug_assertions)]
    {
        if exe
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("BetterRecall.Agent.exe"))
        {
            return None;
        }
        if let Some(dir) = std::env::var_os("BR_NATIVE_DIR") {
            let p = PathBuf::from(dir).join(file_name);
            if p.is_file() {
                return Some(p);
            }
        }
        if let Some(n) = nuget
            && let Some(profile) = std::env::var_os("USERPROFILE")
        {
            let pkg_root = PathBuf::from(profile)
                .join(".nuget")
                .join("packages")
                .join(n.package);
            let pinned = pkg_root
                .join(n.pinned)
                .join("runtimes")
                .join("win-x64")
                .join("native")
                .join(file_name);
            if pinned.is_file() {
                return Some(pinned);
            }
            if let Ok(entries) = std::fs::read_dir(&pkg_root) {
                let mut dirs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
                dirs.sort();
                for ver in dirs.into_iter().rev() {
                    let cand = ver
                        .join("runtimes")
                        .join("win-x64")
                        .join("native")
                        .join(file_name);
                    if cand.is_file() {
                        return Some(cand);
                    }
                }
            }
        }
        if let Some(dir) = repo_native_dir {
            let p = dir.join(file_name);
            if p.is_file() {
                return Some(p);
            }
        }
        None
    }
}

pub fn load_native_library(path: &Path) -> Result<Library, libloading::Error> {
    let flags = LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR.0 | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS.0;
    // SAFETY: Loading a native DLL with explicit search flags (DLL load dir + default dirs).
    let win_lib = unsafe { WinLibrary::load_with_flags(path, flags) }?;
    Ok(win_lib.into())
}
