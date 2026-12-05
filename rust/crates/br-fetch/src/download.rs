// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Resumable, SHA-256-verified blocking HTTPS downloader built on `ureq` 3 + SChannel (`native-tls`).

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use windows::Win32::Storage::FileSystem::{FILE_SHARE_READ, GetDiskFreeSpaceExW};
use windows::core::PCWSTR;

use crate::catalog::{
    Catalog, Component, join_base_url, validate_component_id, validate_rel_path,
};
use crate::error::FetchError;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const READ_STALL_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_REDIRECTS: usize = 5;
const IO_BUF_LEN: usize = 1024 * 1024;
/// Slowest transfer still accepted when sizing a file's body budget. ureq 3 has no idle timeout per read,
/// so each request gets a total budget for its body (60 s plus the remaining bytes at this rate); a stalled
/// connection then ends as a transfer error and the next attempt resumes from the `.part` file.
const MIN_BYTES_PER_SEC: u64 = 32 * 1024;
const DEFAULT_RETRY_DELAYS: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
];
/// Hard cap on connections for one file when [`StallPolicy::reset_retries_on_progress`] is on.
const MAX_CONNECTIONS_PER_FILE: usize = 1024;

/// How [`Downloader::download_file`] spots a body transfer that stops or crawls. Such a connection
/// is dropped and retried with `Range` from the bytes already in the `.part` file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StallPolicy {
    /// No body bytes for this long ends the connection.
    pub idle_timeout: Duration,
    /// Throughput floor `(bytes_per_sec, window)`: fewer than `bytes_per_sec * window` bytes in one
    /// window ends the connection. `None`: no floor.
    pub min_rate: Option<(u64, Duration)>,
    /// A connection that grew the `.part` past its previous best restarts the retry schedule, so a
    /// download that keeps moving is not cut off after `retry_delays.len()` reconnects. Connections
    /// per file stay capped at 1024 (a slow link reconnecting on the throughput floor needs many).
    pub reset_retries_on_progress: bool,
    /// Cap on one request's body time. ureq has no idle timeout per read, so a reader thread
    /// abandoned after a stall lingers until this budget runs out.
    pub max_body_time: Option<Duration>,
}

impl Default for StallPolicy {
    /// 60 s idle timeout, no throughput floor, fixed retry count, no body-time cap.
    fn default() -> Self {
        Self {
            idle_timeout: READ_STALL_TIMEOUT,
            min_rate: None,
            reset_retries_on_progress: false,
            max_body_time: None,
        }
    }
}

/// Tracks one connection's body against a [`StallPolicy`].
struct StallWatch {
    policy: StallPolicy,
    last_data: Instant,
    window_start: Instant,
    window_bytes: u64,
    /// A window has met the full floor: the link can do better, so crawling below it is a stall.
    met_floor: bool,
}

impl StallWatch {
    fn new(policy: StallPolicy, now: Instant) -> Self {
        Self {
            policy,
            last_data: now,
            window_start: now,
            window_bytes: 0,
            met_floor: false,
        }
    }

    fn on_data(&mut self, n: u64, now: Instant) {
        self.last_data = now;
        self.window_bytes = self.window_bytes.saturating_add(n);
    }

    /// Why the connection counts as stalled at `now`, if it does.
    fn check(&mut self, now: Instant) -> Option<String> {
        let idle = now.saturating_duration_since(self.last_data);
        if idle >= self.policy.idle_timeout {
            return Some(format!("no data for {} s", idle.as_secs()));
        }
        if let Some((rate, window)) = self.policy.min_rate
            && now.saturating_duration_since(self.window_start) >= window
        {
            // Sweep 10 L14: a link that never reached the floor is just slow, not stalled; it
            // gets a floor 16 times lower (still catches a near-zero trickle) so it is not cut
            // every window and does not run out of connections.
            let full = (rate as f64 * window.as_secs_f64()) as u64;
            let floor = if self.met_floor { full } else { full / 16 };
            if self.window_bytes >= full {
                self.met_floor = true;
            }
            if self.window_bytes < floor {
                return Some(format!(
                    "{} bytes in {} s, below {rate} B/s",
                    self.window_bytes,
                    window.as_secs()
                ));
            }
            self.window_start = now;
            self.window_bytes = 0;
        }
        None
    }
}

/// Parses `Content-Range: bytes <start>-<end>/<total>`.
fn parse_content_range(value: &str) -> Option<(u64, u64, u64)> {
    let rest = value.trim().strip_prefix("bytes ")?;
    let (range, total) = rest.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    Some((
        start.trim().parse().ok()?,
        end.trim().parse().ok()?,
        total.trim().parse().ok()?,
    ))
}

/// Injectable free-space query callback.
pub type FreeSpaceFn = Box<dyn Fn(&Path) -> Result<u64, FetchError>>;

/// Byte-level progress sink for model downloads.
pub trait FetchProgress {
    /// Called once up front with the total number of bytes to download.
    fn total(&self, bytes: u64);
    /// Called as each chunk of bytes arrives from the server.
    fn bytes(&self, delta: u64);
    /// Called before each file starts downloading with `<component_id>/<rel_path>`.
    fn file(&self, _rel_path: &str) {}
    /// Called when a connection starts writing the current file at byte `offset` (0 on a fresh
    /// start, the kept `.part` length on a resume). Later `bytes` deltas count from there.
    fn position(&self, _offset: u64) {}
}

/// No-op [`FetchProgress`] implementation.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoFetchProgress;

impl FetchProgress for NoFetchProgress {
    fn total(&self, _bytes: u64) {}
    fn bytes(&self, _delta: u64) {}
}

/// Installed state of one catalog component under a models directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComponentState {
    Missing,
    Partial,
    Complete,
}

/// Summary returned by [`install_components`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InstallReport {
    pub downloaded_files: usize,
    pub skipped_files: usize,
    pub bytes_downloaded: u64,
}

/// Options for [`install_components`].
pub struct InstallOptions {
    pub base_url: String,
    pub downloader: Downloader,
    pub free_space: FreeSpaceFn,
    /// Sweep 9 E1: when another process (Setup or the agent) is downloading into the same models
    /// folder, wait for it (cancellable) instead of failing with [`FetchError::InUse`].
    pub wait_for_other_download: bool,
}

/// Lock file in the models folder held for the whole of one [`install_components`] run.
pub const DOWNLOAD_LOCK_FILE: &str = ".download.lock";

/// Sweep 9 E1: cross-process lock on one models folder (an exclusive byte-range lock on
/// [`DOWNLOAD_LOCK_FILE`]; Windows drops it when the holder exits or crashes).
pub struct ModelsDirLock {
    file: Option<File>,
}

impl Drop for ModelsDirLock {
    /// Releases the lock. Sweep 10 L11: the lock file stays (deleting it let a waiter lock a
    /// file that no longer had a name while a third process locked a new one: two writers).
    fn drop(&mut self) {
        drop(self.file.take());
    }
}

impl ModelsDirLock {
    /// Takes the lock, `Ok(None)` when another download holds it.
    pub fn try_acquire(models_dir: &Path) -> Result<Option<Self>, FetchError> {
        fs::create_dir_all(models_dir).map_err(|e| {
            FetchError::io(format!("creating {}", models_dir.display()), e)
        })?;
        let path = models_dir.join(DOWNLOAD_LOCK_FILE);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|e| FetchError::io(format!("opening {}", path.display()), e))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { file: Some(file) })),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(e)) => {
                Err(FetchError::io(format!("locking {}", path.display()), e))
            }
        }
    }

    /// Takes the lock, polling while another download holds it: for at most `max` (`None`:
    /// until `cancel`). Returns [`FetchError::InUse`] when it stays held.
    pub fn acquire(
        models_dir: &Path,
        max: Option<Duration>,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Self, FetchError> {
        let started = Instant::now();
        loop {
            if let Some(lock) = Self::try_acquire(models_dir)? {
                return Ok(lock);
            }
            if max.is_some_and(|m| started.elapsed() >= m) {
                return Err(FetchError::InUse);
            }
            sleep_cancellable(Duration::from_millis(250), cancel)?;
        }
    }
}

/// True while some process is downloading into `models_dir` (the Models page shows it as busy).
pub fn models_download_running(models_dir: &Path) -> bool {
    if !models_dir.join(DOWNLOAD_LOCK_FILE).is_file() {
        return false;
    }
    matches!(ModelsDirLock::try_acquire(models_dir), Ok(None))
}

impl InstallOptions {
    /// Creates options targeting `catalog.base_url` with the default [`Downloader`] and disk check.
    pub fn for_catalog(catalog: &Catalog) -> Self {
        Self {
            base_url: catalog.base_url.clone(),
            downloader: Downloader::new(),
            free_space: Box::new(available_disk_space),
            wait_for_other_download: false,
        }
    }

    /// Waits for another process's download into the same folder instead of failing.
    pub fn waiting_for_other_download(mut self) -> Self {
        self.wait_for_other_download = true;
        self
    }

    /// Replaces the [`Downloader`] (e.g. shorter retry delays in tests).
    pub fn with_downloader(mut self, downloader: Downloader) -> Self {
        self.downloader = downloader;
        self
    }

    /// Replaces the free-space probe (for tests).
    pub fn with_free_space<F>(mut self, f: F) -> Self
    where
        F: Fn(&Path) -> Result<u64, FetchError> + 'static,
    {
        self.free_space = Box::new(f);
        self
    }
}

/// Blocking HTTPS downloader with resume, SHA-256 verification, retries, and redirect checks.
#[derive(Clone)]
pub struct Downloader {
    agent: ureq::Agent,
    user_agent: String,
    retry_delays: Vec<Duration>,
    stall: StallPolicy,
}

impl Default for Downloader {
    fn default() -> Self {
        Self::new()
    }
}

impl Downloader {
    /// Creates a downloader with 30 s connect timeout, 60 s read/response stall timeout,
    /// SChannel (`native-tls`), manual HTTPS-only redirects (up to 5), and 3 retries (2 s, 4 s, 8 s).
    pub fn new() -> Self {
        let config = ureq::Agent::config_builder()
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_send_request(Some(READ_STALL_TIMEOUT))
            .timeout_recv_response(Some(READ_STALL_TIMEOUT))
            .tls_config(
                ureq::tls::TlsConfig::builder()
                    .provider(ureq::tls::TlsProvider::NativeTls)
                    .build(),
            )
            .build();
        let agent = ureq::Agent::new_with_config(config);
        let user_agent = format!("BetterRecall/{}", env!("CARGO_PKG_VERSION"));
        Self {
            agent,
            user_agent,
            retry_delays: DEFAULT_RETRY_DELAYS.to_vec(),
            stall: StallPolicy::default(),
        }
    }

    /// Overrides how stalled or crawling body transfers are detected and retried.
    pub fn with_stall_policy(mut self, policy: StallPolicy) -> Self {
        self.stall = policy;
        self
    }

    /// Overrides the retry backoff schedule (primarily for fast unit/integration tests).
    pub fn with_retry_delays(mut self, delays: Vec<Duration>) -> Self {
        self.retry_delays = delays;
        self
    }

    /// Downloads `url` to `dest` via `<dest>.part`, resuming if a partial file exists, verifying
    /// exact size and SHA-256 before atomically renaming `.part` into `dest`.
    pub fn download_file(
        &self,
        url: &str,
        dest: &Path,
        expected_size: u64,
        expected_sha256: &str,
        progress: &dyn FetchProgress,
        cancel: &dyn Fn() -> bool,
    ) -> Result<(), FetchError> {
        if !is_allowed_url(url) {
            return Err(FetchError::Http {
                status: 0,
                url: url.to_string(),
            });
        }
        let expected_hash = decode_sha256_hex(expected_sha256).ok_or_else(|| {
            FetchError::Catalog(format!("invalid expected sha256 '{expected_sha256}'"))
        })?;

        if let Some(parent) = dest.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| {
                FetchError::io(format!("creating directory {}", parent.display()), e)
            })?;
        }

        let part = part_path(dest);
        let mut received_any_byte = false;
        let mut retried_416 = false;
        let mut attempt = 0usize;
        // Cleared after a 206 whose Content-Range does not match the request: the rest of this
        // call downloads from the start.
        let mut send_range = true;
        // Sweep 10 L12: one bad Content-Range (a proxy hiccup) does not turn resume off for the
        // rest of the call; the second does.
        let mut bad_ranges = 0u32;
        // Longest `.part` seen in this call; growing it restarts the retry schedule when the stall
        // policy asks for that.
        let mut best_len = existing_part_len(&part)?.min(expected_size);
        let mut connections = 0usize;
        // Sweep 11 (L14 second half): the hash of the `.part` so far, kept across reconnects in
        // this call so a slow link does not re-read the whole part on every resume. Used only
        // when the part still has exactly that length.
        let mut carried: Option<(Sha256, u64)> = None;

        loop {
            if cancel() {
                return Err(FetchError::Cancelled);
            }
            connections += 1;
            if self.stall.reset_retries_on_progress && connections > MAX_CONNECTIONS_PER_FILE {
                return Err(FetchError::io(
                    format!("downloading {url}"),
                    io::Error::new(io::ErrorKind::TimedOut, "too many reconnects"),
                ));
            }

            let mut resume_from = existing_part_len(&part)?;
            if resume_from > expected_size {
                remove_file_if_exists(&part)?;
                resume_from = 0;
            } else if resume_from == expected_size && expected_size > 0 && part.exists() {
                // Previous run finished writing `.part` before renaming.
                let actual = hash_file(&part, cancel)?;
                if ct_eq_32(&actual, &expected_hash) {
                    rename_part(&part, dest)?;
                    return Ok(());
                }
                remove_file_if_exists(&part)?;
                resume_from = 0;
            }

            let range_header = if resume_from > 0 && send_range {
                Some(format!("bytes={resume_from}-"))
            } else {
                None
            };

            let mut body_budget = READ_STALL_TIMEOUT
                + Duration::from_secs(expected_size.saturating_sub(resume_from) / MIN_BYTES_PER_SEC);
            if let Some(cap) = self.stall.max_body_time {
                body_budget = body_budget.min(cap);
            }
            let resp = match self.send_following_redirects(
                url,
                range_header.as_deref(),
                &[],
                body_budget,
                cancel,
            ) {
                Ok(r) => r,
                Err(SendErr::Connect) => {
                    if !received_any_byte && attempt == 0 {
                        return Err(FetchError::Offline);
                    }
                    if self.backoff(&mut attempt, cancel)? {
                        continue;
                    }
                    return Err(FetchError::Offline);
                }
                Err(SendErr::Transient(msg)) => {
                    if self.backoff(&mut attempt, cancel)? {
                        continue;
                    }
                    return Err(FetchError::io(
                        format!("transfer failed for {url}: {msg}"),
                        io::Error::other(msg),
                    ));
                }
                Err(SendErr::Fatal(e)) => return Err(e),
            };

            let status = resp.status().as_u16();
            if status == 416 && !retried_416 {
                retried_416 = true;
                remove_file_if_exists(&part)?;
                continue;
            }
            if (500..600).contains(&status) {
                if self.backoff(&mut attempt, cancel)? {
                    continue;
                }
                return Err(FetchError::Http {
                    status,
                    url: url.to_string(),
                });
            }
            if status != 200 && status != 206 {
                return Err(FetchError::Http {
                    status,
                    url: url.to_string(),
                });
            }

            if status == 206 {
                // The body must continue exactly where the `.part` ends and belong to a file of
                // the expected size; anything else would splice foreign bytes into the part.
                let want_start = if range_header.is_some() { resume_from } else { 0 };
                let range_ok = resp
                    .headers()
                    .get("content-range")
                    .and_then(|v| v.to_str().ok())
                    .and_then(parse_content_range)
                    .is_some_and(|(start, end, total)| {
                        start == want_start
                            && total == expected_size
                            && end.checked_add(1) == Some(expected_size)
                    });
                if !range_ok {
                    drop(resp);
                    if range_header.is_none() {
                        return Err(FetchError::Http {
                            status,
                            url: url.to_string(),
                        });
                    }
                    bad_ranges += 1;
                    if bad_ranges >= 2 {
                        send_range = false;
                    }
                    remove_file_if_exists(&part)?;
                    continue;
                }
            }

            let appending = status == 206 && range_header.is_some();
            let mut hasher = Sha256::new();
            let mut written: u64 = 0;

            let mut out = if appending {
                // C2: Count hashed bytes on resume, not stale resume_from
                let hashed_bytes = match carried.take() {
                    Some((h, n)) if n == resume_from => {
                        hasher = h;
                        n
                    }
                    _ => hash_existing_part(&part, &mut hasher, cancel)?,
                };
                written = hashed_bytes;
                // C2: Deny other writers via FILE_SHARE_READ
                OpenOptions::new()
                    .append(true)
                    .share_mode(FILE_SHARE_READ.0)
                    .open(&part)
                    .map_err(|e| open_part_err(e, "opening", &part))?
            } else {
                // C2: Deny other writers via FILE_SHARE_READ
                OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .share_mode(FILE_SHARE_READ.0)
                    .open(&part)
                    .map_err(|e| open_part_err(e, "creating", &part))?
            };
            progress.position(written);

            // The body is read on its own thread so a stalled connection cannot block this loop:
            // Cancel is honoured within a quarter second, and 60 s without data counts as a failed
            // transfer (retried, resuming from the part). A reader left blocked ends when the
            // request's body budget runs out.
            let chunks = spawn_body_reader(resp.into_body().into_reader());
            let mut transfer_err: Option<io::Error> = None;
            let mut watch = StallWatch::new(self.stall, Instant::now());

            loop {
                if cancel() {
                    let _ = out.flush();
                    return Err(FetchError::Cancelled);
                }
                match chunks.recv_timeout(Duration::from_millis(250)) {
                    Ok(Ok(chunk)) => {
                        let Some(next_written) = written.checked_add(chunk.len() as u64) else {
                            drop(chunks);
                            drop(out);
                            let _ = remove_file_if_exists(&part);
                            return Err(FetchError::Verify {
                                path: dest.to_path_buf(),
                            });
                        };
                        if next_written > expected_size {
                            drop(chunks);
                            drop(out);
                            let _ = remove_file_if_exists(&part);
                            return Err(FetchError::Verify {
                                path: dest.to_path_buf(),
                            });
                        }
                        watch.on_data(chunk.len() as u64, Instant::now());
                        received_any_byte = true;
                        hasher.update(&chunk);
                        out.write_all(&chunk).map_err(|e| {
                            FetchError::io(format!("writing {}", part.display()), e)
                        })?;
                        written = next_written;
                        progress.bytes(chunk.len() as u64);
                    }
                    Ok(Err(e)) => {
                        transfer_err = Some(e);
                        break;
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    // The reader finished: end of body.
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
                if let Some(why) = watch.check(Instant::now()) {
                    transfer_err = Some(io::Error::new(io::ErrorKind::TimedOut, why));
                    break;
                }
            }

            out.flush()
                .map_err(|e| FetchError::io(format!("flushing {}", part.display()), e))?;
            drop(out);

            if let Some(err) = transfer_err {
                carried = Some((hasher.clone(), written));
                // Keep `.part` for resume on the next retry or caller invocation.
                if self.stall.reset_retries_on_progress && written > best_len {
                    best_len = written;
                    attempt = 0;
                }
                if self.backoff(&mut attempt, cancel)? {
                    continue;
                }
                return Err(FetchError::io(format!("downloading {url}"), err));
            }

            let digest: [u8; 32] = hasher.finalize().into();
            if written != expected_size || !ct_eq_32(&digest, &expected_hash) {
                let _ = remove_file_if_exists(&part);
                return Err(FetchError::Verify {
                    path: dest.to_path_buf(),
                });
            }

            rename_part(&part, dest)?;
            return Ok(());
        }
    }

    /// Sleeps the next retry delay and counts the attempt; false when the retries are used up.
    fn backoff(&self, attempt: &mut usize, cancel: &dyn Fn() -> bool) -> Result<bool, FetchError> {
        let Some(&delay) = self.retry_delays.get(*attempt) else {
            return Ok(false);
        };
        sleep_cancellable(delay, cancel)?;
        *attempt += 1;
        Ok(true)
    }

    /// Performs a bounded GET request, returning at most `max_bytes` of body bytes.
    /// Enforces the same allowed-URL rule, manual HTTPS-only redirects, timeouts, and retries as
    /// [`Self::download_file`]. Non-200 statuses (other than retryable 5xx) return [`FetchError::Http`].
    pub fn get_bytes(
        &self,
        url: &str,
        max_bytes: usize,
        headers: &[(&str, &str)],
    ) -> Result<Vec<u8>, FetchError> {
        // C4: Keep get_bytes as a wrapper with a never-cancel closure
        self.get_bytes_cancellable(url, max_bytes, headers, &|| false)
    }

    /// Cancel-aware variant of [`Self::get_bytes`].
    /// Checks cancel before each attempt, sleeps between retries in slices of at most 100 ms checking cancel,
    /// checks cancel between body chunks, and returns [`FetchError::Cancelled`] if cancelled.
    pub fn get_bytes_cancellable(
        &self,
        url: &str,
        max_bytes: usize,
        headers: &[(&str, &str)],
        cancel: &dyn Fn() -> bool,
    ) -> Result<Vec<u8>, FetchError> {
        // C4: Check cancel before attempt
        if cancel() {
            return Err(FetchError::Cancelled);
        }
        if !is_allowed_url(url) {
            return Err(FetchError::Http {
                status: 0,
                url: url.to_string(),
            });
        }

        let mut attempt = 0usize;
        loop {
            // C4: Check cancel before each attempt
            if cancel() {
                return Err(FetchError::Cancelled);
            }
            let resp = match self.send_following_redirects(
                url,
                None,
                headers,
                READ_STALL_TIMEOUT,
                cancel,
            ) {
                Ok(r) => r,
                Err(SendErr::Connect) => {
                    if attempt == 0 {
                        return Err(FetchError::Offline);
                    }
                    if self.backoff(&mut attempt, cancel)? {
                        continue;
                    }
                    return Err(FetchError::Offline);
                }
                Err(SendErr::Transient(msg)) => {
                    if self.backoff(&mut attempt, cancel)? {
                        continue;
                    }
                    return Err(FetchError::io(
                        format!("request failed for {url}: {msg}"),
                        io::Error::other(msg),
                    ));
                }
                Err(SendErr::Fatal(e)) => return Err(e),
            };

            if cancel() {
                return Err(FetchError::Cancelled);
            }

            let status = resp.status().as_u16();
            if (500..600).contains(&status) {
                if self.backoff(&mut attempt, cancel)? {
                    continue;
                }
                return Err(FetchError::Http {
                    status,
                    url: url.to_string(),
                });
            }
            if status != 200 {
                return Err(FetchError::Http {
                    status,
                    url: url.to_string(),
                });
            }

            let cap_plus_one = (max_bytes as u64).saturating_add(1);
            let mut reader = resp.into_body().into_reader().take(cap_plus_one);
            let mut buf = Vec::new();
            let mut chunk = [0u8; 8192];
            let mut read_err: Option<io::Error> = None;
            loop {
                // C4: Check cancel between body chunks
                if cancel() {
                    return Err(FetchError::Cancelled);
                }
                match reader.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        buf.extend_from_slice(&chunk[..n]);
                        if buf.len() > max_bytes {
                            return Err(FetchError::io(
                                format!("response from {url} exceeded {max_bytes} bytes"),
                                io::Error::new(io::ErrorKind::InvalidData, "response too large"),
                            ));
                        }
                    }
                    Err(e) => {
                        read_err = Some(e);
                        break;
                    }
                }
            }
            if let Some(e) = read_err {
                if self.backoff(&mut attempt, cancel)? {
                    continue;
                }
                return Err(FetchError::io(format!("reading response from {url}"), e));
            }
            if buf.len() > max_bytes {
                return Err(FetchError::io(
                    format!("response from {url} exceeded {max_bytes} bytes"),
                    io::Error::new(io::ErrorKind::InvalidData, "response too large"),
                ));
            }
            return Ok(buf);
        }
    }

    fn send_following_redirects(
        &self,
        initial_url: &str,
        range_header: Option<&str>,
        extra_headers: &[(&str, &str)],
        body_budget: Duration,
        cancel: &dyn Fn() -> bool,
    ) -> Result<ureq::http::Response<ureq::Body>, SendErr> {
        let mut current = initial_url.to_string();
        let has_custom_ua = extra_headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("user-agent"));
        for hop in 0..=MAX_REDIRECTS {
            // Sweep 8 S7-6 (recheck): Cancel is seen between redirect hops too.
            if cancel() {
                return Err(SendErr::Fatal(FetchError::Cancelled));
            }
            if !is_allowed_url(&current) {
                return Err(SendErr::Fatal(FetchError::Http {
                    status: 0,
                    url: current,
                }));
            }
            let mut req = self
                .agent
                .get(&current)
                .config()
                .timeout_recv_body(Some(body_budget))
                .build();
            if !has_custom_ua {
                req = req.header("User-Agent", &self.user_agent);
            }
            for &(k, v) in extra_headers {
                req = req.header(k, v);
            }
            if let Some(range) = range_header {
                req = req.header("Range", range);
            }
            let resp = req.call().map_err(classify_ureq_error)?;
            let status = resp.status().as_u16();
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                if hop == MAX_REDIRECTS {
                    return Err(SendErr::Fatal(FetchError::Http {
                        status,
                        url: current,
                    }));
                }
                let location = resp
                    .headers()
                    .get("location")
                    .and_then(|v| v.to_str().ok())
                    .ok_or_else(|| {
                        SendErr::Fatal(FetchError::Http {
                            status,
                            url: current.clone(),
                        })
                    })?;
                let next = resolve_redirect(&current, location).ok_or_else(|| {
                    SendErr::Fatal(FetchError::Http {
                        status,
                        url: location.to_string(),
                    })
                })?;
                if !is_allowed_redirect(&current, &next) {
                    return Err(SendErr::Fatal(FetchError::Http {
                        status,
                        url: next,
                    }));
                }
                current = next;
                continue;
            }
            return Ok(resp);
        }
        Err(SendErr::Fatal(FetchError::Http {
            status: 302,
            url: current,
        }))
    }
}

/// Reads the body into chunks on a separate thread. The channel closes at the end of the body; a
/// read error is sent as the last item.
fn spawn_body_reader<R: Read + Send + 'static>(mut reader: R) -> mpsc::Receiver<io::Result<Vec<u8>>> {
    let (tx, rx) = mpsc::sync_channel::<io::Result<Vec<u8>>>(4);
    thread::Builder::new()
        .name("br-fetch body".into())
        .spawn(move || {
            loop {
                let mut buf = vec![0u8; IO_BUF_LEN];
                match reader.read(&mut buf) {
                    Ok(0) => return,
                    Ok(n) => {
                        buf.truncate(n);
                        if tx.send(Ok(buf)).is_err() {
                            return; // the caller gave up (cancel or stall)
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        return;
                    }
                }
            }
        })
        .expect("spawning the download body reader");
    rx
}

enum SendErr {
    Connect,
    Transient(String),
    Fatal(FetchError),
}

fn classify_ureq_error(err: ureq::Error) -> SendErr {
    match err {
        ureq::Error::HostNotFound
        | ureq::Error::ConnectionFailed
        | ureq::Error::Tls(_)
        | ureq::Error::Timeout(ureq::Timeout::Connect | ureq::Timeout::Resolve) => SendErr::Connect,
        ureq::Error::Io(ref io_err) if is_offline_io(io_err) => SendErr::Connect,
        ref other if is_connect_failure(other) => SendErr::Connect,
        other => SendErr::Transient(other.to_string()),
    }
}

/// Winsock codes that mean "cannot reach the host at all": name lookup failed (no network, no
/// DNS) or the network is down. Sweep 9 O1: an offline install got `WSAHOST_NOT_FOUND` (11001)
/// as a plain I/O error and reported a broken download (exit 9) instead of "offline".
const OFFLINE_WSA_CODES: [i32; 8] = [
    11001, // WSAHOST_NOT_FOUND
    11002, // WSATRY_AGAIN
    11003, // WSANO_RECOVERY
    11004, // WSANO_DATA
    10050, // WSAENETDOWN
    10051, // WSAENETUNREACH
    10065, // WSAEHOSTUNREACH
    10061, // WSAECONNREFUSED
];

/// True when `io_err` means the host cannot be reached (offline), by kind or Winsock code.
pub(crate) fn is_offline_io(io_err: &io::Error) -> bool {
    matches!(
        io_err.kind(),
        io::ErrorKind::ConnectionRefused
            | io::ErrorKind::NetworkUnreachable
            | io::ErrorKind::HostUnreachable
            | io::ErrorKind::AddrNotAvailable
            | io::ErrorKind::NotConnected
            | io::ErrorKind::NetworkDown
    ) || io_err
        .raw_os_error()
        .is_some_and(|c| OFFLINE_WSA_CODES.contains(&c))
}

/// Walks the error and its sources for an I/O error that [`is_offline_io`] accepts.
fn is_connect_failure(err: &(dyn std::error::Error + 'static)) -> bool {
    let mut cur: Option<&(dyn std::error::Error + 'static)> = Some(err);
    while let Some(e) = cur {
        if let Some(io_err) = e.downcast_ref::<io::Error>()
            && is_offline_io(io_err)
        {
            return true;
        }
        cur = e.source();
    }
    false
}

/// Checks whether a URL is allowed by `br-fetch`: `https://` for any host,
/// or `http://` strictly for `127.0.0.1` or `localhost` (for local tests).
pub fn is_allowed_url(url: &str) -> bool {
    if let Some(rest) = url.strip_prefix("https://") {
        return !extract_authority_host(rest).is_empty();
    }
    if let Some(rest) = url.strip_prefix("http://") {
        let host = extract_authority_host(rest);
        return host == "127.0.0.1" || host.eq_ignore_ascii_case("localhost");
    }
    false
}

fn extract_authority_host(after_scheme: &str) -> &str {
    let authority = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("");
    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, hp)| hp);
    if host_port.starts_with('[') {
        // IPv6 literal.
        host_port.split(']').next().unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    }
}

fn is_allowed_redirect(current: &str, next: &str) -> bool {
    if !is_allowed_url(next) {
        return false;
    }
    // Never downgrade an HTTPS request to cleartext HTTP (including loopback).
    if current.starts_with("https://") && !next.starts_with("https://") {
        return false;
    }
    true
}

fn resolve_redirect(base: &str, location: &str) -> Option<String> {
    if location.starts_with("http://") || location.starts_with("https://") {
        return Some(location.to_string());
    }
    let scheme_end = base.find("://")?;
    let scheme = &base[..scheme_end];
    let after_scheme = &base[scheme_end + 3..];
    if let Some(rest) = location.strip_prefix("//") {
        return Some(format!("{scheme}://{rest}"));
    }
    let before_qf = after_scheme.split(['?', '#']).next().unwrap_or(after_scheme);
    let (authority, base_path) = match before_qf.find('/') {
        Some(idx) => (&before_qf[..idx], &before_qf[idx..]),
        None => (before_qf, "/"),
    };
    if location.starts_with('/') {
        Some(format!("{scheme}://{authority}{location}"))
    } else if location.starts_with('?') {
        Some(format!("{scheme}://{authority}{base_path}{location}"))
    } else if location.starts_with('#') {
        let base_no_frag = base.split('#').next().unwrap_or(base);
        Some(format!("{base_no_frag}{location}"))
    } else {
        let dir = match base_path.rfind('/') {
            Some(idx) => &base_path[..=idx],
            None => "/",
        };
        Some(format!("{scheme}://{authority}{dir}{location}"))
    }
}

/// Downloads and verifies all files for `components` into `<models_dir>\<id>\`.
///
/// Existing verified files are skipped; `manifest.json` is downloaded last for each component
/// so partially downloaded components stay invisible to the worker. Free space for the bytes
/// still to download plus 5% is checked up front.
pub fn install_components(
    models_dir: &Path,
    components: &[&Component],
    opts: &InstallOptions,
    progress: &dyn FetchProgress,
    cancel: &dyn Fn() -> bool,
) -> Result<InstallReport, FetchError> {
    if cancel() {
        return Err(FetchError::Cancelled);
    }
    // Sweep 9 E1: one writer per models folder across Setup and the agent. Without waiting, a
    // short retry covers a Models page refresh probing the lock at the same moment.
    let max_wait = if opts.wait_for_other_download {
        None
    } else {
        Some(Duration::from_secs(1))
    };
    let _lock = ModelsDirLock::acquire(models_dir, max_wait, cancel)?;
    // 0.4.3: only what `selection.json` keeps on this PC (all files when there is none).
    let selected = crate::selection::Selection::load(models_dir).filter(components);
    let components: Vec<&Component> = selected.iter().collect();

    struct PendingFile<'a> {
        component_id: &'a str,
        rel_path: &'a str,
        size: u64,
        sha256: &'a str,
        dest: PathBuf,
        remaining: u64,
    }

    let mut pending: Vec<PendingFile<'_>> = Vec::new();
    let mut skipped_files = 0usize;
    let mut bytes_to_fetch = 0u64;

    for comp in &components {
        validate_component_id(&comp.id)?;
        let comp_dir = models_dir.join(&comp.id);

        // Order non-manifest files first, `manifest.json` last.
        let ordered = comp
            .files
            .iter()
            .filter(|f| f.path != "manifest.json")
            .chain(comp.files.iter().filter(|f| f.path == "manifest.json"));

        for file in ordered {
            if cancel() {
                return Err(FetchError::Cancelled);
            }
            validate_rel_path(&file.path)?;
            let dest = comp_dir.join(&file.path);
            if file_matches_catalog(&dest, file.size, &file.sha256, cancel)? {
                skipped_files += 1;
                continue;
            }
            let part_len = existing_part_len(&part_path(&dest))?;
            // O3: a full-length `.part` is only hashed and renamed, nothing left to fetch.
            let remaining = if part_len <= file.size {
                file.size - part_len
            } else {
                file.size
            };
            bytes_to_fetch = bytes_to_fetch.saturating_add(remaining);
            pending.push(PendingFile {
                component_id: &comp.id,
                rel_path: &file.path,
                size: file.size,
                sha256: &file.sha256,
                dest,
                remaining,
            });
        }
    }

    if bytes_to_fetch > 0 {
        let needed = bytes_to_fetch.saturating_add(bytes_to_fetch.div_ceil(20));
        let available = (opts.free_space)(models_dir)?;
        if available < needed {
            return Err(FetchError::NotEnoughSpace { needed, available });
        }
    }

    progress.total(bytes_to_fetch);

    let mut downloaded_files = 0usize;
    let mut bytes_downloaded = 0u64;
    for item in pending {
        if cancel() {
            return Err(FetchError::Cancelled);
        }
        let url = join_base_url(&opts.base_url, item.component_id, item.rel_path);
        progress.file(&format!("{}/{}", item.component_id, item.rel_path));
        opts.downloader.download_file(
            &url,
            &item.dest,
            item.size,
            item.sha256,
            progress,
            cancel,
        )?;
        downloaded_files += 1;
        bytes_downloaded = bytes_downloaded.saturating_add(item.remaining);
    }

    Ok(InstallReport {
        downloaded_files,
        skipped_files,
        bytes_downloaded,
    })
}

/// Removes `<models_dir>\<id>\` for each id in `ids`, validating against the embedded catalog.
/// Refuses any id not in the catalog or any path that could leave `models_dir`.
pub fn remove_components(models_dir: &Path, ids: &[&str]) -> Result<(), FetchError> {
    let catalog = Catalog::embedded()?;
    remove_components_from_catalog(models_dir, &catalog, ids)
}

/// Same as [`remove_components`], validating against an explicit `catalog` (useful in tests).
pub fn remove_components_from_catalog(
    models_dir: &Path,
    catalog: &Catalog,
    ids: &[&str],
) -> Result<(), FetchError> {
    // Validate every id before deleting anything.
    for &id in ids {
        validate_component_id(id)?;
        if catalog.component(id).is_none() {
            return Err(FetchError::Catalog(format!(
                "refusing to remove unknown component id '{id}'"
            )));
        }
    }

    for &id in ids {
        let target = models_dir.join(id);
        if target.parent() != Some(models_dir) {
            return Err(FetchError::Catalog(format!(
                "refusing to remove path outside models_dir: '{}'",
                target.display()
            )));
        }
        match fs::remove_dir_all(&target) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(FetchError::io(
                    format!("removing component folder {}", target.display()),
                    e,
                ));
            }
        }
    }
    Ok(())
}

/// Inspects `<models_dir>` and returns `(component_id, ComponentState)` for every catalog entry.
///
/// `Complete` means `manifest.json` is present with the exact size and SHA-256 from the catalog;
/// large model weight files are not hashed here.
pub fn installed_state(models_dir: &Path, catalog: &Catalog) -> Vec<(String, ComponentState)> {
    catalog
        .components
        .iter()
        .map(|comp| {
            let state = component_state(models_dir, comp);
            (comp.id.clone(), state)
        })
        .collect()
}

/// Bytes still to download for `comp` under `models_dir`, counted the way [`install_components`]
/// counts them: a finished file adds nothing, a `.part` adds what is left of it, anything else
/// its full size. With `verify_hash` a finished file must also match its SHA-256 (Setup);
/// without it the size is enough (cheap enough for every Models page refresh).
pub fn remaining_bytes(models_dir: &Path, comp: &Component, verify_hash: bool) -> u64 {
    let comp_dir = models_dir.join(&comp.id);
    let selection = crate::selection::Selection::load(models_dir);
    if !selection.wants_component(&comp.id) {
        return 0;
    }
    comp.files
        .iter()
        .filter(|f| selection.wants_file(&comp.id, f))
        .map(|f| {
            let dest = comp_dir.join(&f.path);
            let done = if verify_hash {
                file_matches_catalog(&dest, f.size, &f.sha256, &|| false).unwrap_or(false)
            } else {
                fs::metadata(&dest).is_ok_and(|m| m.is_file() && m.len() == f.size)
            };
            if done {
                return 0;
            }
            let part_len = fs::metadata(part_path(&dest)).map_or(0, |m| m.len());
            if part_len <= f.size {
                f.size - part_len
            } else {
                f.size
            }
        })
        .fold(0u64, u64::saturating_add)
}

fn component_state(models_dir: &Path, comp: &Component) -> ComponentState {
    let comp_dir = models_dir.join(&comp.id);
    if !comp_dir.is_dir() {
        return ComponentState::Missing;
    }

    if let Some(manifest) = comp.files.iter().find(|f| f.path == "manifest.json") {
        let manifest_path = comp_dir.join("manifest.json");
        if file_matches_catalog(&manifest_path, manifest.size, &manifest.sha256, &|| false)
            .unwrap_or(false)
        {
            return ComponentState::Complete;
        }
    }

    let has_any_entry = fs::read_dir(&comp_dir)
        .ok()
        .and_then(|mut it| it.next())
        .is_some();
    if has_any_entry {
        ComponentState::Partial
    } else {
        ComponentState::Missing
    }
}

/// Queries available free bytes on the volume containing `path` (walking up to the nearest
/// existing ancestor).
pub fn available_disk_space(path: &Path) -> Result<u64, FetchError> {
    let mut cur = Some(path);
    let existing = loop {
        match cur {
            Some(p) if p.exists() => break p.to_path_buf(),
            Some(p) => cur = p.parent(),
            None => break path.to_path_buf(),
        }
    };
    let wide: Vec<u16> = existing.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut free_available = 0u64;
    unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR(wide.as_ptr()),
            Some(&mut free_available),
            None,
            None,
        )
    }
    .map_err(|e| {
        FetchError::io(
            format!("checking free disk space for {}", existing.display()),
            io::Error::from_raw_os_error(e.code().0),
        )
    })?;
    Ok(free_available)
}

fn part_path(dest: &Path) -> PathBuf {
    let mut os = dest.as_os_str().to_os_string();
    os.push(".part");
    PathBuf::from(os)
}

fn existing_part_len(part: &Path) -> Result<u64, FetchError> {
    match fs::metadata(part) {
        Ok(meta) => Ok(meta.len()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(FetchError::io(
            format!("reading metadata for {}", part.display()),
            e,
        )),
    }
}

// C2: Detect sharing violation on Windows (error 32 or lock violation 33).
fn is_in_use_error(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(32 | 33))
}

fn remove_file_if_exists(path: &Path) -> Result<(), FetchError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        // C2: Return InUse error on sharing violation and do not delete
        Err(e) if is_in_use_error(&e) => Err(FetchError::InUse),
        Err(e) => Err(FetchError::io(format!("removing {}", path.display()), e)),
    }
}

pub(crate) fn file_matches_catalog(
    path: &Path,
    expected_size: u64,
    expected_sha256: &str,
    cancel: &dyn Fn() -> bool,
) -> Result<bool, FetchError> {
    let meta = match fs::metadata(path) {
        Ok(m) if m.is_file() => m,
        Ok(_) => return Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => {
            return Err(FetchError::io(
                format!("reading metadata for {}", path.display()),
                e,
            ));
        }
    };
    if meta.len() != expected_size {
        return Ok(false);
    }
    let Some(expected) = decode_sha256_hex(expected_sha256) else {
        return Ok(false);
    };
    let actual = hash_file(path, cancel)?;
    Ok(ct_eq_32(&actual, &expected))
}

fn hash_file(path: &Path, cancel: &dyn Fn() -> bool) -> Result<[u8; 32], FetchError> {
    let mut hasher = Sha256::new();
    let _ = hash_existing_part(path, &mut hasher, cancel)?;
    Ok(hasher.finalize().into())
}

fn hash_existing_part(
    path: &Path,
    hasher: &mut Sha256,
    cancel: &dyn Fn() -> bool,
) -> Result<u64, FetchError> {
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(e) if is_in_use_error(&e) => return Err(FetchError::InUse),
        Err(e) => return Err(FetchError::io(format!("opening {}", path.display()), e)),
    };
    let mut buf = vec![0u8; IO_BUF_LEN];
    let mut total: u64 = 0;
    loop {
        if cancel() {
            return Err(FetchError::Cancelled);
        }
        let n = file
            .read(&mut buf)
            .map_err(|e| FetchError::io(format!("reading {}", path.display()), e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total = total.saturating_add(n as u64);
    }
    Ok(total)
}

fn decode_sha256_hex(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 {
        return None;
    }
    let bytes = hex.as_bytes();
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        let hi = hex_nibble(bytes[i * 2])?;
        let lo = hex_nibble(bytes[i * 2 + 1])?;
        *slot = (hi << 4) | lo;
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    }
}

fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

/// Errors from renaming over a file that another process has open or mapped (sharing
/// violation, lock violation, access denied on an open file, user-mapped section).
fn is_replace_blocked(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(5 | 32 | 33 | 1224))
}

fn rename_part(part: &Path, dest: &Path) -> Result<(), FetchError> {
    fs::rename(part, dest).map_err(|e| {
        if dest.exists() && is_replace_blocked(&e) {
            return FetchError::FileOpen {
                path: dest.to_path_buf(),
            };
        }
        FetchError::io(
            format!("renaming {} to {}", part.display(), dest.display()),
            e,
        )
    })
}

/// `InUse` when another process holds the `.part` file, else an I/O error naming `verb` and the path.
fn open_part_err(e: io::Error, verb: &str, part: &Path) -> FetchError {
    if is_in_use_error(&e) {
        FetchError::InUse
    } else {
        FetchError::io(format!("{verb} {}", part.display()), e)
    }
}

fn sleep_cancellable(delay: Duration, cancel: &dyn Fn() -> bool) -> Result<(), FetchError> {
    let deadline = Instant::now() + delay;
    while Instant::now() < deadline {
        if cancel() {
            return Err(FetchError::Cancelled);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        thread::sleep(remaining.min(Duration::from_millis(50)));
    }
    if cancel() {
        return Err(FetchError::Cancelled);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Sweep 9 E5: renaming over a file another process holds open keeps the part and says so.
    #[test]
    fn rename_over_an_open_file_is_file_open_and_keeps_the_part() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = std::env::var_os("BR_TEST_TMP")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(format!("br-fetch-e5-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("model.onnx");
        let part = dir.join("model.onnx.part");
        fs::write(&dest, b"old").unwrap();
        fs::write(&part, b"new").unwrap();
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&dest)
            .unwrap();
        let res = rename_part(&part, &dest);
        assert!(
            matches!(&res, Err(FetchError::FileOpen { path }) if path == &dest),
            "{res:?}"
        );
        assert!(part.is_file(), "the verified part stays for the retry");
        drop(held);
        rename_part(&part, &dest).unwrap();
        assert_eq!(b"new".as_slice(), fs::read(&dest).unwrap().as_slice());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn content_range_parses_and_rejects_junk() {
        assert_eq!(parse_content_range("bytes 100-199/200"), Some((100, 199, 200)));
        assert_eq!(parse_content_range(" bytes 0-0/1 "), Some((0, 0, 1)));
        assert_eq!(parse_content_range("bytes 0-99/*"), None);
        assert_eq!(parse_content_range("bytes */200"), None);
        assert_eq!(parse_content_range("items 0-1/2"), None);
        assert_eq!(parse_content_range(""), None);
    }

    #[test]
    fn stall_watch_idle_timeout() {
        let t0 = Instant::now();
        let policy = StallPolicy {
            idle_timeout: Duration::from_secs(20),
            ..StallPolicy::default()
        };
        let mut w = StallWatch::new(policy, t0);
        assert!(w.check(t0 + Duration::from_secs(19)).is_none());
        w.on_data(1, t0 + Duration::from_secs(19));
        assert!(w.check(t0 + Duration::from_secs(38)).is_none());
        assert!(w.check(t0 + Duration::from_secs(39)).is_some());
    }

    #[test]
    fn stall_watch_throughput_floor() {
        let t0 = Instant::now();
        let policy = StallPolicy {
            idle_timeout: Duration::from_secs(20),
            min_rate: Some((1000, Duration::from_secs(10))),
            ..StallPolicy::default()
        };
        let mut w = StallWatch::new(policy, t0);
        // First window: 10 000 bytes in 10 s meets the floor; the window rolls over.
        for s in 1..=10 {
            w.on_data(1000, t0 + Duration::from_secs(s));
        }
        assert!(w.check(t0 + Duration::from_secs(10)).is_none());
        // Second window: a trickle that keeps the idle timer happy but stays under the floor.
        for s in 11..=20 {
            w.on_data(100, t0 + Duration::from_secs(s));
            if s < 20 {
                assert!(w.check(t0 + Duration::from_secs(s)).is_none());
            }
        }
        assert!(w.check(t0 + Duration::from_secs(20)).is_some());
    }

    #[test]
    fn stall_watch_slow_link_is_not_a_stall() {
        let t0 = Instant::now();
        let policy = StallPolicy {
            idle_timeout: Duration::from_secs(20),
            min_rate: Some((1600, Duration::from_secs(10))),
            ..StallPolicy::default()
        };
        let mut w = StallWatch::new(policy, t0);
        // 500 B/s from the start: under the floor, above a sixteenth of it, for a minute.
        for s in 1..=60 {
            w.on_data(500, t0 + Duration::from_secs(s));
            assert!(w.check(t0 + Duration::from_secs(s)).is_none(), "s={s}");
        }
        // A near-zero trickle is still cut.
        let mut w = StallWatch::new(policy, t0);
        for s in 1..=10 {
            w.on_data(10, t0 + Duration::from_secs(s));
        }
        assert!(w.check(t0 + Duration::from_secs(10)).is_some());
    }

    #[test]
    fn default_stall_policy_matches_old_behaviour() {
        let p = StallPolicy::default();
        assert_eq!(p.idle_timeout, Duration::from_secs(60));
        assert!(p.min_rate.is_none());
        assert!(!p.reset_retries_on_progress);
        assert!(p.max_body_time.is_none());
    }

    #[test]
    fn dns_failure_counts_as_offline_o1() {
        // "No such host is known. (os error 11001)" from an offline PC.
        assert!(is_offline_io(&io::Error::from_raw_os_error(11001)));
        assert!(is_offline_io(&io::Error::from_raw_os_error(10051)));
        assert!(is_offline_io(&io::Error::from(io::ErrorKind::ConnectionRefused)));
        assert!(!is_offline_io(&io::Error::from_raw_os_error(10054)));
        assert!(!is_offline_io(&io::Error::other("tls alert")));
        let wrapped = ureq::Error::Io(io::Error::from_raw_os_error(11001));
        assert!(matches!(classify_ureq_error(wrapped), SendErr::Connect));
    }

    #[test]
    fn redirect_downgrade_and_query_fragment_s7_7() {
        assert!(!is_allowed_redirect(
            "https://huggingface.co/a/b",
            "http://127.0.0.1:8080/c"
        ));
        assert!(!is_allowed_redirect(
            "https://huggingface.co/a/b",
            "http://localhost:8080/c"
        ));
        assert!(is_allowed_redirect(
            "https://huggingface.co/a/b",
            "https://cdn.huggingface.co/c"
        ));
        assert!(is_allowed_redirect(
            "http://127.0.0.1:8080/a",
            "http://127.0.0.1:8080/b"
        ));

        assert_eq!(
            resolve_redirect("https://example.com?foo=/bar", "/next").as_deref(),
            Some("https://example.com/next")
        );
        assert_eq!(
            resolve_redirect("https://example.com/a/b?q=1/2", "c.bin").as_deref(),
            Some("https://example.com/a/c.bin")
        );
        assert_eq!(
            resolve_redirect("https://example.com/a/b#frag/sub", "c.bin").as_deref(),
            Some("https://example.com/a/c.bin")
        );
        assert_eq!(
            resolve_redirect("https://example.com/a/b?q=1", "?q=2").as_deref(),
            Some("https://example.com/a/b?q=2")
        );
    }
}
