// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Backups of the whole history in one encrypted .brarchive file.

pub mod container;
pub mod restore;
pub mod service;
pub mod state;
pub mod target;

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use br_contracts::backup::BACKUP_EXTENSION;
use br_contracts::{DataPaths, Settings};
use chrono::{DateTime, Local, Utc};
use thiserror::Error;
use zeroize::Zeroizing;

use crate::crypto::{CryptoError, KeyVault};
use crate::log::Log;
use crate::store::export_journal::ExportJournal;
use crate::store::snapshot::open_shared;
use crate::store::{EncryptedStore, StoreError};
use crate::win32;
use target::at_target;
use container::{ArchiveReader, ArchiveWriter, CHUNK_BYTES, Entry, Index, MasterKey, Packing, Secret};

pub const GIB: u64 = 1 << 30;

#[derive(Debug, Error)]
pub enum BackupError {
    #[error("This is not a BetterRecall backup, or its first part is damaged.")]
    NotABackup,
    #[error("This backup was made by a newer version of BetterRecall. Update first.")]
    Newer,
    #[error("This backup is incomplete.")]
    Incomplete,
    #[error("This backup is damaged.")]
    Damaged,
    #[error("This backup has database parts that BetterRecall does not make, so it is not restored.")]
    Foreign,
    #[error("The password is wrong.")]
    WrongPassword,
    #[error("Enter the passphrase of the earlier history.")]
    PassphraseMissing,
    #[error("The passphrase of the earlier history is wrong.")]
    WrongPassphrase,
    #[error("This backup asks for more than BetterRecall allows.")]
    AsksTooMuch,
    #[error("There is not enough free memory. Close other programs and try again.")]
    LowMemory,
    #[error("There is not enough free space.")]
    NoSpace { needed: u64 },
    #[error("The backup folder was not found.")]
    FolderMissing,
    #[error("Stopped.")]
    Cancelled,
    #[error("Stopped, because the history was deleted from or cleaned up.")]
    HistoryChanged,
    #[error("The history is busy. Try again in a few minutes.")]
    Busy,
    #[error("The backup took too long. Choose a folder on a faster drive.")]
    TooSlow,
    #[error("The automatic backup was stopped several times. It is tried again every hour.")]
    StoppedOften,
    #[error("The backup folder does not answer.")]
    NoAnswer,
    #[error("Too many wrong passwords. Try again in {0} seconds.")]
    Wait(i32),
    #[error("{0}")]
    Refused(&'static str),
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("{0}")]
    Internal(String),
}

impl BackupError {
    pub fn shown(&self) -> String {
        match self {
            Self::Io(e) if e.kind() == io::ErrorKind::StorageFull => "There is not enough free space.".to_string(),
            Self::Io(e) if e.kind() == io::ErrorKind::PermissionDenied => "Windows does not allow access to the file or folder.".to_string(),
            Self::Io(_) => "The file could not be read or written.".to_string(),
            Self::Internal(_) => "Something went wrong. The log has the details.".to_string(),
            e => e.to_string(),
        }
    }
}

impl From<StoreError> for BackupError {
    fn from(e: StoreError) -> Self {
        match e {
            StoreError::BackupBusy => Self::Busy,
            StoreError::NewerIndex { .. } => Self::Newer,
            e if e.is_busy() => Self::Busy,
            StoreError::Io(e) => Self::Io(e),
            StoreError::Disposed | StoreError::NotOpen => Self::Busy,
            e => Self::Internal(e.to_string()),
        }
    }
}

impl From<CryptoError> for BackupError {
    fn from(e: CryptoError) -> Self {
        match e {
            CryptoError::Io(e) => Self::Io(e),
            e => Self::Internal(e.to_string()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Writing,
    Checking,
}

pub struct Job<'a> {
    pub home: &'a Path,
    pub store: &'a EncryptedStore,
    pub keys: &'a KeyVault,
    pub settings: &'a Settings,
    pub master: &'a MasterKey,
    pub folder: &'a Path,
    pub automatic: bool,
    pub app_version: &'a str,
    pub now: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct Made {
    pub path: PathBuf,
    pub bytes: u64,
    pub months_left_out: usize,
}

// PRIVACY: a fixed list: files that only this PC can open (key wraps, API keys, tokens) and models, caches and logs never go into a backup.
const SMALL_FILES: [&str; 4] = [
    "settings.json",
    "gate/rules.toml",
    "keys/recovery.bin",
    "keys/unlock.bin",
];

// PRIVACY: names in an archive are looked up in this fixed set and never used as paths, so no name can point outside the restore folder.
pub(crate) fn known_name(name: &str) -> bool {
    if name == "store.db" || SMALL_FILES.contains(&name) {
        return true;
    }
    if let Some(month) = name.strip_prefix("keyframes/").and_then(|n| n.strip_suffix(".db")) {
        let b = month.as_bytes();
        return b.len() == 7
            && b[4] == b'-'
            && b.iter().enumerate().all(|(i, c)| i == 4 || c.is_ascii_digit());
    }
    name.strip_prefix("replays/").is_some_and(replay_name)
}

fn replay_name(name: &str) -> bool {
    DataPaths::is_replay_file_name(name) && !name.to_ascii_lowercase().ends_with(".partial")
}

fn small_file(home: &Path, name: &str) -> PathBuf {
    name.split('/').fold(home.to_path_buf(), |p, part| p.join(part))
}

struct Small {
    entry: Entry,
    data: Zeroizing<Vec<u8>>,
}

fn pack_small(home: &Path) -> Result<Vec<Small>, BackupError> {
    let mut out = Vec::new();
    for name in SMALL_FILES {
        let raw = match fs::read(small_file(home, name)) {
            Ok(b) => Zeroizing::new(b),
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        if raw.len() as u64 > container::MAX_SMALL_BYTES {
            return Err(BackupError::Internal(format!("{name} is too large")));
        }
        let mut z = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::best());
        z.write_all(&raw)?;
        let packed = Zeroizing::new(z.finish()?);
        let size = raw.len() as u64;
        let (packing, data) =
            if packed.len() < raw.len() { (Packing::Deflate, packed) } else { (Packing::None, raw) };
        out.push(Small {
            entry: Entry { name: name.to_string(), packing, stored: data.len() as u64, size },
            data,
        });
    }
    Ok(out)
}

fn saved_replays(home: &Path) -> Result<Vec<(String, File, u64)>, BackupError> {
    let dir = DataPaths::replays_dir(home);
    let mut out = Vec::new();
    let entries = match fs::read_dir(&dir) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(e.into()),
    };
    for e in entries {
        let e = e?;
        let name = e.file_name().to_string_lossy().into_owned();
        if !replay_name(&name) || !e.file_type()?.is_file() {
            continue;
        }
        match open_shared(&e.path()) {
            Ok(f) => {
                let len = f.metadata()?.len();
                out.push((format!("replays/{name}"), f, len));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

pub fn file_name(now: DateTime<Utc>, automatic: bool) -> String {
    let kind = if automatic { " automatic" } else { "" };
    format!("BetterRecall {}{kind}.{}", now.with_timezone(&Local).format("%Y-%m-%d %H%M%S"), container::EXTENSION)
}

// PRIVACY: below the free space that storage.minFreeGb asks for, the app deletes old captures; a backup on the same drive must never cause that.
fn reserve(home: &Path, folder: &Path, settings: &Settings) -> u64 {
    let same = matches!(
        (win32::local_volume_serial(home), win32::local_volume_serial(folder)),
        (Some(a), Some(b)) if a == b
    );
    if same { (settings.storage.min_free_gb.max(0) as u64 + 1) * GIB } else { 64 << 20 }
}

fn copy_into(w: &mut ArchiveWriter, read: &mut dyn FnMut(&mut [u8]) -> Result<(), BackupError>, len: u64, step: &mut dyn FnMut(u64) -> Result<(), BackupError>) -> Result<(), BackupError> {
    let mut buf = vec![0u8; CHUNK_BYTES];
    let mut left = len;
    while left > 0 {
        let n = left.min(buf.len() as u64) as usize;
        read(&mut buf[..n])?;
        w.write(&buf[..n])?;
        left -= n as u64;
        step(n as u64)?;
    }
    Ok(())
}

struct Partial<'a> {
    home: &'a Path,
    path: PathBuf,
}

impl Partial<'_> {
    fn delete(&self) {
        match at_target(|| fs::remove_file(&self.path)) {
            Ok(()) => ExportJournal::forget(Some(self.home), &self.path),
            // PRIVACY: with the drive gone the file is not found either, but it is still there. It stays listed until its folder is back.
            Err(e) if e.kind() == io::ErrorKind::NotFound && at_target(|| self.path.parent().is_some_and(Path::is_dir)) => {
                ExportJournal::forget(Some(self.home), &self.path);
            }
            Err(e) => Log::warn_err("backup: the unfinished file could not be deleted, tried again before the next backup and at the next start", &e.to_string()),
        }
    }
}

impl Drop for Partial<'_> {
    fn drop(&mut self) {
        if !self.path.as_os_str().is_empty() {
            self.delete();
        }
    }
}

struct Listening<'a>(&'a EncryptedStore, u64);

impl Drop for Listening<'_> {
    fn drop(&mut self) {
        self.0.remove_purged_listener(self.1);
    }
}

// PRIVACY: a delete by the user ends the backup in every phase until the file has its final name, so nothing deleted a moment ago gets into a new backup.
pub fn create(
    job: &Job<'_>,
    stop: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(Step, u64, u64),
) -> Result<Made, BackupError> {
    let deleted = Arc::new(AtomicBool::new(false));
    let seen = deleted.clone();
    let end = job.store.snapshot_ender();
    let _listening = Listening(
        job.store,
        job.store.on_purged(move |n| {
            if n.by_user() {
                seen.store(true, Ordering::Release);
                end();
            }
        }),
    );
    match create_inner(job, &|| stop() || deleted.load(Ordering::Acquire), progress) {
        Err(BackupError::Cancelled) if deleted.load(Ordering::Acquire) => Err(BackupError::HistoryChanged),
        r => r,
    }
}

fn create_inner(
    job: &Job<'_>,
    stop: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(Step, u64, u64),
) -> Result<Made, BackupError> {
    if !at_target(|| job.folder.is_dir()) {
        return Err(BackupError::FolderMissing);
    }
    let ending = format!(".{BACKUP_EXTENSION}.partial");
    at_target(|| ExportJournal::sweep_in(job.home, job.folder, &ending));
    ExportJournal::sweep_ending_in_background(job.home, &ending);
    let snap = job.store.snapshot()?;
    let user_deleted = snap.user_deleted();
    let ends = || if user_deleted() { Err(BackupError::HistoryChanged) } else if stop() { Err(BackupError::Cancelled) } else { Ok(()) };
    let small = pack_small(job.home)?;
    let mut replays = saved_replays(job.home)?;

    let mut entries: Vec<Entry> = small.iter().map(|s| s.entry.clone()).collect();
    let raw = |name: &str, len: u64| Entry { name: name.to_string(), packing: Packing::None, stored: len, size: len };
    entries.extend(snap.files.iter().map(|f| raw(&f.name, f.len)));
    entries.extend(replays.iter().map(|(name, _, len)| raw(name, *len)));
    let index = Index {
        app_version: job.app_version.to_string(),
        created_ms: job.now.timestamp_millis(),
        automatic: job.automatic,
        schema: snap.schema,
        index_version: snap.index_version,
        captures: snap.captures,
        oldest_ms: snap.oldest_ms,
        newest_ms: snap.newest_ms,
        months_left_out: snap.months_left_out.clone(),
        entries,
    };
    let bytes = ArchiveWriter::length_for(&index)?;
    let needed = bytes + at_target(|| reserve(job.home, job.folder, job.settings));
    if at_target(|| win32::free_disk_bytes(job.folder)).is_some_and(|free| (free as u64) < needed) {
        return Err(BackupError::NoSpace { needed });
    }

    let target = job.folder.join(file_name(job.now, job.automatic));
    if at_target(|| target.exists()) {
        return Err(BackupError::Busy);
    }
    let mut name = target.as_os_str().to_os_string();
    name.push(".partial");
    let mut partial = Partial { home: job.home, path: PathBuf::from(name) };
    ExportJournal::add(Some(job.home), &partial.path);
    let out = at_target(|| OpenOptions::new().write(true).create_new(true).share_mode(0).open(&partial.path))?;

    let total = index.size();
    let mut done = 0u64;
    {
        let mut step = |n: u64| {
            done += n;
            progress(Step::Writing, done, total);
            ends()
        };
        let mut w = ArchiveWriter::create(out, job.master, &job.keys.key_for_backup()?, &index)?;
        for s in &small {
            w.write(&s.data)?;
            step(s.entry.size)?;
        }
        let gate = snap.stop_flag();
        let mut held = |n: u64| if gate() { Err(BackupError::HistoryChanged) } else { step(n) };
        for (i, f) in snap.files.iter().enumerate() {
            copy_into(&mut w, &mut |b| Ok(snap.read(i, b)?), f.len, &mut held)?;
        }
        for (_, file, len) in &mut replays {
            copy_into(&mut w, &mut |b| Ok(file.read_exact(b)?), *len, &mut held)?;
        }
        if gate() {
            return Err(BackupError::HistoryChanged);
        }
        // LOCK: the flush of a large file can take a while; the store is free before it, so a delete does not wait.
        drop(snap);
        drop(replays);
        drop(w.finish()?);
    }

    check(&partial.path, &Secret::Master(job.master), &index, &|| ends().is_err(), &mut |n| progress(Step::Checking, n, total)).map_err(|e| ends().err().unwrap_or(e))?;
    ends()?;
    at_target(|| win32::move_new(&partial.path, &target))?;
    ExportJournal::forget(Some(job.home), &partial.path);
    partial.path = PathBuf::new();
    Ok(Made { path: target, bytes, months_left_out: index.months_left_out.len() })
}

pub fn check(
    path: &Path,
    secret: &Secret<'_>,
    expect: &Index,
    stop: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(u64),
) -> Result<(), BackupError> {
    let mut r = ArchiveReader::open(at_target(|| File::open(path))?, secret, stop)?;
    if r.index != *expect {
        return Err(BackupError::Damaged);
    }
    let mut left: u64 = r.index.entries.iter().map(|e| e.stored).sum();
    let mut done = 0;
    let mut buf = Zeroizing::new(vec![0u8; CHUNK_BYTES]);
    while left > 0 {
        let n = left.min(buf.len() as u64) as usize;
        r.read_exact(&mut buf[..n])?;
        left -= n as u64;
        done += n as u64;
        progress(done);
        if stop() {
            return Err(BackupError::Cancelled);
        }
    }
    r.finish()
}

#[cfg(test)]
mod partial_tests {
    use super::*;

    #[test]
    fn an_unfinished_backup_on_a_drive_that_left_goes_before_the_next_one() {
        let _why = br_testwhy::why!("Optiplex F2 of 0.8.0: with the drive gone the unfinished file was not found and taken from the list as deleted, so 180 MB stayed on it for ever; it stays listed and goes with the next backup or start");
        let root = PathBuf::from(std::env::var("BR_TEST_TMP").unwrap_or_else(|_| std::env::temp_dir().display().to_string())).join(format!("partial-{}", std::process::id()));
        let (home, folder) = (root.join("home"), root.join("drive"));
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join("BetterRecall 2026-01-02 030405.brarchive.partial");
        let others = ["BetterRecall 2026-01-02 030405.brarchive", "BetterRecall 2026-01-03 030405.brarchive.partial", "clip.mp4.partial"];
        ExportJournal::add(Some(&home), &path);
        ExportJournal::add(Some(&home), &folder.join(others[2]));
        fs::remove_dir(&folder).unwrap();
        drop(Partial { home: &home, path: path.clone() });

        fs::create_dir_all(&folder).unwrap();
        fs::write(&path, "unfinished").unwrap();
        for o in others {
            fs::write(folder.join(o), "not ours to delete").unwrap();
        }
        let ending = format!(".{BACKUP_EXTENSION}.partial");
        assert_eq!(0, ExportJournal::sweep_in(&home, &root, &ending), "only the folder of this backup");
        assert_eq!(1, ExportJournal::sweep_in(&home, &folder, &ending));
        assert!(!path.exists());
        assert!(others.iter().all(|o| folder.join(o).exists()), "a finished backup, one of another BetterRecall and a running export stay");
        fs::remove_dir_all(&root).unwrap();
    }
}
