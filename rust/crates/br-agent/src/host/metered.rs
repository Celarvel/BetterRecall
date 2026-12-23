// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Holds automatic downloads back while Windows says that the connection is metered.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use br_core::{CancelSource, CancelToken};
use windows::Networking::Connectivity::{NetworkCostType, NetworkInformation};

use crate::util::AgentLog;

pub const METERED_POLL: Duration = Duration::from_secs(30);
const WAIT_TICK: Duration = Duration::from_secs(2);

pub const EDITION: &str = "edition";
pub const OCR: &str = "ocr";
pub const NEEDED: &str = "needed";

const RETRY_MINUTES: [u64; 5] = [1, 5, 15, 60, 360];

pub fn retry_pause(failures: usize) -> Duration {
    Duration::from_secs(60 * RETRY_MINUTES[failures.min(RETRY_MINUTES.len() - 1)])
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Connection {
    None,
    Metered,
    Free,
}

pub type MeteredProbe = Arc<dyn Fn() -> Connection + Send + Sync>;

pub struct Metered {
    probe: Mutex<MeteredProbe>,
    poll: Mutex<Duration>,
    waiting: Mutex<BTreeSet<String>>,
    user_started: Mutex<BTreeSet<String>>,
    changes: AtomicU64,
}

struct CancelOnDrop(CancelSource);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

fn windows_connection() -> Connection {
    let profile = match NetworkInformation::GetInternetConnectionProfile() {
        Ok(p) => p,
        Err(e) if e.code().is_ok() => return Connection::None,
        Err(_) => return Connection::Free,
    };
    let metered = profile
        .GetConnectionCost()
        .and_then(|c| c.NetworkCostType())
        .is_ok_and(is_metered_cost);
    if metered {
        Connection::Metered
    } else {
        Connection::Free
    }
}

fn is_metered_cost(cost: NetworkCostType) -> bool {
    cost == NetworkCostType::Fixed || cost == NetworkCostType::Variable
}

impl Default for Metered {
    fn default() -> Self {
        Self {
            probe: Mutex::new(Arc::new(windows_connection)),
            poll: Mutex::new(METERED_POLL),
            waiting: Mutex::new(BTreeSet::new()),
            user_started: Mutex::new(BTreeSet::new()),
            changes: AtomicU64::new(0),
        }
    }
}

impl Metered {
    #[doc(hidden)]
    pub fn set_probe_for_test(&self, probe: MeteredProbe, poll: Duration) {
        *self.probe.lock().unwrap_or_else(|e| e.into_inner()) = probe;
        *self.poll.lock().unwrap_or_else(|e| e.into_inner()) = poll;
    }

    fn connection(&self) -> Connection {
        let probe = self.probe.lock().unwrap_or_else(|e| e.into_inner()).clone();
        probe()
    }

    pub fn is_metered(&self) -> bool {
        self.connection() == Connection::Metered
    }

    fn poll(&self) -> Duration {
        *self.poll.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set_user_started(&self, target: &str, on: bool) {
        let mut set = self.user_started.lock().unwrap_or_else(|e| e.into_inner());
        if on {
            set.insert(target.to_string());
        } else {
            set.remove(target);
        }
    }

    pub fn holds(&self, target: &str) -> bool {
        !self.is_user_started(target) && self.is_metered()
    }

    fn is_user_started(&self, target: &str) -> bool {
        self.user_started
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(target)
    }

    pub fn waiting(&self) -> Vec<String> {
        self.waiting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    pub fn set_waiting(&self, target: &str, on: bool) {
        let mut set = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
        if !on {
            set.remove(target);
        } else if set.insert(target.to_string()) {
            AgentLog::info(&format!(
                "models: the automatic download of {target} waits for an unmetered connection"
            ));
        }
    }

    pub fn models_changed(&self) {
        self.changes.fetch_add(1, Ordering::AcqRel);
        self.waiting.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    pub fn wait(&self, target: &str, ct: &CancelToken) -> bool {
        let changes = self.changes.load(Ordering::Acquire);
        self.set_waiting(target, true);
        let poll = self.poll();
        let mut probed = Instant::now();
        let go = loop {
            if ct.wait_timeout(poll.min(WAIT_TICK)) {
                break false;
            }
            if self.is_user_started(target) || self.changes.load(Ordering::Acquire) != changes {
                break true;
            }
            if probed.elapsed() >= poll {
                probed = Instant::now();
                if self.connection() == Connection::Free {
                    break true;
                }
            }
        };
        self.set_waiting(target, false);
        go
    }

    pub fn pause(&self, target: &str, pause: Duration, ct: &CancelToken) -> bool {
        let changes = self.changes.load(Ordering::Acquire);
        let mut left = pause;
        while !left.is_zero() {
            let tick = left.min(WAIT_TICK);
            if ct.wait_timeout(tick) {
                return false;
            }
            left -= tick;
            if self.is_user_started(target) || self.changes.load(Ordering::Acquire) != changes {
                return true;
            }
        }
        true
    }

    pub fn run_unmetered<T>(
        &self,
        target: &str,
        ct: &CancelToken,
        download: impl FnOnce(&CancelToken) -> T,
    ) -> (T, bool) {
        let run = CancelSource::linked(ct);
        let stopped = AtomicBool::new(false);
        let out = thread::scope(|s| {
            let done = CancelOnDrop(CancelSource::new());
            let done_ct = done.0.token();
            let watch = thread::Builder::new()
                .name("BetterRecall.Metered".to_string())
                .spawn_scoped(s, || {
                    let done_ct = done_ct;
                    while !done_ct.wait_timeout(self.poll()) {
                        if self.holds(target) {
                            stopped.store(true, Ordering::Release);
                            run.cancel();
                            return;
                        }
                    }
                });
            if watch.is_err() {
                AgentLog::warn("metered connection watch did not start");
            }
            download(&run.token())
        });
        let stopped = stopped.load(Ordering::Acquire);
        if stopped {
            AgentLog::info("the connection became metered; the automatic download stopped");
        }
        (out, stopped)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    const POLL: Duration = Duration::from_millis(10);

    fn switched(metered: bool) -> (Metered, Arc<AtomicBool>) {
        let m = Metered::default();
        let on = Arc::new(AtomicBool::new(metered));
        let probe = on.clone();
        m.set_probe_for_test(
            Arc::new(move || {
                if probe.load(Ordering::Acquire) {
                    Connection::Metered
                } else {
                    Connection::Free
                }
            }),
            POLL,
        );
        (m, on)
    }

    #[test]
    fn an_unknown_cost_is_not_metered() {
        let _why = br_testwhy::why!("D-7 automatic downloads ran on metered connections; only the costs Fixed and Variable count as metered, an unknown cost does not");
        assert!(is_metered_cost(NetworkCostType::Fixed));
        assert!(is_metered_cost(NetworkCostType::Variable));
        assert!(!is_metered_cost(NetworkCostType::Unrestricted));
        assert!(!is_metered_cost(NetworkCostType::Unknown));
    }

    fn wait_while(m: &Metered, target: &str, change: impl FnOnce()) -> bool {
        let limit = CancelSource::with_timeout(&CancelToken::none(), Duration::from_secs(20));
        let ct = limit.token();
        thread::scope(|s| {
            let wait = s.spawn(|| m.wait(target, &ct));
            let end = Instant::now() + Duration::from_secs(10);
            while m.waiting().is_empty() && Instant::now() < end {
                thread::sleep(Duration::from_millis(2));
            }
            assert_eq!(vec![target.to_string()], m.waiting());
            change();
            wait.join().unwrap()
        })
    }

    #[test]
    fn a_waiting_download_goes_on_when_the_connection_is_not_metered() {
        let _why = br_testwhy::why!("D-7 automatic model downloads ran on metered connections; they wait, say so, and go on by themselves, and a stop of the agent ends the wait");
        let (m, on) = switched(true);
        assert!(m.holds(EDITION));
        assert!(wait_while(&m, EDITION, || on.store(false, Ordering::Release)));
        assert!(!m.holds(EDITION));
        assert!(m.waiting().is_empty());
        on.store(true, Ordering::Release);
        assert!(!m.wait(EDITION, &CancelToken::cancelled()));
        assert!(m.waiting().is_empty());
    }

    #[test]
    fn a_download_that_a_changed_choice_causes_runs_on_a_metered_connection() {
        let _why = br_testwhy::why!("D-7 a model or edition that the user chose waited on a metered connection; that download is started by the user, also when an automatic one waited for the same files, and the others still wait");
        let (m, _on) = switched(true);
        assert!(wait_while(&m, EDITION, || m.set_user_started(EDITION, true)));
        assert!(!m.holds(EDITION));
        assert!(m.holds(OCR));
        let (cancelled, stopped) = m.run_unmetered(EDITION, &CancelToken::none(), |ct| {
            ct.wait_timeout(Duration::from_millis(200))
        });
        assert!(!cancelled && !stopped);
        m.set_user_started(EDITION, false);
        assert!(m.holds(EDITION));
    }

    #[test]
    fn a_waiting_download_looks_again_after_models_changed() {
        let _why = br_testwhy::why!("D-7 the Models page kept saying that a download waits after the user had downloaded it; a finished download makes the waiting ones look again");
        let (m, _on) = switched(true);
        assert!(wait_while(&m, OCR, || m.models_changed()));
        assert!(m.waiting().is_empty());
    }

    #[test]
    fn no_connection_does_not_end_the_wait_for_an_unmetered_one() {
        let _why = br_testwhy::why!("D-7 A1 a wait on a hotspot ended while the PC changed networks, because no connection counted as not metered; the download started offline and failed; only a connection that is not metered ends the wait");
        let m = Metered::default();
        let now = Arc::new(Mutex::new(Connection::Metered));
        let probe = now.clone();
        m.set_probe_for_test(Arc::new(move || *probe.lock().unwrap()), POLL);
        thread::scope(|s| {
            let limit = CancelSource::with_timeout(&CancelToken::none(), Duration::from_secs(20));
            let ct = limit.token();
            let m = &m;
            let wait = s.spawn(move || m.wait(OCR, &ct));
            *now.lock().unwrap() = Connection::None;
            thread::sleep(Duration::from_millis(300));
            assert!(!wait.is_finished());
            *now.lock().unwrap() = Connection::Free;
            assert!(wait.join().unwrap());
        });
    }

    #[test]
    fn a_failed_download_pauses_longer_each_time() {
        let _why = br_testwhy::why!("D-7 A1 an automatic model download that failed was not tried again until the agent restarted; it is tried again after a growing pause, and at once when the user chooses it");
        let minutes: Vec<u64> = (0..7).map(|n| retry_pause(n).as_secs() / 60).collect();
        assert_eq!(vec![1, 5, 15, 60, 360, 360, 360], minutes);
        let (m, _on) = switched(false);
        assert!(m.pause(OCR, Duration::from_millis(20), &CancelToken::none()));
        assert!(!m.pause(OCR, Duration::from_secs(60), &CancelToken::cancelled()));
        m.set_user_started(OCR, true);
        let limit = CancelSource::with_timeout(&CancelToken::none(), Duration::from_secs(20));
        assert!(m.pause(OCR, Duration::from_secs(60), &limit.token()));
    }

    #[test]
    fn a_running_automatic_download_stops_when_the_connection_becomes_metered() {
        let _why = br_testwhy::why!("D-7 an automatic download kept running after a change to a metered connection; it is cancelled and reported as stopped, so that the caller tries again later");
        let (m, on) = switched(false);
        let (cancelled, stopped) = m.run_unmetered(OCR, &CancelToken::none(), |ct| {
            on.store(true, Ordering::Release);
            ct.wait_timeout(Duration::from_secs(10))
        });
        assert!(cancelled && stopped);
        on.store(false, Ordering::Release);
        assert_eq!((7, false), m.run_unmetered(OCR, &CancelToken::none(), |_| 7));
    }
}
