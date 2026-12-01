// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Port of tests/BetterRecall.Worker.Tests/RealModelTests.cs: the built worker with the real
//! models under br-fake-agent `--real` (hello, bench, two text embeds, a 1280x720 image, optional
//! WAV transcripts, a silent transcript, shutdown).
//!
//! Gate: `BR_REAL_MODELS` = an existing models folder (read only: the worker writes its caches
//! under the test home), else the test prints why and passes. Worker: `BR_REAL_WORKER_DIR`, else
//! the layout's `worker\` (`BR_LAYOUT_DIR`). Optional: `BR_REAL_DEVICE` (default auto),
//! `BR_REAL_WAV` (16 kHz mono 16-bit WAV), `BR_REAL_HOME` (only checked: refused when it is the
//! installed app's data folder).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use br_conformance::worker::{ChildGuard, StagedInstall, WorkerFiles, layout_dir, write_settings};
use br_contracts::DataPaths;

const FAKE_AGENT: &str = env!("CARGO_BIN_EXE_br-fake-agent");

fn env_dir(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .filter(|v| !v.to_string_lossy().trim().is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
}

/// Refuses `BR_REAL_HOME` when it points at the installed app's data folder.
fn check_real_home() {
    let Some(home) = std::env::var_os("BR_REAL_HOME").filter(|v| !v.is_empty()) else {
        return;
    };
    let local = std::env::var_os("LOCALAPPDATA").expect("LOCALAPPDATA");
    let real = br_contracts::full_path(&Path::new(&local).join("BetterRecall")).expect("full path");
    let home = br_contracts::full_path(Path::new(&home)).expect("full path");
    let norm = |p: &Path| {
        p.to_string_lossy()
            .trim_end_matches('\\')
            .to_ascii_lowercase()
    };
    assert_ne!(
        norm(&real),
        norm(&home),
        "BR_REAL_HOME points at the installed app's data folder; use a separate folder (its settings.json would be overwritten)."
    );
}

#[test]
fn real_published_worker_exe_under_fake_agent() {
    let Some(models) = env_dir("BR_REAL_MODELS") else {
        eprintln!("skipped: BR_REAL_MODELS is not set to an existing folder");
        return;
    };
    check_real_home();
    let worker_dir = match env_dir("BR_REAL_WORKER_DIR") {
        Some(d) => d,
        None => match layout_dir() {
            Ok(l) => l.join("worker"),
            Err(why) => {
                eprintln!("skipped: BR_REAL_WORKER_DIR is not set and {why}");
                return;
            }
        },
    };

    let install = StagedInstall::stage(
        "e2e-exe",
        &worker_dir,
        Path::new(FAKE_AGENT),
        WorkerFiles::All,
    )
    .expect("stage install");
    let root = install.scratch().to_path_buf();
    let home = root.join("home");
    let device = std::env::var("BR_REAL_DEVICE")
        .ok()
        .filter(|d| !d.trim().is_empty())
        .unwrap_or_else(|| "auto".to_string());
    write_settings(&home, |s| {
        s.inference.fake = false;
        s.inference.model_dir = models.to_string_lossy().into_owned();
        s.inference.image_tokens = 140;
        s.inference.device = device;
        s.index.dim = 768;
        s.security.memory_isolation = true;
    });
    let _ = fs::remove_file(DataPaths::device_cache(&home));

    let out = root.join("out.txt");
    let mut cmd = Command::new(install.agent_exe());
    cmd.arg(install.worker_exe())
        .arg(&home)
        .arg(&out)
        .arg("--real")
        .env(DataPaths::HOME_ENV, &home);
    if let Some(wav) =
        std::env::var_os("BR_REAL_WAV").filter(|v| !v.to_string_lossy().trim().is_empty())
    {
        cmd.arg("--wav").arg(wav);
    }
    let mut agent = ChildGuard::new(cmd.spawn().expect("start fake agent"));
    if agent.wait_timeout(Duration::from_secs(30 * 60)).is_none() {
        // The out file is written only at the end: show the worker log instead.
        if let Ok(logs) = fs::read_dir(DataPaths::logs_dir(&home)) {
            for e in logs.flatten() {
                println!("--- {}", e.path().display());
                println!("{}", fs::read_to_string(e.path()).unwrap_or_default());
            }
        }
        panic!("fake agent timed out");
    }

    let text = fs::read_to_string(&out).expect("read fake agent output");
    let lines: Vec<&str> = text.lines().collect();
    for l in &lines {
        println!("{l}");
    }
    assert!(!lines.is_empty());
    assert_eq!(Some(&"exit=0"), lines.last());
    assert!(
        !lines
            .iter()
            .any(|l| l.to_ascii_lowercase().starts_with("agent error")),
        "{lines:#?}"
    );
    let hello = lines
        .iter()
        .find(|l| l.to_ascii_lowercase().contains("\"missing\":"))
        .unwrap_or(&lines[0]);
    assert!(hello.contains("\"missing\":[]"), "{hello}");
}
