// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Atomic-style folder swap with retry and rollback so an install is never half-deleted.

use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use br_contracts::InstallLayout;
use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};

use crate::InstallError;
use crate::ctx::Ctx;
use crate::extract::Staged;
use crate::log::log_line;
use crate::rollback::{self, Kept};

pub const OLD_PREFIX: &str = ".BetterRecall.old-";

const RENAME_RETRIES: usize = 10;
const RENAME_DELAY: Duration = Duration::from_millis(250);
const REMOVE_RETRIES: usize = 20;
const REMOVE_DELAY: Duration = Duration::from_millis(250);

// LOCK: Caller must hold SETUP_LOCK and SETUP_MUTEX with running processes closed before swapping folders.
pub fn swap_into_place(ctx: &Ctx, staged: Staged) -> Result<(), InstallError> {
    let parent = ctx
        .install_dir
        .parent()
        .ok_or_else(|| InstallError::Other("install_dir has no parent directory".to_string()))?;

    let earlier = rollback::kept(&ctx.home, &ctx.install_dir);
    for dir in old_folders(parent) {
        if earlier.as_ref().is_none_or(|k| k.dir != dir) {
            remove_dir_logged(&dir, &ctx.home, "leftover old install folder");
        }
    }

    let old_dir = old_folder_path(parent);
    let new_version = &staged.manifest.version;
    let kept = match &earlier {
        _ if !ctx.keep_old => None,
        Some(k) => Some(Kept::new(k.old.clone(), new_version.clone(), k.dir.clone())),
        None => crate::read_install_marker(&ctx.install_dir)
            .filter(|m| m.version != *new_version && is_whole_install(&ctx.install_dir))
            .map(|m| Kept::new(m.version, new_version.clone(), old_dir.clone())),
    };
    let kept = kept.filter(|k| rollback::remember(&ctx.home, k));

    let moved_old = if ctx.install_dir.exists() {
        if let Err(e) = rename_with_retry(&ctx.install_dir, &old_dir) {
            log_line(
                &ctx.home,
                &format!(
                    "swap: failed to rename {} aside: {e}",
                    ctx.install_dir.display()
                ),
            );
            remove_dir_logged(&staged.dir, &ctx.home, "staging folder");
            return Err(InstallError::InUse {
                path: ctx.install_dir.clone(),
            });
        }
        Some(old_dir)
    } else {
        None
    };

    if let Err(e) = rename_with_retry(&staged.dir, &ctx.install_dir) {
        log_line(
            &ctx.home,
            &format!(
                "swap: failed to move staging folder into {}: {e}",
                ctx.install_dir.display()
            ),
        );
        if let Some(old_dir) = &moved_old
            && let Err(rb_err) = rename_with_retry(old_dir, &ctx.install_dir)
        {
            log_line(
                &ctx.home,
                &format!(
                    "swap: rollback failed moving {} back to {}: {rb_err}",
                    old_dir.display(),
                    ctx.install_dir.display()
                ),
            );
        }
        remove_dir_logged(&staged.dir, &ctx.home, "staging folder");
        return Err(InstallError::io(
            format!("moving staged install into {}", ctx.install_dir.display()),
            e,
        ));
    }

    match &kept {
        Some(k) => log_line(&ctx.home, &format!("swap: {} stays in {} until {} runs", k.old, k.dir.display(), k.new)),
        None => rollback::forget(&ctx.home),
    }
    for dir in moved_old.into_iter().chain(earlier.map(|k| k.dir)) {
        if kept.as_ref().is_some_and(|k| k.dir == dir) {
            continue;
        }
        if let Err(e) = remove_with_retry(&dir) {
            log_line(&ctx.home, &format!("cleanup: failed to remove old install folder {}: {e}", dir.display()));
            crate::install::schedule_old_folder_cleanup(ctx, &dir);
        }
    }

    Ok(())
}

pub(crate) fn flush_staged(ctx: &Ctx, staged: &Staged) {
    let started = Instant::now();
    let (count, failed) = flush_tree(&staged.dir);
    let ms = started.elapsed().as_millis();
    log_line(&ctx.home, &format!("install: {count} new files on disk after {ms} ms, {} not written through", failed.len()));
    if let Some(e) = failed.first() {
        log_line(&ctx.home, &format!("install: first file not written through: {e}"));
    }
}

fn flush_tree(dir: &Path) -> (usize, Vec<io::Error>) {
    let mut count = 0;
    let mut failed = Vec::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(d) = dirs.pop() {
        let entries = match fs::read_dir(&d) {
            Ok(entries) => entries,
            Err(e) => {
                failed.push(e);
                continue;
            }
        };
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                dirs.push(entry.path());
                continue;
            }
            match fs::OpenOptions::new().write(true).open(entry.path()).and_then(|f| f.sync_all()) {
                Ok(()) => count += 1,
                Err(e) => failed.push(e),
            }
        }
    }
    (count, failed)
}

pub(crate) fn rename_with_retry(from: &Path, to: &Path) -> io::Result<()> {
    for attempt in 0..RENAME_RETRIES {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(_) if attempt + 1 < RENAME_RETRIES => thread::sleep(RENAME_DELAY),
            Err(e) => return Err(e),
        }
    }
    unreachable!("RENAME_RETRIES > 0")
}

pub(crate) fn remove_with_retry(dir: &Path) -> io::Result<()> {
    for attempt in 0..REMOVE_RETRIES {
        match fs::remove_dir_all(dir) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound && !dir.exists() => return Ok(()),
            Err(_) if attempt + 1 < REMOVE_RETRIES => thread::sleep(REMOVE_DELAY),
            Err(e) => return Err(e),
        }
    }
    unreachable!("REMOVE_RETRIES > 0")
}

pub(crate) fn is_our_old_folder(name: &str) -> bool {
    name.strip_prefix(OLD_PREFIX)
        .is_some_and(|id| id.len() == 16 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

pub(crate) fn old_folder_path(parent: &Path) -> PathBuf {
    parent.join(format!("{OLD_PREFIX}{}", random_hex_16()))
}

// LOCK: Caller must hold SETUP_LOCK and SETUP_MUTEX, so a running Setup between its two renames is never disturbed.
pub(crate) fn restore_interrupted_swap(home: &Path, install_dir: &Path) -> bool {
    let missing = fs::symlink_metadata(install_dir).is_err_and(|e| e.kind() == io::ErrorKind::NotFound);
    let Some(parent) = install_dir.parent().filter(|_| missing) else {
        return false;
    };
    let whole: Vec<PathBuf> = match rollback::kept(home, install_dir) {
        Some(k) => vec![k.dir],
        None => old_folders(parent).into_iter().filter(|d| is_whole_install(d)).collect(),
    };
    let [old] = whole.as_slice() else {
        return false;
    };
    let result = rename_with_retry(old, install_dir);
    log_line(
        home,
        &format!("swap: an earlier Setup stopped halfway; putting {} back: {result:?}", old.display()),
    );
    result.is_ok()
}

pub(crate) fn is_whole_install(dir: &Path) -> bool {
    const MARKER_AND_SETUP: u64 = 2;
    fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir())
        && dir.join(InstallLayout::AGENT_EXE).is_file()
        && dir.join(crate::install::SETUP_EXE).is_file()
        && crate::read_install_marker(dir).is_some_and(|m| {
            let expected = m.file_count + MARKER_AND_SETUP;
            crate::ctx::count_files(dir, expected) >= expected
        })
}

pub(crate) fn old_folders(parent: &Path) -> Vec<PathBuf> {
    fs::read_dir(parent)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_str().is_some_and(is_our_old_folder))
        .map(|e| e.path())
        .collect()
}

pub(crate) fn sweep_old_folders(parent: &Path, home: &Path) {
    for dir in old_folders(parent) {
        remove_dir_logged(&dir, home, "leftover old install folder");
    }
}

fn remove_dir_logged(dir: &Path, home: &Path, label: &str) {
    if !dir.exists() {
        return;
    }
    if let Err(e) = fs::remove_dir_all(dir) {
        log_line(
            home,
            &format!("cleanup: failed to remove {label} {}: {e}", dir.display()),
        );
    }
}

fn random_hex_16() -> String {
    let mut bytes = [0u8; 8];
    // SAFETY: bytes is a valid mutable 8-byte buffer and None is valid with BCRYPT_USE_SYSTEM_PREFERRED_RNG.
    let status = unsafe { BCryptGenRandom(None, &mut bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    assert!(status.is_ok(), "BCryptGenRandom failed");
    let mut out = String::with_capacity(16);
    for b in bytes {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}
