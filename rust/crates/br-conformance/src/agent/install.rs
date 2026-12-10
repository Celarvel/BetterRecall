// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! One staged install for the run (`InstallFixture.cs`): the built layout copied under the test
//! root, with the headless UI driver as `ui\BetterRecall.UI.exe` so the agent trusts it.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use br_contracts::InstallLayout;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Threading::{CreateMutexW, INFINITE, ReleaseMutex, WaitForSingleObject};
use windows::core::PCWSTR;

use super::env::{test_root, try_delete_tree};

#[derive(Debug)]
pub struct Install {
    pub install_dir: PathBuf,
}

const STAGED_MARKER: &str = ".conformance-staged";

impl Install {
    pub fn get(driver_exe: &str) -> Option<&'static Install> {
        static INSTALL: OnceLock<Option<Install>> = OnceLock::new();
        INSTALL
            .get_or_init(|| {
                let Some(layout) = layout_dir() else {
                    eprintln!(
                        "br-conformance: skipped, no install layout (set BR_LAYOUT_DIR to a built layout, \
                         or build <repo>\\artifacts\\dev)"
                    );
                    return None;
                };
                Some(stage(&layout, Path::new(driver_exe)))
            })
            .as_ref()
    }

    pub fn agent_exe(&self) -> PathBuf {
        InstallLayout::full(&self.install_dir, InstallLayout::AGENT_EXE)
    }
    pub fn cli_exe(&self) -> PathBuf {
        InstallLayout::full(&self.install_dir, InstallLayout::CLI_EXE)
    }
    pub fn mcp_exe(&self) -> PathBuf {
        InstallLayout::full(&self.install_dir, InstallLayout::MCP_EXE)
    }
    pub fn ui_exe(&self) -> PathBuf {
        InstallLayout::full(&self.install_dir, InstallLayout::UI_EXE)
    }
    pub fn worker_exe(&self) -> PathBuf {
        InstallLayout::full(&self.install_dir, InstallLayout::WORKER_EXE)
    }
}

pub fn layout_dir() -> Option<PathBuf> {
    if let Ok(v) = std::env::var("BR_LAYOUT_DIR")
        && !v.trim().is_empty()
    {
        let p = PathBuf::from(v.trim());
        assert!(
            p.join(InstallLayout::AGENT_EXE).is_file(),
            "BR_LAYOUT_DIR '{}' has no {}",
            p.display(),
            InstallLayout::AGENT_EXE
        );
        crate::worker::assert_layout_version(&p, &p.join(InstallLayout::AGENT_EXE));
        return Some(p);
    }
    let dev = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\..\artifacts\dev");
    let agent = dev.join(InstallLayout::AGENT_EXE);
    if !agent.is_file() {
        return None;
    }
    crate::worker::assert_layout_version(&dev, &agent);
    Some(dev)
}

fn full_worker() -> bool {
    std::env::var("BR_CONF_FULL_WORKER").is_ok_and(|v| v == "1")
}

fn stage_key(layout: &Path, driver: &Path) -> String {
    let mut h = DefaultHasher::new();
    layout.to_string_lossy().to_uppercase().hash(&mut h);
    full_worker().hash(&mut h);
    2u32.hash(&mut h);
    let files = [
        layout.join(InstallLayout::AGENT_EXE),
        layout.join(InstallLayout::CLI_EXE),
        layout.join(InstallLayout::MCP_EXE),
        layout.join(InstallLayout::WORKER_EXE),
        driver.to_path_buf(),
    ];
    for f in files {
        if let Ok(m) = std::fs::metadata(&f) {
            m.len().hash(&mut h);
            m.modified().ok().hash(&mut h);
        }
    }
    format!("{:016x}", h.finish())
}

struct StageLock(HANDLE);

impl StageLock {
    fn acquire() -> Self {
        let name: Vec<u16> = r"Local\BetterRecall.Conformance.Stage"
            .encode_utf16()
            .chain(Some(0))
            .collect();
        // SAFETY: name is a NUL-terminated UTF-16 mutex name alive for the duration of the call.
        let h = unsafe { CreateMutexW(None, false, PCWSTR(name.as_ptr())) }
            .expect("create staging mutex");
        // SAFETY: h is a valid mutex handle returned by CreateMutexW above.
        unsafe { WaitForSingleObject(h, INFINITE) };
        Self(h)
    }
}

impl Drop for StageLock {
    fn drop(&mut self) {
        // SAFETY: self.0 is the mutex handle owned and held by StageLock, released and closed once on drop.
        unsafe {
            let _ = ReleaseMutex(self.0);
            let _ = CloseHandle(self.0);
        }
    }
}

fn stage(layout: &Path, driver: &Path) -> Install {
    assert!(
        driver.is_file(),
        "UI driver '{}' was not built",
        driver.display()
    );
    let root = test_root();
    std::fs::create_dir_all(&root).expect("create test root");
    let key = stage_key(layout, driver);
    let dir = root.join(format!("install-{key}"));
    let _lock = StageLock::acquire();

    if let Ok(entries) = std::fs::read_dir(&root) {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with("install-") && e.path() != dir {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }

    if dir.join(STAGED_MARKER).is_file() {
        return Install { install_dir: dir };
    }
    try_delete_tree(&dir);
    let skip_runtimes = !full_worker();
    let res = copy_tree(layout, &dir, &|rel: &Path| {
        let rel_s = rel.to_string_lossy().to_ascii_lowercase();
        let top = rel_s.split('\\').next().unwrap_or_default();
        if matches!(top, "ui" | "tour" | "licenses" | "license")
            || (!rel_s.contains('\\') && (rel_s.ends_with(".txt") || rel_s.ends_with(".md")))
        {
            return false;
        }
        if skip_runtimes && let Some(file) = rel_s.strip_prefix(r"worker\") {
            return !(file.starts_with("openvino")
                || file.starts_with("onnxruntime")
                || file == "directml.dll"
                || file == "tbb12.dll");
        }
        true
    })
    .and_then(|()| {
        let ui = InstallLayout::full(&dir, InstallLayout::UI_EXE);
        std::fs::create_dir_all(ui.parent().expect("ui exe has a parent"))?;
        std::fs::copy(driver, &ui).map(|_| ())
    })
    .and_then(|()| std::fs::write(dir.join(STAGED_MARKER), key.as_bytes()));
    if let Err(e) = res {
        try_delete_tree(&dir);
        panic!("staging the install into '{}' failed: {e}", dir.display());
    }
    let install = Install { install_dir: dir };
    for exe in [install.agent_exe(), install.worker_exe(), install.ui_exe()] {
        assert!(exe.is_file(), "staged install lacks '{}'", exe.display());
    }
    install
}

fn copy_tree(from: &Path, to: &Path, keep: &dyn Fn(&Path) -> bool) -> std::io::Result<()> {
    fn walk(base: &Path, cur: &Path, to: &Path, keep: &dyn Fn(&Path) -> bool) -> std::io::Result<()> {
        for e in std::fs::read_dir(cur)? {
            let e = e?;
            let path = e.path();
            let rel = path.strip_prefix(base).expect("walked path is under base");
            if !keep(rel) {
                continue;
            }
            if e.file_type()?.is_dir() {
                walk(base, &path, to, keep)?;
            } else {
                let dst = to.join(rel);
                std::fs::create_dir_all(dst.parent().expect("file has a parent"))?;
                std::fs::copy(&path, &dst)?;
            }
        }
        Ok(())
    }
    std::fs::create_dir_all(to)?;
    walk(from, from, to, keep)
}
