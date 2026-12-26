// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Resumable, SHA-256-verified blocking HTTPS downloader built on `ureq` 3 + SChannel (`native-tls`).

use std::cell::Cell;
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
const MIN_BYTES_PER_SEC: u64 = 32 * 1024;
const DEFAULT_RETRY_DELAYS: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
];
const MAX_CONNECTIONS_PER_FILE: usize = 1024;
const MAX_RETRY_AFTER: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StallPolicy {
    pub idle_timeout: Duration,
    pub min_rate: Option<(u64, Duration)>,
    pub reset_retries_on_progress: bool,
    pub max_body_time: Option<Duration>,
}

impl Default for StallPolicy {
    fn default() -> Self {
        Self {
            idle_timeout: READ_STALL_TIMEOUT,
            min_rate: None,
            reset_retries_on_progress: false,
            max_body_time: None,
        }
    }
}

struct StallWatch {
    policy: StallPolicy,
    last_data: Instant,
    window_start: Instant,
    window_bytes: u64,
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

    fn check(&mut self, now: Instant) -> Option<String> {
        let idle = now.saturating_duration_since(self.last_data);
        if idle >= self.policy.idle_timeout {
            return Some(format!("no data for {} s", idle.as_secs()));
        }
        if let Some((rate, window)) = self.policy.min_rate
            && now.saturating_duration_since(self.window_start) >= window
        {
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

pub type FreeSpaceFn = Box<dyn Fn(&Path) -> Result<u64, FetchError>>;

pub trait FetchProgress {
    fn total(&self, bytes: u64);
    fn bytes(&self, delta: u64);
    fn file(&self, _rel_path: &str) {}
    fn position(&self, _offset: u64) {}
}

#[derive(Debug, Clone, Copy, Default)]
pub struct NoFetchProgress;

impl FetchProgress for NoFetchProgress {
    fn total(&self, _bytes: u64) {}
    fn bytes(&self, _delta: u64) {}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComponentState {
    Missing,
    Partial,
    Complete,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InstallReport {
    pub downloaded_files: usize,
    pub skipped_files: usize,
    pub bytes_downloaded: u64,
}

pub struct InstallOptions {
    pub base_url: String,
    pub downloader: Downloader,
    pub free_space: FreeSpaceFn,
    pub wait_for_other_download: bool,
    pub switch_with: Option<SwitchFn>,
    pub local_source: Option<PathBuf>,
}

pub type SwitchFn = Box<dyn Fn(&mut dyn FnMut())>;

pub const DOWNLOAD_LOCK_FILE: &str = ".download.lock";

// LOCK: cross-process file lock on .download.lock serializes model writes between Setup and the agent.
pub struct ModelsDirLock {
    file: Option<File>,
}

impl Drop for ModelsDirLock {
    fn drop(&mut self) {
        drop(self.file.take());
    }
}

impl ModelsDirLock {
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

pub fn models_download_running(models_dir: &Path) -> bool {
    if !models_dir.join(DOWNLOAD_LOCK_FILE).is_file() {
        return false;
    }
    matches!(ModelsDirLock::try_acquire(models_dir), Ok(None))
}

impl InstallOptions {
    pub fn for_catalog(catalog: &Catalog) -> Self {
        Self {
            base_url: catalog.base_url.clone(),
            downloader: Downloader::new().with_stall_policy(StallPolicy {
                reset_retries_on_progress: true,
                ..StallPolicy::default()
            }),
            free_space: Box::new(available_disk_space),
            wait_for_other_download: false,
            switch_with: None,
            local_source: None,
        }
    }

    pub fn with_local_source(mut self, dir: Option<PathBuf>) -> Self {
        self.local_source = dir;
        self
    }

    pub fn waiting_for_other_download(mut self) -> Self {
        self.wait_for_other_download = true;
        self
    }

    pub fn switching_with(mut self, run: impl Fn(&mut dyn FnMut()) + 'static) -> Self {
        self.switch_with = Some(Box::new(run));
        self
    }

    pub fn with_downloader(mut self, downloader: Downloader) -> Self {
        self.downloader = downloader;
        self
    }

    pub fn with_free_space<F>(mut self, f: F) -> Self
    where
        F: Fn(&Path) -> Result<u64, FetchError> + 'static,
    {
        self.free_space = Box::new(f);
        self
    }
}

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
    pub fn new() -> Self {
        Self {
            agent: Self::agent(CONNECT_TIMEOUT, None, READ_STALL_TIMEOUT),
            user_agent: format!("BetterRecall/{}", env!("CARGO_PKG_VERSION")),
            retry_delays: DEFAULT_RETRY_DELAYS.to_vec(),
            stall: StallPolicy::default(),
        }
    }

    pub fn with_answer_timeout(mut self, limit: Duration) -> Self {
        self.agent = Self::agent(limit, Some(limit), limit);
        self
    }

    fn agent(connect: Duration, resolve: Option<Duration>, answer: Duration) -> ureq::Agent {
        let config = ureq::Agent::config_builder()
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_connect(Some(connect))
            .timeout_resolve(resolve)
            .timeout_send_request(Some(answer))
            .timeout_recv_response(Some(answer))
            .tls_config(
                ureq::tls::TlsConfig::builder()
                    .provider(ureq::tls::TlsProvider::NativeTls)
                    .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                    .build(),
            )
            .build();
        ureq::Agent::new_with_config(config)
    }

    pub fn with_stall_policy(mut self, policy: StallPolicy) -> Self {
        self.stall = policy;
        self
    }

    pub fn with_retry_delays(mut self, delays: Vec<Duration>) -> Self {
        self.retry_delays = delays;
        self
    }

    pub fn download_file(
        &self,
        url: &str,
        dest: &Path,
        expected_size: u64,
        expected_sha256: &str,
        progress: &dyn FetchProgress,
        cancel: &dyn Fn() -> bool,
    ) -> Result<(), FetchError> {
        let online = Cell::new(false);
        self.download_file_in_run(url, dest, expected_size, expected_sha256, progress, cancel, &online)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn download_file_in_run(
        &self,
        url: &str,
        dest: &Path,
        expected_size: u64,
        expected_sha256: &str,
        progress: &dyn FetchProgress,
        cancel: &dyn Fn() -> bool,
        online: &Cell<bool>,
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
        let mut retried_416 = false;
        let mut attempt = 0usize;
        let mut send_range = true;
        let mut bad_ranges = 0u32;
        let mut best_len = existing_part_len(&part)?.min(expected_size);
        let mut connections = 0usize;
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
                    if !online.get() && attempt == 0 {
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
            online.set(true);

            let status = resp.status().as_u16();
            if status == 416 && !retried_416 {
                retried_416 = true;
                remove_file_if_exists(&part)?;
                continue;
            }
            if (500..600).contains(&status) || matches!(status, 408 | 429) {
                let wait = retry_after(&resp);
                drop(resp);
                if self.backoff_at_least(&mut attempt, wait, cancel)? {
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

            if status == 200
                && resume_from > 0
                && !resp.headers().contains_key("content-encoding")
                && resp
                    .headers()
                    .get("content-length")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.trim().parse::<u64>().ok())
                    .is_some_and(|n| n != expected_size)
            {
                return Err(FetchError::Verify {
                    path: dest.to_path_buf(),
                });
            }

            let appending = status == 206 && range_header.is_some();
            let mut hasher = Sha256::new();
            let mut written: u64 = 0;

            let mut out = if appending {
                let hashed_bytes = match carried.take() {
                    Some((h, n)) if n == resume_from => {
                        hasher = h;
                        n
                    }
                    _ => hash_existing_part(&part, &mut hasher, cancel)?,
                };
                written = hashed_bytes;
                OpenOptions::new()
                    .append(true)
                    .share_mode(FILE_SHARE_READ.0)
                    .open(&part)
                    .map_err(|e| open_part_err(e, "opening", &part))?
            } else {
                OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .share_mode(FILE_SHARE_READ.0)
                    .open(&part)
                    .map_err(|e| open_part_err(e, "creating", &part))?
            };
            progress.position(written);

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
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
                if let Some(why) = watch.check(Instant::now()) {
                    transfer_err = Some(io::Error::new(io::ErrorKind::TimedOut, why));
                    break;
                }
            }

            out.sync_all()
                .map_err(|e| FetchError::io(format!("flushing {}", part.display()), e))?;
            drop(out);

            if let Some(err) = transfer_err {
                carried = Some((hasher.clone(), written));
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

    fn backoff(&self, attempt: &mut usize, cancel: &dyn Fn() -> bool) -> Result<bool, FetchError> {
        self.backoff_at_least(attempt, Duration::ZERO, cancel)
    }

    fn backoff_at_least(
        &self,
        attempt: &mut usize,
        at_least: Duration,
        cancel: &dyn Fn() -> bool,
    ) -> Result<bool, FetchError> {
        let Some(&delay) = self.retry_delays.get(*attempt) else {
            return Ok(false);
        };
        sleep_cancellable(delay.max(at_least), cancel)?;
        *attempt += 1;
        Ok(true)
    }

    pub fn get_bytes(
        &self,
        url: &str,
        max_bytes: usize,
        headers: &[(&str, &str)],
    ) -> Result<Vec<u8>, FetchError> {
        self.get_bytes_cancellable(url, max_bytes, headers, &|| false)
    }

    pub fn get_bytes_cancellable(
        &self,
        url: &str,
        max_bytes: usize,
        headers: &[(&str, &str)],
        cancel: &dyn Fn() -> bool,
    ) -> Result<Vec<u8>, FetchError> {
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

fn retry_after(resp: &ureq::http::Response<ureq::Body>) -> Duration {
    resp.headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse().ok())
        .map_or(Duration::ZERO, |s| Duration::from_secs(s).min(MAX_RETRY_AFTER))
}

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
                            return;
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

const OFFLINE_WSA_CODES: [i32; 8] = [
    11001,
    11002,
    11003,
    11004,
    10050,
    10051,
    10065,
    10061,
];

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
        host_port.split(']').next().unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    }
}

fn is_allowed_redirect(current: &str, next: &str) -> bool {
    if !is_allowed_url(next) {
        return false;
    }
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
    let max_wait = if opts.wait_for_other_download {
        None
    } else {
        Some(Duration::from_secs(1))
    };
    let _lock = ModelsDirLock::acquire(models_dir, max_wait, cancel)?;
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
    let mut updates: Vec<(&Component, PathBuf)> = Vec::new();

    for comp in &components {
        validate_component_id(&comp.id)?;
        let comp_dir = models_dir.join(&comp.id);
        let staged = update_dir(&comp_dir, comp);
        drop_other_updates(&comp_dir, staged.as_deref())?;
        if let Some(dir) = &staged {
            updates.push((comp, dir.clone()));
        }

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
            if let Some(dir) = &staged {
                keep_part(&part_path(&dest), &part_path(&dir.join(&file.path)));
            }
            if file_matches_catalog(&dest, file.size, &file.sha256, cancel)? {
                skipped_files += 1;
                continue;
            }
            let dest = match &staged {
                Some(dir) => dir.join(&file.path),
                None => dest,
            };
            if staged.is_some() && file_matches_catalog(&dest, file.size, &file.sha256, cancel)? {
                skipped_files += 1;
                continue;
            }
            let part_len = existing_part_len(&part_path(&dest))?;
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

    for (comp, staged) in &updates {
        let ready = staged.join(UPDATE_READY_FILE);
        if ready.is_file() && pending.iter().any(|p| p.component_id == comp.id) {
            switch_back(&models_dir.join(&comp.id), staged, comp, &[])?;
            remove_file_if_exists(&ready)?;
        }
    }

    progress.total(bytes_to_fetch);

    if let Some(source) = &opts.local_source {
        let mut incomplete = Vec::new();
        for item in &pending {
            let src = source.join(item.component_id).join(item.rel_path);
            progress.file(&format!("{}/{}", item.component_id, item.rel_path));
            if !copy_to_part(&src, &item.dest, item.size, item.remaining, progress, cancel)? {
                incomplete.push(item.component_id);
            }
        }
        pending.sort_by_key(|p| incomplete.contains(&p.component_id));
    }

    let mut downloaded_files = 0usize;
    let mut bytes_downloaded = 0u64;
    let online = Cell::new(false);
    for item in pending {
        if cancel() {
            return Err(FetchError::Cancelled);
        }
        let url = join_base_url(&opts.base_url, item.component_id, item.rel_path);
        progress.file(&format!("{}/{}", item.component_id, item.rel_path));
        let fetch = || {
            opts.downloader.download_file_in_run(
                &url,
                &item.dest,
                item.size,
                item.sha256,
                progress,
                cancel,
                &online,
            )
        };
        let part = part_path(&item.dest);
        let resumed = part.exists();
        match fetch() {
            Err(FetchError::Verify { .. }) if resumed && !part.exists() => fetch()?,
            other => other?,
        }
        downloaded_files += 1;
        bytes_downloaded = bytes_downloaded.saturating_add(item.remaining);
    }

    if !updates.is_empty() {
        for (_, staged) in &updates {
            write_synced(&staged.join(UPDATE_READY_FILE))?;
        }
        let mut switched = Ok(());
        let mut switch = || {
            switched = updates
                .iter()
                .try_for_each(|(comp, staged)| switch_update(&models_dir.join(&comp.id), staged, comp));
        };
        match &opts.switch_with {
            Some(run) => run(&mut switch),
            None => switch(),
        }
        switched?;
    }

    Ok(InstallReport {
        downloaded_files,
        skipped_files,
        bytes_downloaded,
    })
}

pub(crate) const UPDATE_DIR_PREFIX: &str = ".update-";
pub(crate) const UPDATE_READY_FILE: &str = "ready";
pub(crate) const UPDATE_OLD_DIR: &str = ".old";
const SWITCH_RETRY_FOR: Duration = Duration::from_secs(5);

fn own_update_dir(comp_dir: &Path, comp: &Component) -> Option<PathBuf> {
    let manifest = comp.files.iter().find(|f| f.path == "manifest.json")?;
    Some(comp_dir.join(format!("{UPDATE_DIR_PREFIX}{}", manifest.sha256.get(..12).unwrap_or("0"))))
}

pub(crate) fn update_dir(comp_dir: &Path, comp: &Component) -> Option<PathBuf> {
    let dir = own_update_dir(comp_dir, comp)?;
    let is_cut = || is_update_ready(&dir) && !comp_dir.join("manifest.json").exists();
    (crate::selection::old_manifest_in_use(comp_dir, comp) || is_cut()).then_some(dir)
}

pub(crate) fn drop_other_updates(comp_dir: &Path, current: Option<&Path>) -> Result<(), FetchError> {
    for dir in crate::selection::update_dirs(comp_dir) {
        if Some(dir.as_path()) != current {
            fs::remove_dir_all(&dir)
                .map_err(|e| FetchError::io(format!("removing {}", dir.display()), e))?;
        }
    }
    Ok(())
}

pub(crate) fn write_synced(path: &Path) -> Result<(), FetchError> {
    path.parent()
        .map_or(Ok(()), fs::create_dir_all)
        .and_then(|()| File::create(path))
        .and_then(|f| f.sync_all())
        .map_err(|e| FetchError::io(format!("creating {}", path.display()), e))
}

fn switch_order(comp: &Component) -> impl DoubleEndedIterator<Item = &crate::CatalogFile> {
    let last = |f: &&crate::CatalogFile| f.path == "manifest.json";
    comp.files.iter().filter(move |f| !last(f)).chain(comp.files.iter().filter(last))
}

pub(crate) fn move_in_switch(from: &Path, to: &Path, model_file: &Path, started: Instant) -> Result<(), FetchError> {
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent).map_err(|e| FetchError::io(format!("creating {}", parent.display()), e))?;
    }
    loop {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) if is_replace_blocked(&e) => {
                if started.elapsed() >= SWITCH_RETRY_FOR {
                    return Err(FetchError::FileOpen { path: model_file.to_path_buf() });
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => return Err(FetchError::io(format!("moving {} to {}", from.display(), to.display()), e)),
        }
    }
}

fn switch_update(comp_dir: &Path, staged: &Path, comp: &Component) -> Result<(), FetchError> {
    let started = Instant::now();
    let mut added: Vec<&str> = Vec::new();
    let put = |path: &str| {
        let (from, to, old) = (staged.join(path), comp_dir.join(path), staged.join(UPDATE_OLD_DIR).join(path));
        if to.is_file() && !old.exists() {
            move_in_switch(&to, &old, &to, started)?;
        }
        move_in_switch(&from, &to, &to, started)
    };
    for file in switch_order(comp) {
        validate_rel_path(&file.path)?;
        if !staged.join(&file.path).is_file() {
            continue;
        }
        let is_new = !comp_dir.join(&file.path).exists();
        if let Err(e) = put(&file.path) {
            if switch_back(comp_dir, staged, comp, &added).is_err() {
                let _ = fs::remove_file(comp_dir.join("manifest.json"));
            }
            return Err(e);
        }
        if is_new {
            added.push(&file.path);
        }
    }
    let _ = fs::remove_file(staged.join(UPDATE_READY_FILE));
    let _ = fs::remove_dir_all(staged);
    Ok(())
}

fn switch_back(comp_dir: &Path, staged: &Path, comp: &Component, added: &[&str]) -> Result<(), FetchError> {
    let started = Instant::now();
    for file in switch_order(comp).rev() {
        validate_rel_path(&file.path)?;
        let (new, now) = (staged.join(&file.path), comp_dir.join(&file.path));
        let old = staged.join(UPDATE_OLD_DIR).join(&file.path);
        let had_old = old.is_file();
        if (had_old || added.contains(&file.path.as_str())) && now.is_file() && !new.exists() {
            move_in_switch(&now, &new, &now, started)?;
        }
        if had_old {
            move_in_switch(&old, &now, &now, started)?;
        }
    }
    Ok(())
}

pub(crate) fn undo_update(comp_dir: &Path, comp: &Component) -> Result<(), FetchError> {
    undo_update_in(comp_dir, update_dir(comp_dir, comp), comp)
}

fn undo_update_in(comp_dir: &Path, staged: Option<PathBuf>, comp: &Component) -> Result<(), FetchError> {
    if let Some(staged) = staged.filter(|d| d.exists()) {
        switch_back(comp_dir, &staged, comp, &[])?;
    }
    drop_other_updates(comp_dir, None)
}

fn undo_damaged(comp_dir: &Path, staged: PathBuf, comp: &Component) -> Result<(), FetchError> {
    undo_update_in(comp_dir, Some(staged), comp)?;
    let manifest = comp_dir.join("manifest.json");
    if manifest.is_file() && !crate::selection::old_manifest_in_use(comp_dir, comp) {
        fs::remove_file(&manifest).map_err(|e| FetchError::io(format!("removing {}", manifest.display()), e))?;
    }
    Ok(())
}

fn keep_part(old_part: &Path, staged_part: &Path) {
    if old_part.is_file()
        && (staged_part.exists()
            || staged_part.parent().is_none_or(|p| fs::create_dir_all(p).is_err())
            || fs::rename(old_part, staged_part).is_err())
    {
        let _ = fs::remove_file(old_part);
    }
}

pub fn finish_model_updates(models_dir: &Path, catalog: &Catalog) -> Result<Vec<String>, FetchError> {
    if open_updates(models_dir, catalog).is_empty() {
        return Ok(Vec::new());
    }
    let Some(lock) = ModelsDirLock::try_acquire(models_dir)? else {
        return Err(FetchError::InUse);
    };
    finish_updates_held(models_dir, catalog, &|_| false, &lock)
}

fn damaged_file(
    comp_dir: &Path,
    staged: &Path,
    comp: &Component,
    selection: &crate::selection::Selection,
) -> Result<Option<PathBuf>, FetchError> {
    for file in &comp.files {
        validate_rel_path(&file.path)?;
        let new = staged.join(&file.path);
        let path = if new.exists() {
            new
        } else if staged.join(UPDATE_OLD_DIR).join(&file.path).exists() || selection.wants_file(&comp.id, file) {
            comp_dir.join(&file.path)
        } else {
            continue;
        };
        if !file_matches_catalog(&path, file.size, &file.sha256, &|| false)? {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

fn is_update_ready(dir: &Path) -> bool {
    dir.join(UPDATE_READY_FILE).is_file()
}

fn open_updates<'a>(models_dir: &Path, catalog: &'a Catalog) -> Vec<&'a Component> {
    catalog
        .components
        .iter()
        .filter(|c| validate_component_id(&c.id).is_ok())
        .filter(|c| {
            let dirs = crate::selection::update_dirs(&models_dir.join(&c.id));
            !dirs.is_empty() && {
                let current = update_dir(&models_dir.join(&c.id), c);
                current.as_deref().is_some_and(is_update_ready) || dirs.iter().any(|d| Some(d) != current.as_ref())
            }
        })
        .collect()
}

pub(crate) fn finish_updates_held(
    models_dir: &Path,
    catalog: &Catalog,
    is_checked: &dyn Fn(&str) -> bool,
    _lock: &ModelsDirLock,
) -> Result<Vec<String>, FetchError> {
    let mut done = Vec::new();
    let mut failed = None;
    let selection = crate::selection::Selection::load(models_dir);
    for comp in open_updates(models_dir, catalog) {
        let comp_dir = models_dir.join(&comp.id);
        let staged = own_update_dir(&comp_dir, comp).filter(|d| is_update_ready(d)).or_else(|| update_dir(&comp_dir, comp));
        let res = drop_other_updates(&comp_dir, staged.as_deref()).and_then(|()| match staged.filter(|d| is_update_ready(d)) {
            Some(dir) => {
                let damaged = if is_checked(&comp.id) { None } else { damaged_file(&comp_dir, &dir, comp, &selection)? };
                if let Some(path) = damaged {
                    return undo_damaged(&comp_dir, dir, comp).and(Err(FetchError::Verify { path }));
                }
                switch_update(&comp_dir, &dir, comp).map(|()| done.push(comp.id.clone()))
            }
            None => Ok(()),
        });
        if let Err(e) = res {
            failed.get_or_insert(e);
        }
    }
    failed.map_or(Ok(done), Err)
}

pub fn remove_components(models_dir: &Path, ids: &[&str]) -> Result<(), FetchError> {
    let catalog = Catalog::embedded()?;
    remove_components_from_catalog(models_dir, &catalog, ids)
}

pub fn remove_components_from_catalog(
    models_dir: &Path,
    catalog: &Catalog,
    ids: &[&str],
) -> Result<(), FetchError> {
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
        match remove_dir_patiently(&target, REMOVE_WAIT) {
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

pub fn installed_state(models_dir: &Path, catalog: &Catalog) -> Vec<(String, ComponentState)> {
    let selection = crate::selection::Selection::load(models_dir);
    catalog
        .components
        .iter()
        .map(|comp| {
            let state = component_state(models_dir, comp, &selection);
            (comp.id.clone(), state)
        })
        .collect()
}

pub fn outdated_files<'a>(models_dir: &Path, comp: &'a Component) -> Vec<&'a str> {
    let selection = crate::selection::Selection::load(models_dir);
    let comp_dir = models_dir.join(&comp.id);
    let installed: serde_json::Value = fs::read(comp_dir.join("manifest.json"))
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .unwrap_or_default();
    let installed_sha = |path: &str| {
        installed["files"]
            .as_array()?
            .iter()
            .find(|f| f["file"].as_str() == Some(path))?["sha256"]
            .as_str()
    };
    comp.files
        .iter()
        .filter(|f| selection.wants_file(&comp.id, f))
        .filter(|f| {
            let path = comp_dir.join(&f.path);
            if f.path == "manifest.json" {
                return !file_matches_catalog(&path, f.size, &f.sha256, &|| false).unwrap_or(false);
            }
            !fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() == f.size)
                || installed_sha(&f.path).is_some_and(|sha| !sha.eq_ignore_ascii_case(&f.sha256))
        })
        .map(|f| f.path.as_str())
        .collect()
}

pub fn remaining_bytes(models_dir: &Path, comp: &Component, verify_hash: bool) -> u64 {
    let selection = crate::selection::Selection::load(models_dir);
    remaining_bytes_with(models_dir, comp, &selection, verify_hash)
}

pub fn remaining_bytes_with(
    models_dir: &Path,
    comp: &Component,
    selection: &crate::selection::Selection,
    verify_hash: bool,
) -> u64 {
    let comp_dir = models_dir.join(&comp.id);
    if !selection.wants_component(&comp.id) {
        return 0;
    }
    let staged = update_dir(&comp_dir, comp);
    let done = |dest: &Path, f: &crate::CatalogFile| {
        if verify_hash {
            file_matches_catalog(dest, f.size, &f.sha256, &|| false).unwrap_or(false)
        } else {
            fs::metadata(dest).is_ok_and(|m| m.is_file() && m.len() == f.size)
        }
    };
    comp.files
        .iter()
        .filter(|f| selection.wants_file(&comp.id, f))
        .map(|f| {
            let mut dest = comp_dir.join(&f.path);
            if done(&dest, f) {
                return 0;
            }
            if let Some(dir) = &staged {
                dest = dir.join(&f.path);
                if done(&dest, f) {
                    return 0;
                }
            }
            let part_len = fs::metadata(part_path(&dest))
                .or_else(|_| fs::metadata(part_path(&comp_dir.join(&f.path))))
                .map_or(0, |m| m.len());
            if part_len <= f.size {
                f.size - part_len
            } else {
                f.size
            }
        })
        .fold(0u64, u64::saturating_add)
}

fn variant_group(f: &crate::CatalogFile) -> &str {
    let stem = f.path.split('.').next().unwrap_or(&f.path);
    let several = f.backend.is_some() || f.path.ends_with(".onnx");
    match (several, stem.starts_with("rec-")) {
        (true, true) => "rec",
        (true, false) => stem,
        (false, _) => &f.path,
    }
}

fn openvino_twin<'a>(comp: &'a Component, f: &crate::CatalogFile) -> Option<&'a crate::CatalogFile> {
    f.backend?;
    let (stem, ext) = f.path.rsplit_once('.')?;
    let other = match ext {
        "xml" => "bin",
        "bin" => "xml",
        _ => return None,
    };
    let path = format!("{stem}.{other}");
    comp.files.iter().find(|t| t.path == path)
}

fn files_present(comp_dir: &Path, comp: &Component, selection: &crate::selection::Selection) -> bool {
    let mut found: std::collections::BTreeMap<&str, bool> = std::collections::BTreeMap::new();
    let here = |f: &crate::CatalogFile| match fs::metadata(comp_dir.join(&f.path)) {
        Ok(m) => m.is_file() && m.len() == f.size,
        Err(e) => e.kind() != io::ErrorKind::NotFound,
    };
    let side = ["LICENSE", "manifest.json", "bench_report.json"];
    for f in comp.files.iter().filter(|f| !side.contains(&f.path.as_str())) {
        let wanted = selection.wants_file(&comp.id, f);
        if here(f) && openvino_twin(comp, f).is_none_or(here) {
            found.insert(variant_group(f), true);
        } else if wanted {
            if !here(f) && comp_dir.join(&f.path).exists() {
                return false;
            }
            found.entry(variant_group(f)).or_insert(false);
        }
    }
    found.into_values().all(|ok| ok)
}

fn component_state(
    models_dir: &Path,
    comp: &Component,
    selection: &crate::selection::Selection,
) -> ComponentState {
    let comp_dir = models_dir.join(&comp.id);
    if !comp_dir.is_dir() {
        return ComponentState::Missing;
    }

    if let Some(manifest) = comp.files.iter().find(|f| f.path == "manifest.json") {
        let manifest_path = comp_dir.join("manifest.json");
        if file_matches_catalog(&manifest_path, manifest.size, &manifest.sha256, &|| false)
            .unwrap_or(false)
            && files_present(&comp_dir, comp, selection)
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
    // SAFETY: wide is NUL-terminated UTF-16 and free_available is a valid stack out-pointer.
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

pub(crate) fn part_path(dest: &Path) -> PathBuf {
    let mut os = dest.as_os_str().to_os_string();
    os.push(".part");
    PathBuf::from(os)
}

pub(crate) fn existing_part_len(part: &Path) -> Result<u64, FetchError> {
    match fs::metadata(part) {
        Ok(meta) => Ok(meta.len()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(FetchError::io(
            format!("reading metadata for {}", part.display()),
            e,
        )),
    }
}

pub(crate) fn copy_to_part(
    src: &Path,
    dest: &Path,
    size: u64,
    counted: u64,
    progress: &dyn FetchProgress,
    cancel: &dyn Fn() -> bool,
) -> Result<bool, FetchError> {
    let part = part_path(dest);
    if size > 0 && existing_part_len(&part)? == size {
        return Ok(true);
    }
    if !fs::metadata(src).is_ok_and(|m| m.is_file() && m.len() == size) {
        return Ok(false);
    }
    let Ok(mut from) = File::open(src) else {
        return Ok(false);
    };
    let write_error = |e| FetchError::io(format!("writing {}", part.display()), e);
    if let Some(parent) = part.parent() {
        fs::create_dir_all(parent).map_err(write_error)?;
    }
    let mut to = File::create(&part).map_err(write_error)?;
    let mut buf = vec![0u8; IO_BUF_LEN];
    let mut left = counted;
    loop {
        if cancel() {
            return Err(FetchError::Cancelled);
        }
        let n = match from.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => {
                drop(to);
                remove_file_if_exists(&part)?;
                return Ok(false);
            }
        };
        to.write_all(&buf[..n]).map_err(write_error)?;
        let step = left.min(n as u64);
        left -= step;
        progress.bytes(step);
    }
    to.sync_all().map_err(write_error)?;
    Ok(existing_part_len(&part)? == size)
}

fn is_in_use_error(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(32 | 33))
}

fn remove_file_if_exists(path: &Path) -> Result<(), FetchError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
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

pub(crate) const REMOVE_WAIT: Duration = Duration::from_secs(5);

pub(crate) fn remove_dir_patiently(dir: &Path, limit: Duration) -> io::Result<()> {
    let deadline = Instant::now() + limit;
    loop {
        match fs::remove_dir_all(dir) {
            Err(e) if matches!(e.raw_os_error(), Some(5 | 32 | 33 | 145)) && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(100));
            }
            done => return done,
        }
    }
}

pub(crate) fn is_replace_blocked(e: &io::Error) -> bool {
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

    #[test]
    fn rename_over_an_open_file_is_file_open_and_keeps_the_part() {
        let _why = br_testwhy::why!("9524fd3: replacing an open model file failed as generic I/O; rename_part returns FileOpen and keeps the verified .part for retry");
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
    fn a_folder_still_open_for_a_moment_is_removed_anyway() {
        let _why = br_testwhy::why!("B18: Uninstall of a model failed with 'used by another process' because the worker needed 0.2 s more to end; the removal waits for the files instead of failing at once");
        use std::os::windows::fs::OpenOptionsExt;
        let dir = std::env::var_os("BR_TEST_TMP")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(format!("br-fetch-b18-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("model.onnx"), b"x").unwrap();
        let held = fs::OpenOptions::new().read(true).share_mode(0).open(dir.join("model.onnx")).unwrap();
        assert!(remove_dir_patiently(&dir, Duration::ZERO).is_err(), "a file that stays open is still an error");
        let t = thread::spawn(move || {
            thread::sleep(Duration::from_millis(400));
            drop(held);
        });
        remove_dir_patiently(&dir, Duration::from_secs(10)).unwrap();
        t.join().unwrap();
        assert!(!dir.exists());
    }

    #[test]
    fn content_range_parses_and_rejects_junk() {
        let _why = br_testwhy::why!("aebd9e8: resumable Range downloads must parse strict Content-Range headers and reject malformed or unsized ranges (agents.md 2.6)");
        assert_eq!(parse_content_range("bytes 100-199/200"), Some((100, 199, 200)));
        assert_eq!(parse_content_range(" bytes 0-0/1 "), Some((0, 0, 1)));
        assert_eq!(parse_content_range("bytes 0-99/*"), None);
        assert_eq!(parse_content_range("bytes */200"), None);
        assert_eq!(parse_content_range("items 0-1/2"), None);
        assert_eq!(parse_content_range(""), None);
    }

    #[test]
    fn stall_watch_idle_timeout() {
        let _why = br_testwhy::why!("aebd9e8: update installer downloads hung at 0 Mbps; StallWatch triggers reconnect after idle_timeout with no bytes (agents.md 2.6)");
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
        let _why = br_testwhy::why!("aebd9e8: trickling GitHub asset downloads stalled indefinitely; StallWatch triggers reconnect when average rate drops below floor (agents.md 2.6)");
        let t0 = Instant::now();
        let policy = StallPolicy {
            idle_timeout: Duration::from_secs(20),
            min_rate: Some((1000, Duration::from_secs(10))),
            ..StallPolicy::default()
        };
        let mut w = StallWatch::new(policy, t0);
        for s in 1..=10 {
            w.on_data(1000, t0 + Duration::from_secs(s));
        }
        assert!(w.check(t0 + Duration::from_secs(10)).is_none());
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
        let _why = br_testwhy::why!("09d4c6e (L14): slow links reconnected every 30 s under the full throughput floor; use 1/16 floor until full floor is reached once");
        let t0 = Instant::now();
        let policy = StallPolicy {
            idle_timeout: Duration::from_secs(20),
            min_rate: Some((1600, Duration::from_secs(10))),
            ..StallPolicy::default()
        };
        let mut w = StallWatch::new(policy, t0);
        for s in 1..=60 {
            w.on_data(500, t0 + Duration::from_secs(s));
            assert!(w.check(t0 + Duration::from_secs(s)).is_none(), "s={s}");
        }
        let mut w = StallWatch::new(policy, t0);
        for s in 1..=10 {
            w.on_data(10, t0 + Duration::from_secs(s));
        }
        assert!(w.check(t0 + Duration::from_secs(10)).is_some());
    }

    #[test]
    fn default_stall_policy_matches_old_behaviour() {
        let _why = br_testwhy::why!("aebd9e8: default model download stall policy keeps 60 s idle timeout and no throughput floor (agents.md 2.6)");
        let p = StallPolicy::default();
        assert_eq!(p.idle_timeout, Duration::from_secs(60));
        assert!(p.min_rate.is_none());
        assert!(!p.reset_retries_on_progress);
        assert!(p.max_body_time.is_none());
    }

    #[test]
    fn dns_failure_counts_as_offline_o1() {
        let _why = br_testwhy::why!("8d46ade (O1): offline installs reported broken download (exit 9) on WSAHOST_NOT_FOUND 11001; Winsock lookup/network codes classify as Offline");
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
        let _why = br_testwhy::why!("bddd1bf (S7-7): redirects could downgrade https to loopback http or resolve query slashes as paths; block downgrades and strip query/fragment");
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
