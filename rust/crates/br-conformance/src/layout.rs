// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! The built install layout and the scratch folders both harnesses use.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Once;
use std::time::{Duration, SystemTime};

use br_contracts::InstallLayout;

pub const WORKER_EXE: &str = InstallLayout::WORKER_EXE;
pub const LAYOUT_ENV: &str = "BR_LAYOUT_DIR";
pub const REQUIRE_LAYOUT_ENV: &str = "BR_REQUIRE_LAYOUT";

pub fn repo_root() -> PathBuf {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("..");
    br_contracts::full_path(&p).unwrap_or(p)
}

pub fn layout_dir(needed_exe: &str) -> Result<PathBuf, String> {
    let set = std::env::var_os(LAYOUT_ENV).filter(|v| !v.to_string_lossy().trim().is_empty());
    let dir = match &set {
        Some(v) => PathBuf::from(v),
        None => repo_root().join("artifacts").join("dev"),
    };
    let exe = InstallLayout::full(&dir, needed_exe);
    if exe.is_file() {
        assert_layout_version(&dir, &exe);
        return Ok(dir);
    }
    assert!(set.is_none(), "{LAYOUT_ENV} '{}' has no {needed_exe}", dir.display());
    Err(format!(
        "no built layout: {} has no {needed_exe}; build it with python Scripts/dev_build.py or set {LAYOUT_ENV}",
        dir.display()
    ))
}

pub fn skip_without_layout(why: &str) {
    skip_or_fail(std::env::var(REQUIRE_LAYOUT_ENV).is_ok_and(|v| v.trim() == "1"), why);
}

pub fn skip_or_fail(required: bool, why: &str) {
    assert!(!required, "{REQUIRE_LAYOUT_ENV}=1 but {why}");
    let current = std::thread::current();
    let test = current.name().unwrap_or("a test");
    let _ = writeln!(std::io::stderr(), "br-conformance: skipped {test}: {why}");
}

pub fn exe_product_version(exe: &Path) -> Option<String> {
    let bytes = std::fs::read(exe).ok()?;
    let key: Vec<u8> = "ProductVersion\0"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    let at = bytes.windows(key.len()).rposition(|w| w == key.as_slice())? + key.len();
    let value: Vec<u16> = bytes[at..]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .skip_while(|&u| u == 0)
        .take_while(|&u| u != 0)
        .collect();
    (!value.is_empty()).then(|| String::from_utf16_lossy(&value))
}

pub fn assert_layout_version(layout: &Path, exe: &Path) {
    let want = env!("CARGO_PKG_VERSION");
    let got = exe_product_version(exe);
    assert!(
        got.as_deref() == Some(want),
        "stale layout: {} is version {} but the tests are {want}; rebuild it with python Scripts/dev_build.py \
         (or point {LAYOUT_ENV} at a fresh build)",
        layout.display(),
        got.as_deref().unwrap_or("unknown"),
    );
}

pub fn test_root() -> PathBuf {
    let base = match std::env::var("BR_TEST_TMP") {
        Ok(v) if !v.trim().is_empty() => PathBuf::from(v),
        _ if Path::new(r"K:\scratch").is_dir() => PathBuf::from(r"K:\scratch"),
        _ => std::env::temp_dir(),
    };
    base.join("br-conf")
}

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

pub fn new_dir(tag: &str) -> PathBuf {
    static SWEEP: Once = Once::new();
    SWEEP.call_once(|| sweep_stale(Duration::from_secs(30 * 60)));
    let d = test_root().join(format!("{tag}-{}", random_hex(12)));
    std::fs::create_dir_all(&d).expect("create test dir under BR_TEST_TMP");
    d
}

pub fn is_test_dir_name(name: &str) -> bool {
    match name.rfind('-') {
        Some(dash) if dash > 0 => {
            let tail = &name[dash + 1..];
            tail.len() == 12 && tail.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        }
        _ => false,
    }
}

pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> Self {
        Self(new_dir(tag))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

pub fn scoped(tag: &str) -> TempDir {
    TempDir::new(tag)
}

impl Drop for TempDir {
    fn drop(&mut self) {
        try_delete_tree(&self.0);
    }
}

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
