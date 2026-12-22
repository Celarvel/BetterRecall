// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Verified payload extraction into a per-PID staging folder with cleanup on failure.

use std::fs::{self, File};
use std::io::{self, Read};
use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

use br_contracts::InstallLayout;
use windows::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
use windows::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetVolumeNameForVolumeMountPointW, GetVolumePathNameW,
};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::core::PCWSTR;
use zip::ZipArchive;

use crate::InstallError;
use crate::ctx::Ctx;
use crate::log::log_line;
use crate::payload::{
    SETUP_JSON, SetupManifest, Trailer, open_payload_reader, read_setup_manifest, verify,
};
use crate::progress::{NoProgress, Progress, Step};

pub const STAGING_PREFIX: &str = ".BetterRecall.staging-";

pub const INSTALL_MARKER: &str = br_contracts::InstallLayout::INSTALL_MARKER;

#[derive(Debug, Clone)]
pub struct Staged {
    pub dir: PathBuf,
    pub manifest: SetupManifest,
    pub sha256_hex: String,
    pub file_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallMarker {
    pub version: String,
    pub sha256_hex: String,
    pub file_count: u64,
}

pub fn read_install_marker(install_dir: &Path) -> Option<InstallMarker> {
    let text = fs::read_to_string(install_dir.join(INSTALL_MARKER)).ok()?;
    let mut lines = text.lines();
    let version = lines.next()?.trim().to_string();
    let sha256_hex = lines.next()?.trim().to_string();
    let file_count: u64 = lines.next()?.trim().parse().ok()?;
    if version.is_empty() || sha256_hex.is_empty() {
        return None;
    }
    Some(InstallMarker {
        version,
        sha256_hex,
        file_count,
    })
}

fn nearest_existing(path: &Path) -> PathBuf {
    let mut cur = Some(path);
    loop {
        match cur {
            Some(p) if p.exists() => return p.to_path_buf(),
            Some(p) => cur = p.parent(),
            None => return path.to_path_buf(),
        }
    }
}

fn wide_to_string_z(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

fn volume_key(path: &Path) -> String {
    let existing = nearest_existing(path);
    let wide: Vec<u16> = existing.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut mount_buf = vec![0u16; 1024];
    // SAFETY: wide is a NUL-terminated UTF-16 path and mount_buf is a valid writable UTF-16 buffer.
    if unsafe { GetVolumePathNameW(PCWSTR(wide.as_ptr()), &mut mount_buf) }.is_ok() {
        let mut vol_buf = vec![0u16; 128];
        // SAFETY: mount_buf is NUL-terminated by GetVolumePathNameW and vol_buf is a valid writable UTF-16 buffer.
        if unsafe { GetVolumeNameForVolumeMountPointW(PCWSTR(mount_buf.as_ptr()), &mut vol_buf) }
            .is_ok()
        {
            return wide_to_string_z(&vol_buf).to_ascii_lowercase();
        }
        return wide_to_string_z(&mount_buf).to_ascii_lowercase();
    }
    let real = InstallLayout::real_path(path);
    real.components()
        .next()
        .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

pub(crate) fn same_volume(a: &Path, b: &Path) -> bool {
    volume_key(a) == volume_key(b)
}

pub(crate) fn check_free_space(
    home: &Path,
    target_dir: &Path,
    needed: u64,
    available: u64,
) -> Result<(), InstallError> {
    if available < needed {
        let drive = target_dir
            .components()
            .next()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .unwrap_or_else(|| target_dir.display().to_string());
        log_line(
            home,
            &format!(
                "not enough disk space on drive {drive}: needed {needed} bytes, available {available} bytes"
            ),
        );
        return Err(InstallError::NotEnoughSpace { needed, available });
    }
    Ok(())
}

pub fn available_disk_space(path: &Path) -> Result<u64, InstallError> {
    let existing = nearest_existing(path);
    let wide: Vec<u16> = existing.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut free_available = 0u64;
    // SAFETY: wide is a NUL-terminated UTF-16 path alive across the call and free_available is a valid out-pointer.
    unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR(wide.as_ptr()),
            Some(&mut free_available),
            None,
            None,
        )
    }
    .map_err(|e| {
        InstallError::io(
            format!("checking free disk space for {}", existing.display()),
            io::Error::from_raw_os_error(e.code().0),
        )
    })?;
    Ok(free_available)
}

pub fn extract_to_staging(
    ctx: &Ctx,
    exe: &Path,
    trailer: &Trailer,
) -> Result<Staged, InstallError> {
    extract_to_staging_with_progress(ctx, exe, trailer, available_disk_space, &NoProgress)
}

pub fn extract_to_staging_with_space<F>(
    ctx: &Ctx,
    exe: &Path,
    trailer: &Trailer,
    free_space: F,
) -> Result<Staged, InstallError>
where
    F: FnOnce(&Path) -> Result<u64, InstallError>,
{
    extract_to_staging_with_progress(ctx, exe, trailer, free_space, &NoProgress)
}

pub fn extract_to_staging_with_progress<F>(
    ctx: &Ctx,
    exe: &Path,
    trailer: &Trailer,
    free_space: F,
    progress: &dyn Progress,
) -> Result<Staged, InstallError>
where
    F: FnOnce(&Path) -> Result<u64, InstallError>,
{
    extract_to_staging_with_progress_and_extra(ctx, exe, trailer, 0, free_space, progress)
}

pub(crate) fn extract_to_staging_with_progress_and_extra<F>(
    ctx: &Ctx,
    exe: &Path,
    trailer: &Trailer,
    extra_bytes: u64,
    free_space: F,
    progress: &dyn Progress,
) -> Result<Staged, InstallError>
where
    F: FnOnce(&Path) -> Result<u64, InstallError>,
{
    extract_to_staging_with_progress_and_spaces(
        ctx,
        exe,
        trailer,
        extra_bytes,
        None,
        free_space,
        available_disk_space,
        progress,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn extract_to_staging_with_progress_and_spaces<F, M>(
    ctx: &Ctx,
    exe: &Path,
    trailer: &Trailer,
    extra_bytes: u64,
    models_dir: Option<&Path>,
    free_space: F,
    model_free_space: M,
    progress: &dyn Progress,
) -> Result<Staged, InstallError>
where
    F: FnOnce(&Path) -> Result<u64, InstallError>,
    M: FnOnce(&Path) -> Result<u64, InstallError>,
{
    if progress.cancelled() {
        return Err(InstallError::Cancelled);
    }
    verify(exe, trailer)?;
    if progress.cancelled() {
        return Err(InstallError::Cancelled);
    }
    let manifest = read_setup_manifest(exe, trailer)?;

    let parent = ctx
        .install_dir
        .parent()
        .ok_or_else(|| InstallError::Other("install_dir has no parent directory".to_string()))?;
    fs::create_dir_all(parent).map_err(|e| {
        InstallError::io(
            format!("creating parent folder {}", parent.display()),
            e,
        )
    })?;

    let app_needed = manifest.bytes.saturating_add(manifest.bytes.div_ceil(10));
    let separate_model_vol =
        extra_bytes > 0 && models_dir.is_some_and(|m| !same_volume(parent, m));
    let parent_needed = if separate_model_vol {
        app_needed
    } else {
        app_needed.saturating_add(extra_bytes)
    };
    let available = free_space(parent)?;
    check_free_space(&ctx.home, parent, parent_needed, available)?;
    if separate_model_vol && let Some(mdir) = models_dir {
        let model_avail = model_free_space(mdir)?;
        check_free_space(&ctx.home, mdir, extra_bytes, model_avail)?;
    }

    sweep_stale_staging(parent, &ctx.home);

    let pid = std::process::id();
    let staging_dir = parent.join(format!("{STAGING_PREFIX}{pid}"));
    if staging_dir.exists() {
        fs::remove_dir_all(&staging_dir).map_err(|e| {
            InstallError::io(
                format!("removing leftover staging folder {}", staging_dir.display()),
                e,
            )
        })?;
    }
    fs::create_dir(&staging_dir).map_err(|e| {
        InstallError::io(
            format!("creating staging folder {}", staging_dir.display()),
            e,
        )
    })?;

    let mut guard = StagingGuard::new(&staging_dir, &ctx.home);

    progress.step(Step::Extracting);
    let sha256_hex = trailer.sha256_hex();
    let installed = ctx.install_dir.is_dir().then_some(ctx.install_dir.as_path());
    let (extracted_files, kept_files) =
        extract_entries(exe, trailer, &staging_dir, installed, progress)?;
    if installed.is_some() {
        log_line(
            &ctx.home,
            &format!("extract: {kept_files} of {extracted_files} app files unchanged, kept"),
        );
    }

    let marker_content = format!("{}\n{}\n{}\n", manifest.version, sha256_hex, extracted_files);
    fs::write(staging_dir.join(INSTALL_MARKER), marker_content).map_err(|e| {
        InstallError::io(
            format!("writing {INSTALL_MARKER} marker in staging folder"),
            e,
        )
    })?;

    guard.keep = true;
    Ok(Staged {
        dir: staging_dir,
        manifest,
        sha256_hex,
        file_count: extracted_files,
    })
}

fn extract_entries(
    exe: &Path,
    trailer: &Trailer,
    staging_dir: &Path,
    installed: Option<&Path>,
    progress: &dyn Progress,
) -> Result<(u64, u64), InstallError> {
    let reader = open_payload_reader(exe, trailer)?;
    let mut archive = ZipArchive::new(reader)
        .map_err(|e| InstallError::Payload(format!("invalid payload zip: {e}")))?;

    let mut total_bytes = 0u64;
    for i in 0..archive.len() {
        let entry = archive
            .by_index(i)
            .map_err(|e| InstallError::Payload(format!("reading zip entry {i}: {e}")))?;
        if entry.is_dir() || entry.name() == SETUP_JSON {
            continue;
        }
        total_bytes = total_bytes.saturating_add(entry.size());
    }

    if total_bytes > 0 {
        progress.bytes(0, total_bytes);
    }

    let mut file_count = 0u64;
    let mut kept_count = 0u64;
    let mut done_bytes = 0u64;
    for i in 0..archive.len() {
        if progress.cancelled() {
            return Err(InstallError::Cancelled);
        }
        let mut entry = archive
            .by_index(i)
            .map_err(|e| InstallError::Payload(format!("reading zip entry {i}: {e}")))?;

        if entry.is_symlink() {
            return Err(InstallError::Payload(format!(
                "zip entry '{}' is a symlink",
                entry.name()
            )));
        }

        let rel = safe_relative_path(entry.name(), entry.enclosed_name())?;
        if rel.as_os_str().is_empty() {
            continue;
        }
        if entry.is_dir() {
            let dest_dir = staging_dir.join(&rel);
            fs::create_dir_all(&dest_dir).map_err(|e| {
                InstallError::io(format!("creating directory {}", dest_dir.display()), e)
            })?;
            continue;
        }
        if rel == Path::new(SETUP_JSON) {
            continue;
        }

        let entry_size = entry.size();
        let dest = staging_dir.join(&rel);
        if let Some(p) = dest.parent() {
            fs::create_dir_all(p)
                .map_err(|e| InstallError::io(format!("creating directory {}", p.display()), e))?;
        }
        if let Some(old) = installed.map(|dir| dir.join(&rel))
            && fs::symlink_metadata(&old).is_ok_and(|m| m.is_file() && m.len() == entry_size)
        {
            let same = same_content(&mut entry, &old).unwrap_or(false);
            if same && fs::hard_link(&old, &dest).is_ok() {
                file_count += 1;
                kept_count += 1;
                done_bytes = done_bytes.saturating_add(entry_size);
                if entry_size > 0 && done_bytes < total_bytes {
                    progress.bytes(done_bytes, total_bytes);
                }
                continue;
            }
            drop(entry);
            entry = archive
                .by_index(i)
                .map_err(|e| InstallError::Payload(format!("reading zip entry {i}: {e}")))?;
        }
        let mut out = File::create(&dest)
            .map_err(|e| InstallError::io(format!("creating {}", dest.display()), e))?;
        io::copy(&mut entry, &mut out)
            .map_err(|e| InstallError::io(format!("extracting {}", dest.display()), e))?;
        file_count += 1;
        done_bytes = done_bytes.saturating_add(entry_size);
        if entry_size > 0 && done_bytes < total_bytes {
            progress.bytes(done_bytes, total_bytes);
        }
    }

    if progress.cancelled() {
        return Err(InstallError::Cancelled);
    }
    progress.bytes(total_bytes, total_bytes);
    Ok((file_count, kept_count))
}

fn same_content(incoming: &mut impl Read, installed: &Path) -> io::Result<bool> {
    let mut old = File::open(installed)?;
    let mut a = vec![0u8; 64 * 1024];
    let mut b = vec![0u8; 64 * 1024];
    loop {
        let n = read_full(incoming, &mut a)?;
        let m = read_full(&mut old, &mut b)?;
        if n != m || a[..n] != b[..m] {
            return Ok(false);
        }
        if n == 0 {
            return Ok(true);
        }
    }
}

fn read_full(r: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match r.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

fn safe_relative_path(raw: &str, enclosed: Option<PathBuf>) -> Result<PathBuf, InstallError> {
    if raw.contains('\0')
        || raw.starts_with('/')
        || raw.starts_with('\\')
        || raw.as_bytes().get(1) == Some(&b':')
    {
        return Err(InstallError::Payload(format!(
            "unsafe zip entry path: '{raw}'"
        )));
    }
    for segment in raw.split(['/', '\\']) {
        if segment == ".." {
            return Err(InstallError::Payload(format!(
                "zip entry escapes staging folder: '{raw}'"
            )));
        }
    }
    let rel = enclosed
        .ok_or_else(|| InstallError::Payload(format!("unsafe zip entry path: '{raw}'")))?;
    if rel.is_absolute() {
        return Err(InstallError::Payload(format!(
            "absolute zip entry path: '{raw}'"
        )));
    }
    for comp in rel.components() {
        if !matches!(comp, Component::Normal(_)) {
            return Err(InstallError::Payload(format!(
                "unsafe path component in zip entry: '{raw}'"
            )));
        }
    }
    Ok(rel)
}

pub(crate) fn sweep_stale_staging(parent: &Path, home: &Path) {
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    let my_pid = std::process::id();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let Some(pid_str) = name_str.strip_prefix(STAGING_PREFIX) else {
            continue;
        };
        let Ok(pid) = pid_str.parse::<u32>() else {
            continue;
        };
        if pid == my_pid || is_process_alive(pid) {
            continue;
        }
        if let Err(e) = fs::remove_dir_all(entry.path()) {
            log_line(
                home,
                &format!(
                    "failed to remove stale staging folder {}: {e}",
                    entry.path().display()
                ),
            );
        }
    }
}

fn is_process_alive(pid: u32) -> bool {
    if pid == 0 {
        return true;
    }
    // SAFETY: OpenProcess takes plain integer flags and a pid and returns a new owned handle on success.
    let Ok(handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
        return false;
    };
    let mut exit_code = 0u32;
    // SAFETY: handle is an open process handle with PROCESS_QUERY_LIMITED_INFORMATION and exit_code is a valid out-pointer.
    let ok = unsafe { GetExitCodeProcess(handle, &mut exit_code) }.is_ok();
    // SAFETY: handle is owned by this function and closed once before returning.
    unsafe {
        let _ = CloseHandle(handle);
    }
    ok && exit_code == STILL_ACTIVE.0 as u32
}

pub(crate) struct StagingGuard {
    dir: PathBuf,
    home: PathBuf,
    keep: bool,
}

impl StagingGuard {
    pub(crate) fn new(dir: &Path, home: &Path) -> Self {
        Self {
            dir: dir.to_path_buf(),
            home: home.to_path_buf(),
            keep: false,
        }
    }
}

impl Drop for StagingGuard {
    fn drop(&mut self) {
        if !self.keep
            && self.dir.exists()
            && let Err(e) = fs::remove_dir_all(&self.dir)
        {
            log_line(
                &self.home,
                &format!(
                    "cleanup: failed to remove staging folder {}: {e}",
                    self.dir.display()
                ),
            );
        }
    }
}
