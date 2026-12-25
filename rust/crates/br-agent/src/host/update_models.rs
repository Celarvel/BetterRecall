// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Asks a verified Setup which model files the new version needs on this PC.

use std::fs;
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use br_core::CancelToken;
use br_fetch::{Catalog, MAX_PLAN_BYTES, ModelPlan, PLAN_FORMAT};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_BASIC_LIMIT_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, GetExitCodeProcess, ResumeThread, TerminateProcess, WaitForSingleObject,
};

use crate::host::update::{create_process, to_wide_nul};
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
    let args = format!("/S --model-plan {PLAN_FORMAT} --model-plan-out \"{}\"", out.display());
    let code = run_tree(setup, &args, work_dir, PLAN_TIMEOUT, ct)?;
    if code != 0 {
        AgentLog::info(&format!("update: this Setup names no models (exit code {code})"));
        return Ok(None);
    }
    if fs::metadata(&out)?.len() > MAX_PLAN_BYTES {
        return Err(io::Error::other("the model plan is too large"));
    }
    let raw = fs::read(&out)?;
    let _ = fs::remove_file(&out);
    ModelPlan::from_json(&raw).map(Some).map_err(io::Error::other)
}

struct Owned(HANDLE);
impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: self.0 is an owned handle from a call that succeeded, closed once here.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn kill_with_us() -> io::Result<Owned> {
    let info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
        BasicLimitInformation: JOBOBJECT_BASIC_LIMIT_INFORMATION {
            LimitFlags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: The job is a new anonymous one that Owned closes; info is initialized and passed with its exact size.
    unsafe {
        let job = Owned(CreateJobObjectW(None, None)?);
        SetInformationJobObject(
            job.0,
            JobObjectExtendedLimitInformation,
            (&raw const info).cast(),
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )?;
        Ok(job)
    }
}

fn run_tree(exe: &Path, args: &str, dir: &Path, limit: Duration, ct: &CancelToken) -> io::Result<u32> {
    let (app_w, dir_w) = (to_wide_nul(&exe.to_string_lossy()), to_wide_nul(&dir.to_string_lossy()));
    let cmd = format!("\"{}\" {args}", exe.display());
    let job = kill_with_us()?;
    let pi = create_process(&app_w, &cmd, &dir_w, CREATE_NO_WINDOW | CREATE_SUSPENDED)?;
    let (process, thread) = (Owned(pi.hProcess), Owned(pi.hThread));
    // SAFETY: process, thread and job are owned open handles; the process has not run yet, so nothing it starts escapes the job.
    unsafe {
        if let Err(e) = AssignProcessToJobObject(job.0, process.0) {
            let _ = TerminateProcess(process.0, 1);
            return Err(e.into());
        }
        if ResumeThread(thread.0) == u32::MAX {
            return Err(io::Error::last_os_error());
        }
    }
    let started = Instant::now();
    // SAFETY: process is an owned open process handle for the whole loop.
    while unsafe { WaitForSingleObject(process.0, 100) } != WAIT_OBJECT_0 {
        if started.elapsed() > limit || ct.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "Setup was stopped before it answered"));
        }
    }
    let mut code = 0;
    // SAFETY: process is an owned open handle of a process that has ended; code is a valid out pointer.
    unsafe { GetExitCodeProcess(process.0, &raw mut code)? };
    Ok(code)
}

// PRIVACY: Files only come from the model repository this app itself is pinned to.
pub(crate) fn is_pinned_repo(repo: &str) -> bool {
    Catalog::embedded().is_ok_and(|c| c.repo == repo)
}

pub(crate) fn same_folder(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_setup_that_does_not_answer_is_ended_with_everything_it_started() {
        let _why = br_testwhy::why!("U1 review 7: at the time limit only Setup itself was ended and what it had started ran on; the whole tree ends");
        let base = std::env::var_os("BR_TEST_TMP").map_or_else(std::env::temp_dir, Into::into);
        let dir = base.join(format!("br agent tree {}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let cmd = Path::new(&std::env::var_os("SystemRoot").unwrap()).join("System32").join("cmd.exe");
        let run = |args: &str, limit| run_tree(&cmd, args, &dir, limit, &CancelToken::none());
        assert_eq!(7, run("/c exit 7", Duration::from_secs(30)).unwrap());
        let held = dir.join("held.txt");
        let res = run("/c cmd.exe /c ping -n 60 127.0.0.1 > held.txt", Duration::from_secs(2));
        assert_eq!(io::ErrorKind::TimedOut, res.unwrap_err().kind());
        assert!(held.exists());
        let ended = (0..50).any(|_| {
            std::thread::sleep(Duration::from_millis(100));
            fs::remove_file(&held).is_ok()
        });
        assert!(ended, "a child still holds its output file");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_plan_for_another_model_repository_is_refused() {
        let _why = br_testwhy::why!("U1 review 8: the plan could name any repository on the model host; only the pinned one is accepted");
        assert!(is_pinned_repo("Celarvel/BetterRecall-models"));
        assert!(!is_pinned_repo("someone/BetterRecall-models"));
        assert!(!is_pinned_repo("Celarvel/BetterRecall-models/../x"));
    }
}
