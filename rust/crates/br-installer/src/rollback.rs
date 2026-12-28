// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Keeps the old program folder until a silently installed version runs, and puts it back if that version does not start.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use br_contracts::{DataPaths, atomic_file};
use serde::{Deserialize, Serialize};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};

use crate::InstallError;
use crate::ctx::Ctx;
use crate::error::exit_code;
use crate::extract::{STAGING_PREFIX, read_install_marker};
use crate::install::{acquire_setup_mutex, compare_versions, start_agent, start_ui, verify_relay_with};
use crate::log::log_line;
use crate::running::{close_running_report, end_all_in, normalized_dir_prefix, path_is_under_prefix};
use crate::swap::{is_our_old_folder, is_whole_install, remove_with_retry, rename_with_retry};
use crate::{registry, shims};

const RECORD: &str = "kept-program.json";
const MUTEX_WAIT: Duration = Duration::from_secs(10);
const AWAY_FOR: Duration = Duration::from_secs(5 * 60);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Kept {
    pub old: String,
    pub new: String,
    folder: String,
    #[serde(skip)]
    pub dir: PathBuf,
}

impl Kept {
    pub(crate) fn new(old: String, new: String, dir: PathBuf) -> Self {
        let folder = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        Self { old, new, folder, dir }
    }
}

fn record_path(home: &Path) -> PathBuf {
    DataPaths::updates_dir(home).join(RECORD)
}

pub fn kept(home: &Path, install_dir: &Path) -> Option<Kept> {
    let mut k: Kept = serde_json::from_str(&fs::read_to_string(record_path(home)).ok()?).ok()?;
    if !is_our_old_folder(&k.folder) {
        return None;
    }
    k.dir = install_dir.parent()?.join(&k.folder);
    is_whole_install(&k.dir).then_some(k)
}

pub(crate) fn remember(home: &Path, kept: &Kept) -> bool {
    let written = serde_json::to_vec(kept)
        .map_err(std::io::Error::other)
        .and_then(|json| atomic_file::write(&record_path(home), &json));
    if let Err(e) = &written {
        log_line(home, &format!("swap: the old version cannot be kept, its record was not written: {e}"));
    }
    written.is_ok()
}

pub(crate) fn forget(home: &Path) {
    let _ = fs::remove_file(record_path(home));
}

// LOCK: Caller must hold SETUP_LOCK.
pub(crate) fn drop_kept(ctx: &Ctx, kept: &Kept) {
    forget(&ctx.home);
    log_line(&ctx.home, &format!("update {}: it runs; removing {}", kept.new, kept.old));
    if let Err(e) = remove_with_retry(&kept.dir) {
        log_line(&ctx.home, &format!("cleanup: failed to remove old install folder {}: {e}", kept.dir.display()));
        crate::install::schedule_old_folder_cleanup(ctx, &kept.dir);
    }
}

pub(crate) fn restore_registration(ctx: &Ctx, version: &str) {
    if let Err(e) = registry::register(ctx, version) {
        log_line(&ctx.home, &format!("put back {version}: registration: {e}"));
    }
    if let Err(e) = shims::place_relay_and_shim(ctx) {
        log_line(&ctx.home, &format!("put back {version}: MCP relay: {e}"));
    }
    verify_relay_with(ctx);
}

// LOCK: Caller must hold SETUP_LOCK. The report is written before the folders move, so the old agent finds it even if Setup is killed here.
pub fn put_back(ctx: &Ctx, kept: &Kept) -> Result<(), InstallError> {
    let parent = ctx
        .install_dir
        .parent()
        .ok_or_else(|| InstallError::Other("install_dir has no parent directory".to_string()))?;
    log_line(&ctx.home, &format!("update {}: putting {} back", kept.new, kept.old));
    let started = Instant::now();
    let mutex = loop {
        match acquire_setup_mutex(&ctx.home) {
            Ok(m) => break m,
            Err(e) if started.elapsed() >= MUTEX_WAIT => return Err(e),
            Err(_) => std::thread::sleep(Duration::from_millis(500)),
        }
    };
    crate::install::report_last_install(&ctx.home, &kept.new, exit_code::PUT_BACK);
    let closed = close_running_report(ctx)?;
    end_all_in(&ctx.install_dir, &ctx.home);

    let aside = parent.join(format!("{STAGING_PREFIX}{}", std::process::id()));
    if ctx.install_dir.exists() {
        rename_with_retry(&ctx.install_dir, &aside).map_err(|_| InstallError::InUse { path: ctx.install_dir.clone() })?;
    }
    if let Err(e) = rename_with_retry(&kept.dir, &ctx.install_dir) {
        let undone = rename_with_retry(&aside, &ctx.install_dir);
        log_line(&ctx.home, &format!("put back {}: the new folder returns: {undone:?}", kept.old));
        return Err(InstallError::io(format!("moving {} back", kept.dir.display()), e));
    }
    forget(&ctx.home);
    restore_registration(ctx, &kept.old);
    if let Err(e) = start_agent(ctx) {
        log_line(&ctx.home, &format!("put back {}: {e}", kept.old));
    } else if closed.ui_visible {
        start_ui(ctx);
    }
    drop(mutex);
    if let Err(e) = remove_with_retry(&aside) {
        log_line(&ctx.home, &format!("cleanup: {} stays until the next Setup: {e}", aside.display()));
    }
    Ok(())
}

fn last_install(home: &Path) -> Option<(String, i64)> {
    let raw = fs::read_to_string(DataPaths::updates_dir(home).join("last-install.json")).ok()?;
    let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
    Some((v.get("version")?.as_str()?.to_string(), v.get("exitCode")?.as_i64()?))
}

pub fn app_tells_it(home: &Path, new: &str) -> bool {
    fs::read_to_string(DataPaths::updates_dir(home).join("state.json"))
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .is_some_and(|v| v.get("putBackVersion").and_then(|p| p.as_str()) == Some(new))
}

// PRIVACY: apps before 0.8.0 do not know that a version was put back and start it again every night. They pass no /AUTO, so a run from the updates folder while nobody is at the PC counts as theirs; the user's own click never does.
pub fn is_repeat_by_old_app(ctx: &Ctx, exe: &Path, version: &str, auto: bool, idle: Duration) -> bool {
    !auto
        && idle >= AWAY_FOR
        && path_is_under_prefix(exe, &normalized_dir_prefix(&DataPaths::updates_dir(&ctx.home)))
        && last_install(&ctx.home) == Some((version.to_string(), i64::from(exit_code::PUT_BACK)))
        && read_install_marker(&ctx.install_dir)
            .is_some_and(|m| compare_versions(&m.version, version) == std::cmp::Ordering::Less)
}

pub fn idle_time() -> Duration {
    let mut info = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    // SAFETY: info is a valid LASTINPUTINFO with cbSize set; GetTickCount takes no arguments.
    unsafe {
        if !GetLastInputInfo(&mut info).as_bool() {
            return Duration::ZERO;
        }
        Duration::from_millis(u64::from(GetTickCount().wrapping_sub(info.dwTime)))
    }
}
