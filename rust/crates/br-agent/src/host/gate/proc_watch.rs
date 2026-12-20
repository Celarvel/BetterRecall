// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Process start/exit detection for `app_open` / `app_exit` triggers (Toolhelp snapshot diff) and a signer cache.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const MIN_INTERVAL: Duration = Duration::from_secs(2);
const SIGNER_CACHE_MAX: usize = 512;

#[derive(Default)]
pub(crate) struct ProcWatch {
    known: HashMap<u32, String>,
    primed: bool,
    last: Option<Instant>,
}

pub(crate) struct ProcChange {
    pub exit: bool,
    pub path: String,
    pub pid: u32,
}

impl ProcWatch {
    pub fn reset(&mut self) {
        self.known.clear();
        self.primed = false;
        self.last = None;
    }

    pub fn tick(&mut self) -> Vec<ProcChange> {
        if self.last.is_some_and(|t| t.elapsed() < MIN_INTERVAL) {
            return Vec::new();
        }
        self.last = Some(Instant::now());
        let now: Vec<u32> = crate::native::list_processes().into_iter().map(|(pid, _)| pid).collect();
        self.diff(&now, crate::native::get_process_image_path)
    }

    fn diff(&mut self, now: &[u32], path_of: impl Fn(u32) -> Option<String>) -> Vec<ProcChange> {
        let mut out = Vec::new();
        let mut next = HashMap::with_capacity(now.len());
        for &pid in now {
            if pid == 0 || pid == 4 {
                continue;
            }
            match self.known.remove(&pid) {
                Some(path) => {
                    next.insert(pid, path);
                }
                None => {
                    let Some(path) = path_of(pid) else { continue };
                    if self.primed {
                        out.push(ProcChange { exit: false, path: path.clone(), pid });
                    }
                    next.insert(pid, path);
                }
            }
        }
        if self.primed {
            for (pid, path) in self.known.drain() {
                out.push(ProcChange { exit: true, path, pid });
            }
        }
        self.known = next;
        self.primed = true;
        out
    }
}

fn cache() -> &'static Mutex<HashMap<String, Option<String>>> {
    static C: OnceLock<Mutex<HashMap<String, Option<String>>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn signer_cached(path: &str) -> Option<String> {
    let key = path.to_lowercase();
    if let Some(v) = cache().lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return v.clone();
    }
    let signer = crate::host::mcp_approval::signer_of(std::path::Path::new(path));
    let mut c = cache().lock().unwrap_or_else(|e| e.into_inner());
    if c.len() >= SIGNER_CACHE_MAX {
        c.clear();
    }
    c.insert(key, signer.clone());
    signer
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_snapshot_is_baseline_then_open_and_exit_are_reported() {
        let _why = br_testwhy::why!("0.7.0 s19: app_open/app_exit diff verified 2026-12-21; first snapshot must not fire, later new pid -> open, gone pid -> exit");
        let mut w = ProcWatch::default();
        let path = |pid: u32| Some(format!(r"C:\p\{pid}.exe"));
        assert!(w.diff(&[10, 11], path).is_empty());
        let ch = w.diff(&[10, 12], path);
        let opened: Vec<_> = ch.iter().filter(|c| !c.exit).map(|c| c.pid).collect();
        let exited: Vec<_> = ch.iter().filter(|c| c.exit).map(|c| (c.pid, c.path.clone())).collect();
        assert_eq!(opened, vec![12]);
        assert_eq!(exited, vec![(11, r"C:\p\11.exe".to_string())]);
    }
}
