// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Log file writer of the agent, the app and the worker.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{LazyLock, Mutex, TryLockError};
use std::time::Duration;

use chrono::{DateTime, FixedOffset, Local};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_STANDARD_INFO, FileStandardInfo,
    GetFileInformationByHandleEx,
};

use crate::full_path;
use crate::logfiles::{self, is_over_limit, pick_log_path, prune_log_dir, prune_logs};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum LogLevel {
    Debug = 0,
    Info = 1,
    Warn = 2,
    Error = 3,
}

impl LogLevel {
    fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Debug,
            2 => Self::Warn,
            3 => Self::Error,
            _ => Self::Info,
        }
    }

    fn tag(self) -> &'static str {
        match self {
            Self::Debug => "DBG",
            Self::Info => "INF",
            Self::Warn => "WRN",
            Self::Error => "ERR",
        }
    }
}

pub struct Log;

static GLOBAL_LEVEL: AtomicU8 = AtomicU8::new(LogLevel::Info as u8);

fn global_sink() -> &'static Mutex<LogSink> {
    static SINK: LazyLock<Mutex<LogSink>> = LazyLock::new(|| Mutex::new(LogSink::new()));
    &SINK
}

impl Log {
    pub const MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;
    pub const KEEP_FILES: usize = 14;

    pub fn level() -> LogLevel {
        LogLevel::from_u8(GLOBAL_LEVEL.load(Ordering::Relaxed))
    }

    pub fn set_level(level: LogLevel) {
        GLOBAL_LEVEL.store(level as u8, Ordering::Relaxed);
        if let Ok(mut s) = global_sink().lock() {
            s.set_level(level);
        }
    }

    pub fn initialized() -> bool {
        global_sink()
            .lock()
            .map(|s| s.initialized())
            .unwrap_or(false)
    }

    pub fn debug_enabled() -> bool {
        Self::level() == LogLevel::Debug
    }

    pub fn init(logs_dir: impl Into<PathBuf>, prefix: impl Into<String>) {
        Self::init_with_id(logs_dir, prefix, thread_id);
    }

    pub fn init_with_id(logs_dir: impl Into<PathBuf>, prefix: impl Into<String>, id: IdFn) {
        if let Ok(mut s) = global_sink().lock() {
            s.id = id;
            s.init(Some(logs_dir.into()), prefix.into());
        }
        crate::panic_report::install(Self::write_panic_line);
    }

    fn write_panic_line(line: &str) {
        // LOCK: try_lock with a bounded wait so a panic raised while this thread holds the sink cannot deadlock.
        for _ in 0..50 {
            match global_sink().try_lock() {
                Ok(mut s) => return s.write(LogLevel::Error, line, None),
                Err(TryLockError::Poisoned(p)) => {
                    return p.into_inner().write(LogLevel::Error, line, None);
                }
                Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    }

    pub fn disable() {
        if let Ok(mut s) = global_sink().lock() {
            s.init(None, "core".to_string());
        }
    }

    pub fn parse_level(s: Option<&str>) -> LogLevel {
        match s.map(|v| v.to_ascii_lowercase()).as_deref() {
            Some("debug") => LogLevel::Debug,
            Some("warn") => LogLevel::Warn,
            Some("error") => LogLevel::Error,
            _ => LogLevel::Info,
        }
    }

    pub fn debug(msg: &str) {
        Self::write(LogLevel::Debug, msg, None);
    }

    pub fn info(msg: &str) {
        Self::write(LogLevel::Info, msg, None);
    }

    pub fn warn(msg: &str) {
        Self::write(LogLevel::Warn, msg, None);
    }

    pub fn warn_err(msg: &str, err_kind: &str) {
        Self::write(LogLevel::Warn, msg, Some(err_kind));
    }

    pub fn error(msg: &str) {
        Self::write(LogLevel::Error, msg, None);
    }

    pub fn error_err(msg: &str, err_kind: &str) {
        Self::write(LogLevel::Error, msg, Some(err_kind));
    }

    pub fn stamp(t: DateTime<FixedOffset>) -> String {
        t.format("%Y-%m-%dT%H:%M:%S%.3f%:z").to_string()
    }

    fn write(level: LogLevel, msg: &str, err_kind: Option<&str>) {
        // LOCK: Check atomic GLOBAL_LEVEL before acquiring global_sink so filtered log calls skip mutex contention.
        if (level as u8) < GLOBAL_LEVEL.load(Ordering::Relaxed) {
            return;
        }
        if let Ok(mut s) = global_sink().lock() {
            s.write(level, msg, err_kind);
        }
    }
}

type ClockFn = Box<dyn Fn() -> DateTime<FixedOffset> + Send>;
pub type IdFn = fn() -> String;

pub struct LogSink {
    id: IdFn,
    now: ClockFn,
    dir: Option<PathBuf>,
    prefix: String,
    level: LogLevel,
    writer: Option<File>,
    current_path: Option<PathBuf>,
    current_day: Option<String>,
}

impl Default for LogSink {
    fn default() -> Self {
        Self::new()
    }
}

impl LogSink {
    pub fn new() -> Self {
        Self::with_clock(|| Local::now().fixed_offset())
    }

    pub fn with_clock<F>(clock: F) -> Self
    where
        F: Fn() -> DateTime<FixedOffset> + Send + 'static,
    {
        Self {
            id: thread_id,
            now: Box::new(clock),
            dir: None,
            prefix: "core".to_string(),
            level: LogLevel::Info,
            writer: None,
            current_path: None,
            current_day: None,
        }
    }

    pub fn initialized(&self) -> bool {
        self.dir.is_some()
    }

    pub fn level(&self) -> LogLevel {
        self.level
    }

    pub fn set_level(&mut self, level: LogLevel) {
        self.level = level;
    }

    pub fn init(&mut self, logs_dir: Option<PathBuf>, prefix: String) {
        self.close_writer();
        self.prefix = prefix;
        let Some(dir) = logs_dir else {
            self.dir = None;
            return;
        };
        let resolved = full_path(&dir).unwrap_or(dir);
        self.dir = Some(resolved.clone());
        let _ = fs::create_dir_all(&resolved);
        self.prune_locked();
    }

    pub fn write(&mut self, level: LogLevel, msg: &str, err_kind: Option<&str>) {
        if level < self.level {
            return;
        }
        let Some(dir) = self.dir.clone() else {
            return;
        };
        let now = (self.now)();
        let mut line = format!("{} {} {} {msg}", Log::stamp(now), level.tag(), (self.id)());
        if let Some(kind) = err_kind {
            line.push_str(" | ");
            line.push_str(kind);
        }
        line.push_str("\r\n");

        let day = now.format("%Y%m%d").to_string();
        let need_rotate = self.writer.is_none()
            || self.current_day.as_deref() != Some(day.as_str())
            || self.writer.as_ref().is_some_and(is_full_or_deleted);

        if need_rotate {
            self.close_writer();
            let path = pick_log_path(&dir, &self.prefix, &day, now, |p| is_over_limit(p, Log::MAX_FILE_BYTES));
            let share = (FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).0;
            if let Ok(f) = OpenOptions::new()
                .create(true)
                .append(true)
                .share_mode(share)
                .open(&path)
            {
                self.writer = Some(f);
                self.current_path = Some(path);
                self.current_day = Some(day);
                self.prune_locked();
            }
        }
        if let Some(ref mut f) = self.writer {
            let _ = f.write_all(line.as_bytes());
            let _ = f.flush();
        }
    }

    fn close_writer(&mut self) {
        self.writer = None;
        self.current_path = None;
        self.current_day = None;
    }

    fn prune_locked(&self) {
        if let Some(ref dir) = self.dir {
            prune_logs(dir, &self.prefix, self.current_path.as_deref(), Log::KEEP_FILES);
            prune_log_dir(
                dir,
                self.current_path.as_deref(),
                system_time((self.now)()),
                logfiles::MAX_AGE,
                logfiles::MAX_TOTAL_BYTES,
            );
        }
    }
}

fn is_full_or_deleted(f: &File) -> bool {
    let mut info = FILE_STANDARD_INFO::default();
    // SAFETY: f is an open file handle and info is a FILE_STANDARD_INFO of the size passed.
    unsafe {
        GetFileInformationByHandleEx(
            HANDLE(f.as_raw_handle()),
            FileStandardInfo,
            (&raw mut info).cast(),
            size_of::<FILE_STANDARD_INFO>() as u32,
        )
    }
    .is_ok()
        && (info.DeletePending || info.NumberOfLinks == 0 || info.EndOfFile as u64 >= Log::MAX_FILE_BYTES)
}

fn system_time(t: DateTime<FixedOffset>) -> std::time::SystemTime {
    let ms = t.timestamp_millis().max(0) as u64;
    std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(ms)
}

fn thread_id() -> String {
    let s = format!("{:?}", std::thread::current().id());
    s.trim_start_matches("ThreadId(").trim_end_matches(')').to_string()
}
