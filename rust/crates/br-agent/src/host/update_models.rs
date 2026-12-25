// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Asks a verified Setup which model files the new version needs on this PC.

use std::fs;
use std::io;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use br_core::CancelToken;
use br_fetch::{MAX_PLAN_BYTES, ModelPlan, PLAN_FORMAT};
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

use crate::util::AgentLog;

const PLAN_FILE: &str = "models-plan.json";
const PLAN_TIMEOUT: Duration = Duration::from_secs(5 * 60);

// PRIVACY: The caller has checked the hash of `setup` against the signed manifest and holds it open against writing.
pub(crate) fn ask_setup(setup: &Path, work_dir: &Path, ct: &CancelToken) -> io::Result<Option<ModelPlan>> {
    let out = work_dir.join(PLAN_FILE);
    match fs::remove_file(&out) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut child = Command::new(setup)
        .args(["/S", "--model-plan", &PLAN_FORMAT.to_string(), "--model-plan-out"])
        .arg(&out)
        .current_dir(work_dir)
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn()?;
    let started = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if started.elapsed() > PLAN_TIMEOUT || ct.wait_timeout(Duration::from_millis(100)) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(io::ErrorKind::TimedOut, "Setup was stopped before it answered"));
        }
    };
    if !status.success() {
        AgentLog::info(&format!("update: this Setup names no models ({status})"));
        return Ok(None);
    }
    if fs::metadata(&out)?.len() > MAX_PLAN_BYTES {
        return Err(io::Error::other("the model plan is too large"));
    }
    let raw = fs::read(&out)?;
    let _ = fs::remove_file(&out);
    ModelPlan::from_json(&raw).map(Some).map_err(io::Error::other)
}

pub(crate) fn same_folder(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}
