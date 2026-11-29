// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Dynamic FFI bindings for `avif.dll`, `jxl.dll` + `jxl_threads.dll`, and `libSkiaSharp.dll`.

pub mod avif;
pub mod jxl;
pub mod skia;
pub mod vpl;

use std::path::PathBuf;

use br_core::native_dll::NugetNative;
use libloading::Library;

pub use avif::Avif;
pub use jxl::Jxl;
pub use skia::Skia;
pub use vpl::{MfxVariant, Vpl, VplApi};

/// Locates a native codec DLL bundled under `src\BetterRecall.Agent\native\` (`avif.dll`,
/// `jxl.dll`, `jxl_threads.dll`).
///
/// Release builds load only from the executable's own folder; debug builds (except when the exe
/// is staged as `BetterRecall.Agent.exe`) may also fall back to `BR_NATIVE_DIR` or the repo's
/// `src\BetterRecall.Agent\native\` folder.
pub fn find_agent_native_dll(file_name: &str) -> Option<PathBuf> {
    #[cfg(debug_assertions)]
    #[cfg(debug_assertions)]
    let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .map(|r| r.join("src").join("BetterRecall.Agent").join("native"));
    #[cfg(not(debug_assertions))]
    let repo: Option<PathBuf> = None;
    br_core::native_dll::find_native_dll(file_name, None, repo.as_deref())
}

/// Locates `libSkiaSharp.dll`.
///
/// Release builds load only from the executable's own folder; debug builds (except when the exe
/// is staged as `BetterRecall.Agent.exe`) may also fall back to `BR_NATIVE_DIR` or the NuGet
/// package cache (`%USERPROFILE%\.nuget\packages\skiasharp.nativeassets.win32\3.119.1\runtimes\win-x64\native\`).
pub fn find_skia_dll() -> Option<PathBuf> {
    br_core::native_dll::find_native_dll(
        "libSkiaSharp.dll",
        Some(NugetNative {
            package: "skiasharp.nativeassets.win32",
            pinned: "3.119.1",
        }),
        None,
    )
}

pub(crate) use br_core::native_dll::load_native_library;

pub(crate) fn resolve_sym<T: Copy>(lib: &Library, name: &[u8]) -> Result<T, String> {
    // SAFETY: Caller supplies the exact C function pointer type for the exported symbol.
    unsafe {
        lib.get::<T>(name)
            .map(|s| *s)
            .map_err(|e| format!("missing export {}: {e}", String::from_utf8_lossy(name)))
    }
}
