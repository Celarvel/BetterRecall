// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Starts the checks of models on devices, one at a time, and acts on what they and the worker's own
//! tests found.

use br_contracts::model_pick::KIND_EMBEDDER;
use br_contracts::{CheckRequest, DeviceId, ModelSetup};

use super::measuring::Measuring;
use super::*;
use crate::worker::amd_gate::{Answer, Fault};
use crate::worker::device_check::{NotNow, Outcome, Situation, is_about, limit_mb, next_to_check, run_check};
use crate::worker::measure::Load;
use crate::worker::planner::{is_allowed, is_graphics};
use crate::worker::run_figures::Figure;

const TRY_AGAIN: Duration = Duration::from_secs(600);
const UNLOAD_WAIT: Duration = Duration::from_secs(60);
const MAX_TRIES: usize = 3;

pub(super) struct Checks {
    launcher: Arc<ProcessWorkerLauncher>,
    asked: Mutex<Vec<CheckRequest>>,
    not_before: Mutex<Vec<(CheckRequest, Instant, u32)>>,
    failed: Mutex<Vec<CheckRequest>>,
    thread: Mutex<Option<JoinHandle<()>>>,
    helper: AtomicU32,
    waiting_for: Mutex<Vec<(CheckRequest, NotNow)>>,
    loads: Mutex<BTreeMap<DeviceId, Load>>,
}

fn wait_after(stops_before: u32) -> Duration {
    TRY_AGAIN * 2u32.pow(stops_before.min(4))
}

impl Checks {
    pub fn new(launcher: Arc<ProcessWorkerLauncher>) -> Self {
        Self {
            launcher,
            asked: Mutex::default(),
            not_before: Mutex::default(),
            failed: Mutex::default(),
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

    pub fn is_running(&self) -> bool {
        let t = self.thread.lock().unwrap_or_else(|e| e.into_inner());
        t.as_ref().is_some_and(|t| !t.is_finished())
    }

    pub fn ask_again_on_amd(&self) {
        self.asked.lock().unwrap_or_else(|e| e.into_inner()).retain(|r| !r.on.device.is_amd_card());
        self.not_before.lock().unwrap_or_else(|e| e.into_inner()).retain(|(r, ..)| !r.on.device.is_amd_card());
        self.failed.lock().unwrap_or_else(|e| e.into_inner()).retain(|r| !r.on.device.is_amd_card());
    }

    pub fn start_again(&self) {
        self.asked.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.not_before.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.failed.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    pub fn given_up(&self) -> Vec<CheckRequest> {
        self.asked.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn note_failed(&self, req: &CheckRequest) -> usize {
        let mut list = self.failed.lock().unwrap_or_else(|e| e.into_inner());
        list.push(req.clone());
        list.iter().filter(|r| *r == req).count()
    }

    fn try_later(&self, req: &CheckRequest) {
        let mut list = self.not_before.lock().unwrap_or_else(|e| e.into_inner());
        let before = list.iter().find(|(r, ..)| r == req).map_or(0, |(.., stops)| *stops);
        list.retain(|(r, ..)| r != req);
        list.push((req.clone(), Instant::now() + wait_after(before), before + 1));
    }

    fn is_early(&self, req: &CheckRequest) -> bool {
        let list = self.not_before.lock().unwrap_or_else(|e| e.into_inner());
        list.iter().any(|(r, at, _)| r == req && Instant::now() < *at)
    }

    fn waits(&self, req: &CheckRequest, why: NotNow) {
        let mut list = self.waiting_for.lock().unwrap_or_else(|e| e.into_inner());
        if !list.contains(&(req.clone(), why)) {
            list.retain(|(r, _)| r != req);
            list.push((req.clone(), why));
            AgentLog::info(&format!("check of {} on {} waits: {why:?}", req.model, req.on.device));
        }
    }
}

fn asked_by_hand() -> Option<Vec<CheckRequest>> {
    if !cfg!(debug_assertions) {
        return None;
    }
    serde_json::from_str(&std::env::var("BR_CHECK_MODELS").ok()?).ok()
}

fn with_version(setup: ModelSetup, in_use: Option<&ModelSetup>) -> Option<ModelSetup> {
    if !setup.model_hash.is_empty() {
        return Some(setup);
    }
    Some(ModelSetup { model_hash: in_use?.model_hash.clone(), ..setup })
}

impl AgentHost {
    pub(super) fn act_on_tests(&self, m: &Measuring) {
        let placement = self.supervisor.placement();
        for t in placement.take_tests() {
            m.measure.note_test(&t, Instant::now());
            if let Some(how) = &t.wrong {
                if placement.move_off(&t.setup.model, &t.setup.device) {
                    let to = DeviceId::cpu();
                    let step = super::moving::planned(&t.setup.model, &t.setup.device, &to, "wrong answer in the built-in test");
                    m.measure.note_moved(&t.setup.model, Instant::now());
                    m.planner().note_moved(Instant::now(), step);
                }
                AgentLog::warn(&format!(
                    "{} on {} gave a wrong answer in the built-in test ({how}); it runs on the processor now",
                    t.setup.model, t.setup.device
                ));
                if t.setup.device.is_amd_card() {
                    self.device_fault(m, Fault::WrongAnswer, &t.setup.model, &t.setup.device, false, how);
                }
            }
        }
    }

    fn wanted_checks(&self, m: &Measuring) -> Vec<CheckRequest> {
        let asked = m.checks.asked.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(list) = asked_by_hand() {
            let known = m.measure.rows();
            let list: Vec<CheckRequest> = list.into_iter().filter(|r| m.may_use(&r.model, &r.on.device)).collect();
            return next_to_check(&list, &known, &asked, Utc::now().timestamp()).into_iter().collect();
        }
        let mut list = m.planner().checks().to_vec();
        let (rows, now) = (m.measure.rows_of_this_version(), Utc::now().timestamp());
        list.retain(|r| {
            let done = |f: &Figure| is_allowed(f) && is_about(f, r) && f.was_checked(now);
            !asked.contains(r) && m.may_use(&r.model, &r.on.device) && !rows.iter().any(done)
        });
        list
    }

    fn check_situation(&self, m: &Measuring, device: &DeviceId) -> Situation {
        let checks = &m.checks;
        let loads = checks.loads.lock().unwrap_or_else(|e| e.into_inner());
        let others = |d: &DeviceId| loads.get(d).map_or(0.0, |l| l.others);
        let (free_memory_mb, free_commit_mb) = Situation::memory();
        Situation {
            closing: self.cts.is_cancelled(),
            on_battery: self.core.settings().perf_context().on_battery,
            other_program: m.is_taken(device, &self.gpu_yield.cards_in_use()) || (self.gpu_yield.is_requested() && is_graphics(device)),
            full_screen: crate::scheduling::fullscreen::foreground_fullscreen_pid().is_some(),
            others_processor: others(&DeviceId::cpu()),
            others_device: if *device == DeviceId::cpu() { 0.0 } else { others(device) },
            free_memory_mb,
            free_commit_mb,
        }
    }

    pub(super) fn start_check_if_due(self: &Arc<Self>, m: &Measuring) {
        let c = &m.checks;
        if c.is_running() || self.supervisor.placement().is_moving(None) {
            return;
        }
        let rows = m.measure.rows();
        let search_in_the_way = || {
            let running = self.supervisor.placement().running();
            running.get(KIND_EMBEDDER).is_some_and(|r| r.device == DeviceId::cpu())
        };
        let mut next = None;
        for req in self.wanted_checks(m).into_iter().filter(|r| !c.is_early(r)) {
            let limit = limit_mb(&req, &rows);
            let now = self.check_situation(m, &req.on.device);
            match now.may_start(limit) {
                Ok(()) => next = Some((req, limit, false)),
                Err(NotNow::Memory) if now.enough_without_search(limit) && search_in_the_way() => {
                    next = Some((req, limit, true));
                }
                Err(why) => {
                    c.waits(&req, why);
                    continue;
                }
            }
            break;
        }
        let Some((req, limit, without_search)) = next else {
            return;
        };
        c.waiting_for.lock().unwrap_or_else(|e| e.into_inner()).retain(|(r, _)| *r != req);
        let host = self.clone();
        let spawned = thread::Builder::new()
            .name("BetterRecall.DeviceCheck".to_string())
            .spawn(move || host.check_on_thread(&req, limit, without_search));
        *c.thread.lock().unwrap_or_else(|e| e.into_inner()) = spawned.ok();
    }

    fn check_on_thread(&self, req: &CheckRequest, limit: u32, without_search: bool) {
        let Some(m) = &self.measuring else { return };
        let placement = self.supervisor.placement();
        if without_search {
            placement.pause(Some(KIND_EMBEDDER));
        }
        if !without_search || self.wait_for_memory(m, req, limit) {
            self.check_one(m, req, limit);
        } else {
            m.checks.try_later(req);
        }
        if without_search {
            placement.pause(None);
        }
    }

    fn wait_for_memory(&self, m: &Measuring, req: &CheckRequest, limit: u32) -> bool {
        let until = Instant::now() + UNLOAD_WAIT;
        while Instant::now() < until && !self.cts.is_cancelled() {
            if self.check_situation(m, &req.on.device).may_start(limit).is_ok() {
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
            || self.check_situation(m, &req.on.device).quiet(),
        );
        c.helper.store(0, Ordering::Release);
        let now = Utc::now().timestamp();
        AgentLog::info(&format!("check of {} on {}: {outcome}, peak {peak} MB", req.model, req.on.device));
        if self.note_amd_check(m, &req.model, &req.on.device, &outcome) == Some(Answer::Wait) {
            c.try_later(req);
            return;
        }
        let in_use = m.measure.in_use(&req.model);
        if let Some((setup, block)) = outcome.block(limit, now)
            && let Some(setup) = with_version(setup, in_use.as_ref())
        {
            m.measure.block(&setup, Some(block), Instant::now());
            return;
        }
        let usable = outcome.is_usable();
        match outcome {
            Outcome::Answered(r) if usable => {
                m.measure.note_check(&r, peak, now, Instant::now());
                self.plan_first_move(m, &req.model);
            }
            Outcome::Stopped(_) => c.try_later(req),
            Outcome::TooLong | Outcome::Broken(_) if c.note_failed(req) <= MAX_TRIES => c.try_later(req),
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
