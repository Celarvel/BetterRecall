// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{LazyLock, Mutex, TryLockError};
use std::time::Duration;

use br_contracts::full_path;
use br_contracts::logfiles::{self, pick_log_path, prune_log_dir, prune_logs};
use chrono::{DateTime, FixedOffset, Local};

pub struct Log;

impl Log {
    pub const MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;
    pub const KEEP_FILES: usize = 14;

    pub fn init(logs_dir: Option<PathBuf>, level: &str) {
        let lvl = match level {
            "debug" => 0,
            "warn" => 2,
            "error" => 3,
            _ => 1,
        };
        LEVEL.store(lvl, Ordering::Relaxed);
        sink().lock().expect("log lock").init(logs_dir, level);
        br_contracts::panic_report::install(Self::write_panic_line);
    }

    fn write_panic_line(line: &str) {
        // LOCK: try_lock with a bounded wait so a panic raised while this thread holds the sink cannot deadlock.
        for _ in 0..50 {
            match sink().try_lock() {
                Ok(mut s) => return s.write(3, "ERR", line),
                Err(TryLockError::Poisoned(p)) => return p.into_inner().write(3, "ERR", line),
                Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    }

    pub fn debug_enabled() -> bool {
        LEVEL.load(Ordering::Relaxed) == 0
    }

    pub fn debug(m: &str) {
        sink().lock().expect("log lock").write(0, "DBG", m);
    }

    pub fn info(m: &str) {
        sink().lock().expect("log lock").write(1, "INF", m);
    }

    pub fn warn(m: &str) {
        sink().lock().expect("log lock").write(2, "WRN", m);
    }

    pub fn error(m: &str) {
        sink().lock().expect("log lock").write(3, "ERR", m);
    }
}

static LEVEL: AtomicU8 = AtomicU8::new(1);

fn sink() -> &'static Mutex<LogSink> {
    static SINK: LazyLock<Mutex<LogSink>> = LazyLock::new(|| Mutex::new(LogSink::new()));
    &SINK
}

type ClockFn = Box<dyn Fn() -> DateTime<FixedOffset> + Send>;

pub struct LogSink {
    now: ClockFn,
    dir: Option<PathBuf>,
    level: u8,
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
            now: Box::new(clock),
            dir: None,
            level: 1,
            current_path: None,
            current_day: None,
        }
    }

    pub fn init(&mut self, logs_dir: Option<PathBuf>, level: &str) {
        self.level = match level {
            "debug" => 0,
            "warn" => 2,
            "error" => 3,
            _ => 1,
        };
        self.current_path = None;
        self.current_day = None;
        let Some(dir) = logs_dir else {
            self.dir = None;
            return;
        };
        let resolved = full_path(&dir).unwrap_or(dir);
        if fs::create_dir_all(&resolved).is_err() {
            self.dir = None;
            return;
        }
        self.dir = Some(resolved);
        self.prune_locked();
    }

    pub fn write(&mut self, lvl: u8, tag: &str, m: &str) {
        if lvl < self.level {
            return;
        }
        let Some(ref dir) = self.dir else {
            return;
        };
        let now = (self.now)();
        let pid = std::process::id();
        let line = format!(
            "{} {tag} [{pid}] {m}\r\n",
            now.format("%Y-%m-%dT%H:%M:%S%.3f%:z")
        );
        let day = now.format("%Y%m%d").to_string();
        let need_pick = self.current_path.is_none()
            || self.current_day.as_deref() != Some(day.as_str())
            || self.current_path.as_deref().is_some_and(is_over_limit);
        if need_pick {
            self.current_path = Some(pick_log_path(dir, "worker", &day, now, is_over_limit));
            self.current_day = Some(day);
        }
        if let Some(ref path) = self.current_path
            && let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path)
        {
            let _ = f.write_all(line.as_bytes());
        }
        if need_pick {
            self.prune_locked();
        }
    }

    fn prune_locked(&self) {
        if let Some(ref dir) = self.dir {
            prune_logs(dir, "worker", self.current_path.as_deref(), Log::KEEP_FILES);
            let now = (self.now)();
            let ms = now.timestamp_millis().max(0) as u64;
            prune_log_dir(
                dir,
                self.current_path.as_deref(),
                std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(ms),
                logfiles::MAX_AGE,
                logfiles::MAX_TOTAL_BYTES,
            );
        }
    }
}

fn is_over_limit(path: &Path) -> bool {
    logfiles::is_over_limit(path, Log::MAX_FILE_BYTES, true)
}
