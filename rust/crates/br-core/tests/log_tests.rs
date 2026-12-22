// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

mod common;

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use br_core::{Log, LogLevel, LogSink};
use chrono::{DateTime, Duration as ChronoDuration, FixedOffset, NaiveDate, Utc};

struct ScopedDir {
    path: PathBuf,
}

impl ScopedDir {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = common::test_tmp_root()
            .join("br-core-log")
            .join(format!("{tag}-{}-{id}", std::process::id()));
        fs::create_dir_all(&path).expect("create log test dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScopedDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn to_system_time(dt: DateTime<FixedOffset>) -> SystemTime {
    let secs = dt.timestamp().max(0) as u64;
    SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
}

#[test]
fn core_log_stamps_local_time_with_offset() {
    let _why = br_testwhy::why!("documented: component logs stamp local time with offset yyyy-MM-ddTHH:mm:ss.fffzzz (agents.md 3.2, 3.4)");
    let offset = FixedOffset::east_opt(7 * 3600).unwrap();
    let naive = NaiveDate::from_ymd_opt(2026, 11, 16)
        .unwrap()
        .and_hms_milli_opt(4, 5, 6, 789)
        .unwrap();
    let t = DateTime::<FixedOffset>::from_naive_utc_and_offset(naive - ChronoDuration::hours(7), offset);
    assert_eq!("2026-11-16T04:05:06.789+07:00", Log::stamp(t));
}

#[test]
fn log_dir_prunes_after_three_days_and_beyond_50_mib() {
    let _why = br_testwhy::why!("documented: prune_log_dir enforces 3-day age limit and 50 MiB total cap across component logs while keeping current file (agents.md 3.4, System Capabilities)");
    use br_contracts::logfiles::{MAX_AGE, MAX_TOTAL_BYTES, prune_log_dir};
    let dir = ScopedDir::new("age");
    let now = SystemTime::now();
    let day = Duration::from_secs(24 * 3600);
    let mk = |name: &str, age: Duration, len: u64| {
        let p = dir.path().join(name);
        let f = File::create(&p).unwrap();
        f.set_len(len).unwrap();
        f.set_modified(now - age).unwrap();
        p
    };
    mk("agent-20261126.log", day * 6, 10);
    mk("worker-20261128.log", day * 3 + Duration::from_secs(60), 10);
    mk("setup.log", day * 4, 10);
    let cur = mk("agent-20261202.log", day * 9, 10);
    mk("worker-20261201.log", day, 10);
    mk("notes.txt", day * 30, 10);
    assert_eq!(3, prune_log_dir(dir.path(), Some(&cur), now, MAX_AGE, MAX_TOTAL_BYTES));
    let mut left: Vec<String> = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(
        vec!["agent-20261202.log", "notes.txt", "worker-20261201.log"],
        left
    );

    let dir = ScopedDir::new("size");
    let mib = 1024 * 1024;
    let cur = mk_in(dir.path(), "agent-a.log", now - Duration::from_secs(10), 30 * mib);
    mk_in(dir.path(), "worker-b.log", now - Duration::from_secs(20), 15 * mib);
    mk_in(dir.path(), "worker-c.log", now - Duration::from_secs(30), 10 * mib);
    mk_in(dir.path(), "agent-d.log", now - Duration::from_secs(40), 1);
    assert_eq!(2, prune_log_dir(dir.path(), Some(&cur), now, MAX_AGE, MAX_TOTAL_BYTES));
    assert!(dir.path().join("agent-a.log").exists());
    assert!(dir.path().join("worker-b.log").exists());
    assert!(!dir.path().join("worker-c.log").exists());
    assert!(!dir.path().join("agent-d.log").exists());
}

#[test]
fn log_clean_up_keeps_the_privacy_and_integrity_logs() {
    let _why = br_testwhy::why!("s20 B4: prune_log_dir deleted privacy.log and integrity.log after 3 days; they are skipped by name and integrity.log moves aside at 2 MB");
    use br_contracts::logfiles::{MAX_AGE, prune_log_dir};
    let dir = ScopedDir::new("kept");
    let now = SystemTime::now();
    let old = now - Duration::from_secs(30 * 24 * 3600);
    mk_in(dir.path(), "privacy.log", old, 4096);
    mk_in(dir.path(), "integrity.log", old, 4096);
    mk_in(dir.path(), "setup.log", old, 10);
    assert_eq!(1, prune_log_dir(dir.path(), None, now, MAX_AGE, 1024));
    assert!(dir.path().join("privacy.log").exists());
    assert!(dir.path().join("integrity.log").exists());

    mk_in(dir.path(), "integrity.log", now, 3 * 1024 * 1024);
    assert_eq!(0, prune_log_dir(dir.path(), None, now, MAX_AGE, 1024));
    assert!(!dir.path().join("integrity.log").exists());
    assert!(dir.path().join("integrity.1.log").exists());
}

fn mk_in(dir: &Path, name: &str, modified: SystemTime, len: u64) -> PathBuf {
    let p = dir.join(name);
    let f = File::create(&p).unwrap();
    f.set_len(len).unwrap();
    f.set_modified(modified).unwrap();
    p
}

#[test]
fn core_log_rotates_at_10mib_and_prunes_beyond_14_files() {
    let _why = br_testwhy::why!("e4aac63: logs grew unbounded; Log enforces 10 MiB intraday rotation and keeps at most 14 log files (agents.md 3.4, 5)");
    let dir = ScopedDir::new("rotate");
    let utc = FixedOffset::east_opt(0).unwrap();
    let start_day = Utc::now().date_naive().and_hms_opt(10, 0, 0).unwrap();
    let now_base = DateTime::<FixedOffset>::from_naive_utc_and_offset(start_day, utc);
    let clock_val = Arc::new(Mutex::new(now_base));

    let mut old_names = Vec::new();
    for d in 1..=18 {
        let old_date = now_base - ChronoDuration::days(30 - d);
        let name = format!("core-{}.log", old_date.format("%Y%m%d"));
        old_names.push(name.clone());
        let old_path = dir.path().join(&name);
        fs::write(&old_path, "old\n").unwrap();
        let f = OpenOptions::new().write(true).open(&old_path).unwrap();
        f.set_modified(to_system_time(now_base - ChronoDuration::minutes(30 - d))).unwrap();
    }

    let today_file = dir
        .path()
        .join(format!("core-{}.log", now_base.format("%Y%m%d")));
    {
        let f = File::create(&today_file).unwrap();
        f.set_len(Log::MAX_FILE_BYTES + 1).unwrap();
        f.set_modified(to_system_time(now_base)).unwrap();
    }

    let c = clock_val.clone();
    let mut sink = LogSink::with_clock(move || *c.lock().unwrap());
    sink.set_level(LogLevel::Debug);
    sink.init(Some(dir.path().to_path_buf()), "core".to_string());

    let list_names = || -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("core-") && n.ends_with(".log"))
            .collect();
        v.sort();
        v
    };

    let after_init: HashSet<String> = list_names().into_iter().collect();
    assert_eq!(Log::KEEP_FILES, after_init.len());
    assert!(!after_init.contains(&old_names[4]));
    assert!(after_init.contains(&old_names[5]));

    sink.write(LogLevel::Debug, "first-rotated", None);
    let first_rot = dir
        .path()
        .join(format!("core-{}-100000.log", now_base.format("%Y%m%d")));
    assert!(first_rot.exists());
    assert!(fs::read_to_string(&first_rot).unwrap().contains("first-rotated"));
    assert_eq!(Log::KEEP_FILES, list_names().len());
}

#[test]
fn an_open_log_survives_pruning_and_a_deleted_one_is_reopened_dedup080_f1() {
    let _why = br_testwhy::why!("dedup080 F1: pruning ranked files by the stale folder entry, deleted a log another process had open, and later lines went into the deleted file; prune reads the file itself and LogSink reopens");
    use br_contracts::logfiles::{MAX_AGE, MAX_TOTAL_BYTES, prune_log_dir};
    use std::io::Write;
    let dir = ScopedDir::new("open-log");
    let live = dir.path().join("worker-20261222.log");
    fs::write(&live, "old\n").unwrap();
    let old = SystemTime::now() - Duration::from_secs(5 * 24 * 3600);
    OpenOptions::new().write(true).open(&live).unwrap().set_modified(old).unwrap();
    let mut held = OpenOptions::new().append(true).open(&live).unwrap();
    held.write_all(b"new\n").unwrap();
    assert_eq!(0, prune_log_dir(dir.path(), None, SystemTime::now(), MAX_AGE, MAX_TOTAL_BYTES));
    assert!(live.exists());

    let mut sink = LogSink::new();
    sink.init(Some(dir.path().to_path_buf()), "core".to_string());
    sink.write(LogLevel::Info, "before", None);
    let log = || {
        fs::read_dir(dir.path()).unwrap().flatten().map(|e| e.path())
            .find(|p| p.file_name().unwrap().to_string_lossy().starts_with("core-"))
    };
    fs::remove_file(log().expect("log written")).unwrap();
    sink.write(LogLevel::Info, "after", None);
    assert!(fs::read_to_string(log().expect("log reopened")).unwrap().contains("after"));
}
