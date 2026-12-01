// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Temp dirs for the conformance run (`TestEnv.cs`).

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Once;
use std::time::{Duration, SystemTime};

/// `BR_TEST_TMP\br-conf`, else `K:\scratch\br-conf`, else `<temp>\br-conf`.
pub fn test_root() -> PathBuf {
    let base = match std::env::var("BR_TEST_TMP") {
        Ok(v) if !v.trim().is_empty() => PathBuf::from(v),
        _ if Path::new(r"K:\scratch").is_dir() => PathBuf::from(r"K:\scratch"),
        _ => std::env::temp_dir(),
    };
    base.join("br-conf")
}

/// Random lowercase hex of `len` characters (no crypto needed: names and test passphrases).
pub(crate) fn random_hex(len: usize) -> String {
    let mut s = String::with_capacity(len + 16);
    while s.len() < len {
        let mut h = RandomState::new().build_hasher();
        h.write_u128(
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default(),
        );
        s.push_str(&format!("{:016x}", h.finish()));
    }
    s.truncate(len);
    s
}

/// New empty dir `<root>\<tag>-<12 hex>`. The first call sweeps such dirs older than 30 minutes.
pub fn new_dir(tag: &str) -> PathBuf {
    static SWEEP: Once = Once::new();
    SWEEP.call_once(|| sweep_stale(Duration::from_secs(30 * 60)));
    let d = test_root().join(format!("{tag}-{}", random_hex(12)));
    std::fs::create_dir_all(&d).expect("create test dir under BR_TEST_TMP");
    d
}

pub(crate) fn is_test_dir_name(name: &str) -> bool {
    match name.rfind('-') {
        Some(dash) if dash > 0 => {
            let tail = &name[dash + 1..];
            tail.len() == 12 && tail.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        }
        _ => false,
    }
}

/// A dir deleted (best effort) when dropped, also when the test panics.
pub struct TempDir(pub PathBuf);

impl TempDir {
    /// [`new_dir`] wrapped in a guard.
    pub fn new(tag: &str) -> Self {
        Self(new_dir(tag))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        try_delete_tree(&self.0);
    }
}

/// Deletes a tree, retrying while files are still held by exiting processes.
pub fn try_delete_tree(dir: &Path) {
    for _ in 0..20 {
        if !dir.exists() {
            return;
        }
        if std::fs::remove_dir_all(dir).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn sweep_stale(age: Duration) {
    let Ok(entries) = std::fs::read_dir(test_root()) else {
        return;
    };
    let cutoff = SystemTime::now() - age;
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|t| t < cutoff);
        if e.path().is_dir() && is_test_dir_name(&name) && old {
            try_delete_tree(&e.path());
        }
    }
}
