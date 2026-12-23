// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Process start/exit detection for `app_open` / `app_exit` triggers (process id diff) and a signer cache.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const MIN_INTERVAL: Duration = Duration::from_secs(2);
const PATH_TRIES: u8 = 3;
const RETRY_AFTER: u8 = PATH_TRIES + 30;
const SIGNER_CACHE_MAX: usize = 512;

#[derive(Default)]
pub(crate) struct ProcWatch {
    known: HashMap<u32, (i64, String)>,
    unreadable: HashMap<u32, (i64, u8)>,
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
        self.unreadable.clear();
        self.primed = false;
        self.last = None;
    }

    pub fn tick(&mut self) -> Vec<ProcChange> {
        if self.last.is_some_and(|t| t.elapsed() < MIN_INTERVAL) {
            return Vec::new();
        }
        self.last = Some(Instant::now());
        let Some(now) = crate::native::list_pids_with_start() else {
            return Vec::new();
        };
        self.diff(&now, crate::native::get_process_image_path)
    }

    fn diff(&mut self, now: &[(u32, i64)], path_of: impl Fn(u32) -> Option<String>) -> Vec<ProcChange> {
        let mut out = Vec::new();
        let mut next = HashMap::with_capacity(now.len());
        let mut unreadable = HashMap::new();
        for &(pid, born) in now {
            if pid == 0 || pid == 4 {
                continue;
            }
            match self.known.remove(&pid) {
                Some((since, path)) if since == born => {
                    next.insert(pid, (born, path));
                }
                old => {
                    if let Some((_, path)) = old
                        && self.primed
                    {
                        out.push(ProcChange { exit: true, path, pid });
                    }
                    let tries = self.unreadable.get(&pid).filter(|(since, _)| *since == born).map_or(0, |(_, n)| *n);
                    let tries = if tries >= RETRY_AFTER { PATH_TRIES - 1 } else { tries };
                    let path = if tries < PATH_TRIES { path_of(pid) } else { None };
                    let Some(path) = path else {
                        unreadable.insert(pid, (born, tries + 1));
                        continue;
                    };
                    if self.primed {
                        out.push(ProcChange { exit: false, path: path.clone(), pid });
                    }
                    next.insert(pid, (born, path));
                }
            }
        }
        if self.primed {
            for (pid, (_, path)) in self.known.drain() {
                out.push(ProcChange { exit: true, path, pid });
            }
        }
        self.known = next;
        self.unreadable = unreadable;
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
        assert!(w.diff(&[(10, 1), (11, 1)], path).is_empty());
        let ch = w.diff(&[(10, 1), (12, 1)], path);
        let opened: Vec<_> = ch.iter().filter(|c| !c.exit).map(|c| c.pid).collect();
        let exited: Vec<_> = ch.iter().filter(|c| c.exit).map(|c| (c.pid, c.path.clone())).collect();
        assert_eq!(opened, vec![12]);
        assert_eq!(exited, vec![(11, r"C:\p\11.exe".to_string())]);
    }

    #[test]
    fn a_process_without_a_readable_path_is_tried_three_times_l9() {
        let _why = br_testwhy::why!("0.8.0 L9: protected processes were opened again every 2 s for ever; after 3 failed reads the id is tried once a minute (review: a new program that took the id in the same tick was never seen), a path that becomes readable before that still counts as opened");
        let mut w = ProcWatch::default();
        let calls = std::cell::Cell::new(0);
        let none = |_: u32| {
            calls.set(calls.get() + 1);
            None
        };
        for _ in 0..5 {
            assert!(w.diff(&[(20, 1)], none).is_empty());
        }
        assert_eq!(calls.get(), 3);
        for _ in 0..60 {
            assert!(w.diff(&[(20, 1)], none).is_empty());
        }
        assert_eq!(calls.get(), 5, "tried again about once a minute, another program can have taken the id");
        assert!(w.diff(&[], none).is_empty());
        let _ = w.diff(&[(20, 1)], none);
        assert_eq!(calls.get(), 6, "a new process with the same id is tried again");
        let ch = w.diff(&[(20, 1)], |_| Some("C:\\p.exe".to_string()));
        assert_eq!(ch.len(), 1);
        assert!(!ch[0].exit && ch[0].pid == 20);
    }

    #[test]
    fn a_process_that_took_over_an_id_is_a_new_one_ag3() {
        let _why = br_testwhy::why!("sweep 22 AG3, AG-O1: a program that took the id of one that ended in the same 2 s was not seen for up to a minute, or kept the old program's path; the start time tells them apart");
        let mut w = ProcWatch::default();
        let path = |p: &'static str| move |_: u32| (!p.is_empty()).then(|| p.to_string());
        w.diff(&[(10, 1)], path("a.exe"));
        let ch: Vec<_> = w.diff(&[(10, 2)], path("b.exe")).into_iter().map(|c| (c.exit, c.path)).collect();
        assert_eq!(ch, [(true, "a.exe".to_string()), (false, "b.exe".to_string())]);
        for _ in 0..4 {
            assert!(w.diff(&[(10, 2), (20, 1)], path("")).is_empty());
        }
        assert_eq!(w.diff(&[(10, 2), (20, 2)], path("c.exe")).len(), 1, "an id that could not be read before");
    }

    #[test]
    fn list_pids_sees_this_process_l9() {
        let _why = br_testwhy::why!("0.8.0 L9: the 2 s tick reads process ids only instead of a full process snapshot; both must list the same running processes");
        let all = crate::native::list_pids_with_start().unwrap();
        let own = all.iter().find(|(pid, _)| *pid == std::process::id());
        assert!(own.is_some_and(|(_, born)| *born != 0));
        assert_eq!(crate::native::list_pids_with_start().unwrap().iter().find(|(pid, _)| *pid == std::process::id()), own);
        assert!(crate::native::process_parents().contains_key(&std::process::id()));
    }
}
