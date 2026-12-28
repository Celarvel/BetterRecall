// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Starts the checks of models on devices, one at a time, and acts on what they and the worker's own
//! tests found.

use br_contracts::model_pick::KIND_EMBEDDER;
use br_contracts::{CheckRequest, CheckVerdict, DeviceId};

use super::measuring::Measuring;
use super::*;
use crate::worker::device_check::{NotNow, Outcome, Situation, limit_mb, next_to_check, run_check};
use crate::worker::measure::Load;

const TRY_AGAIN: Duration = Duration::from_secs(600);
const UNLOAD_WAIT: Duration = Duration::from_secs(60);

pub(super) struct Checks {
    launcher: Arc<ProcessWorkerLauncher>,
    asked: Mutex<Vec<CheckRequest>>,
    not_before: Mutex<Option<Instant>>,
    thread: Mutex<Option<JoinHandle<()>>>,
    helper: AtomicU32,
    waiting_for: Mutex<Option<NotNow>>,
    loads: Mutex<BTreeMap<DeviceId, Load>>,
}

impl Checks {
    pub fn new(launcher: Arc<ProcessWorkerLauncher>) -> Self {
        Self {
            launcher,
            asked: Mutex::default(),
            not_before: Mutex::default(),
            thread: Mutex::default(),
            helper: AtomicU32::new(0),
            waiting_for: Mutex::default(),
            loads: Mutex::default(),
        }
    }

    pub fn helper_pid(&self) -> Option<u32> {
        Some(self.helper.load(Ordering::Acquire)).filter(|&p| p != 0)
    }

    pub fn note_loads(&self, loads: &BTreeMap<DeviceId, Load>) {
        self.loads.lock().unwrap_or_else(|e| e.into_inner()).clone_from(loads);
    }

    fn try_later(&self) {
        *self.not_before.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now() + TRY_AGAIN);
    }
}

fn wanted_checks() -> Vec<CheckRequest> {
    if !cfg!(debug_assertions) {
        return Vec::new();
    }
    let list = std::env::var("BR_CHECK_MODELS").unwrap_or_default();
    serde_json::from_str(&list).unwrap_or_default()
}

impl AgentHost {
    pub(super) fn act_on_tests(&self, m: &Measuring) {
        let placement = self.supervisor.placement();
        for t in placement.take_tests() {
            m.measure.note_test(&t, Instant::now());
            if let Some(how) = &t.wrong {
                placement.move_off(&t.setup.model, &t.setup.device);
                AgentLog::warn(&format!(
                    "{} on {} gave a wrong answer in the built-in test ({how}); it runs on the processor now",
                    t.setup.model, t.setup.device
                ));
            }
        }
    }

    fn check_situation(&self, checks: &Checks, device: &DeviceId) -> Situation {
        let loads = checks.loads.lock().unwrap_or_else(|e| e.into_inner());
        let others = |d: &DeviceId| loads.get(d).map_or(0.0, |l| l.others);
        let (free_memory_mb, free_commit_mb) = Situation::memory();
        Situation {
            closing: self.cts.is_cancelled(),
            on_battery: self.core.settings().perf_context().on_battery,
            other_program: self.gpu_yield.sees_programs(),
            full_screen: crate::scheduling::fullscreen::foreground_fullscreen_pid().is_some(),
            others_processor: others(&DeviceId::cpu()),
            others_device: others(device),
            free_memory_mb,
            free_commit_mb,
        }
    }

    pub(super) fn start_check_if_due(self: &Arc<Self>, m: &Measuring) {
        let c = &m.checks;
        let mut running = c.thread.lock().unwrap_or_else(|e| e.into_inner());
        let early = c.not_before.lock().unwrap_or_else(|e| e.into_inner()).is_some_and(|t| Instant::now() < t);
        if early || running.as_ref().is_some_and(|t| !t.is_finished()) {
            return;
        }
        let rows = m.measure.rows();
        let asked = c.asked.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let Some(req) = next_to_check(&wanted_checks(), &rows, &asked, Utc::now().timestamp()) else {
            return;
        };
        let limit = limit_mb(&req, &rows);
        let now = self.check_situation(c, &req.on.device);
        let search_in_the_way = || {
            let running = self.supervisor.placement().running();
            running.get(KIND_EMBEDDER).is_some_and(|r| r.device == DeviceId::cpu())
        };
        let without_search = match now.may_start(limit) {
            Ok(()) => false,
            Err(NotNow::Memory) if now.enough_without_search(limit) && search_in_the_way() => true,
            Err(why) => {
                let before = c.waiting_for.lock().unwrap_or_else(|e| e.into_inner()).replace(why);
                if before != Some(why) {
                    AgentLog::info(&format!("check of {} on {} waits: {why:?}", req.model, req.on.device));
                }
                return;
            }
        };
        let host = self.clone();
        let spawned = thread::Builder::new()
            .name("BetterRecall.DeviceCheck".to_string())
            .spawn(move || host.check_on_thread(&req, limit, without_search));
        *running = spawned.ok();
    }

    fn check_on_thread(&self, req: &CheckRequest, limit: u32, without_search: bool) {
        let Some(m) = &self.measuring else { return };
        let placement = self.supervisor.placement();
        if without_search {
            placement.pause(Some(KIND_EMBEDDER));
        }
        if !without_search || self.wait_for_memory(&m.checks, req, limit) {
            self.check_one(m, req, limit);
        } else {
            m.checks.try_later();
        }
        if without_search {
            placement.pause(None);
        }
    }

    fn wait_for_memory(&self, c: &Checks, req: &CheckRequest, limit: u32) -> bool {
        let until = Instant::now() + UNLOAD_WAIT;
        while Instant::now() < until && !self.cts.is_cancelled() {
            if self.check_situation(c, &req.on.device).may_start(limit).is_ok() {
                return true;
            }
            thread::sleep(Duration::from_secs(1));
        }
        false
    }

    fn check_one(&self, m: &Measuring, req: &CheckRequest, limit: u32) {
        let c = &m.checks;
        AgentLog::info(&format!("checking {} on {}, limit {limit} MB", req.model, req.on.device));
        let (outcome, peak) = run_check(
            |job| {
                let child = c.launcher.start_check(req, self.core.home(), job)?;
                c.helper.store(child.id(), Ordering::Release);
                Ok(child)
            },
            limit,
            || self.check_situation(c, &req.on.device).quiet(),
        );
        c.helper.store(0, Ordering::Release);
        let now = Utc::now().timestamp();
        AgentLog::info(&format!("check of {} on {}: {outcome}, peak {peak} MB", req.model, req.on.device));
        if let Some((setup, block)) = outcome.block(limit, now) {
            m.measure.block(&setup, Some(block), Instant::now());
            return;
        }
        match outcome {
            Outcome::Answered(r) if r.verdict == CheckVerdict::Correct && r.setup.is_some() => {
                if let Some(setup) = &r.setup {
                    m.measure.note_check(setup, &r.totals, peak, now, Instant::now());
                }
            }
            Outcome::Stopped(_) => c.try_later(),
            _ => c.asked.lock().unwrap_or_else(|e| e.into_inner()).push(req.clone()),
        }
    }

    pub(super) fn end_checks(&self) {
        let Some(m) = &self.measuring else { return };
        let thread = m.checks.thread.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(t) = thread {
            let _ = t.join();
        }
    }
}
