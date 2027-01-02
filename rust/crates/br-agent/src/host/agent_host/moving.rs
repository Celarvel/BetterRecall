// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Moves AI models between devices while the worker runs: the planner's moves, moves away from a card
//! another program uses, and what happens after a move. Work of a device that answered wrong is queued
//! to be done again.

use std::collections::HashSet;
use std::sync::atomic::AtomicUsize;

use br_contracts::model_pick::{KIND_EMBEDDER, KIND_NER, KIND_NSFW, KIND_OCR};
use br_contracts::{DeviceId, ModelPlacement, PlannedMove};
use br_core::store::encrypted_store::redo::{REDO_CHECK, REDO_READ};

use super::measuring::Measuring;
use super::*;
use crate::worker::measure::SLEPT;
use crate::worker::placement_book::{EndedMove, models_placed_by};
use crate::worker::planner::{Facts, is_graphics};
use crate::worker::run_figures::{Block, Doubtful, Figure};

const BLOCK_SECONDS: i64 = 6 * 60 * 60;
const CARD_WAIT: Duration = Duration::from_secs(30);
const FORGET_EVERY: Duration = Duration::from_secs(60 * 60);
const KEEP_AI_TIMES_MS: i64 = 8 * 24 * 60 * 60 * 1000;
const NO_START: i64 = 7 * 24 * 60 * 60;
const SEARCH_REST_MS: i64 = 15_000;
const YIELD_REASON: &str = "another program uses the graphics card";
const OFF_REASON: &str = "the device was switched off in the settings";

pub(super) struct Moving {
    started: Instant,
    looked: Mutex<Option<Instant>>,
    asked: AtomicUsize,
    taken: Mutex<HashSet<u64>>,
    left: Mutex<Vec<(String, ModelPlacement)>>,
    forgot: Mutex<Option<Instant>>,
    held: AtomicBool,
}

impl Default for Moving {
    fn default() -> Self {
        Self {
            started: Instant::now(),
            looked: Mutex::default(),
            asked: AtomicUsize::new(0),
            taken: Mutex::default(),
            left: Mutex::default(),
            forgot: Mutex::default(),
            held: AtomicBool::new(false),
        }
    }
}

impl Moving {
    pub fn is_off_cards(&self) -> bool {
        !self.left.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    fn remember(&self, model: String, place: ModelPlacement) {
        let mut left = self.left.lock().unwrap_or_else(|e| e.into_inner());
        if !left.iter().any(|(m, _)| *m == model) {
            left.push((model, place));
        }
    }

    pub fn forget(&self, keys: &[&str]) {
        let mut left = self.left.lock().unwrap_or_else(|e| e.into_inner());
        left.retain(|(m, _)| !keys.iter().any(|k| models_placed_by(k).contains(&m.as_str())));
    }
}

fn is_used_card(m: &Measuring, used: &HashSet<u64>, d: &DeviceId) -> bool {
    is_graphics(d) && (used.is_empty() || m.is_taken(d, used))
}

pub(super) fn planned(model: &str, from: &DeviceId, to: &DeviceId, reason: &str) -> PlannedMove {
    PlannedMove {
        at: Utc::now().timestamp(),
        model: model.to_string(),
        from: from.clone(),
        to: to.clone(),
        reason: reason.to_string(),
        now_percent: 0,
        after_percent: 0,
    }
}

fn keeps_memory(on: &ModelPlacement) -> bool {
    is_graphics(&on.device) && on.runtime.as_deref() == Some("OpenVINO")
}

fn asked_by_hand() -> Vec<(u64, String, ModelPlacement)> {
    if !cfg!(debug_assertions) {
        return Vec::new();
    }
    std::env::var("BR_MOVE_MODELS").ok().and_then(|v| serde_json::from_str(&v).ok()).unwrap_or_default()
}

impl AgentHost {
    pub(super) fn move_as_asked(&self, m: &Measuring) {
        let list = asked_by_hand();
        let done = m.moving.asked.load(Ordering::Acquire);
        let Some((after_s, model, to)) = list.get(done) else {
            return;
        };
        let placement = self.supervisor.placement();
        let Some(r) = placement.running().get(model).cloned() else {
            return;
        };
        if m.moving.started.elapsed().as_secs() >= *after_s && !placement.is_moving(None) {
            m.moving.asked.store(done + 1, Ordering::Release);
            placement.start_move(planned(model, &r.device, &to.device, "asked by hand"), to.clone(), None, Instant::now());
            self.supervisor.send_placement_if_changed();
        }
    }

    pub(super) fn end_moves(&self, m: &Measuring) {
        self.supervisor.ask_worker_models();
        let now = Instant::now();
        let before = m.moving.looked.lock().unwrap_or_else(|e| e.into_inner()).replace(now);
        let slept = before.map(|at| now.saturating_duration_since(at)).filter(|gap| *gap > SLEPT);
        if let Some(gap) = slept {
            self.supervisor.placement().leave_out(gap, now);
        }
        for e in self.supervisor.placement().take_ended(now) {
            self.end_move(m, e);
        }
    }

    fn end_move(&self, m: &Measuring, e: EndedMove) {
        let name = format!("move of {} from {} to {}", e.planned.model, e.was.device, e.to.device);
        if let Some(r) = &e.report {
            AgentLog::info(&format!("{name}: {} ms, worker memory {} -> {} MB", r.ms, r.memory_before_mb, r.memory_after_mb));
        }
        let left = match &e.failed {
            None => {
                AgentLog::info(&format!("{name}: done ({})", e.planned.reason));
                m.measure.note_moved(&e.planned.model, Instant::now());
                m.planner().note_moved(Instant::now(), e.planned.clone());
                keeps_memory(&e.was)
            }
            Some(why) => {
                AgentLog::warn(&format!("{name}: not done: {why}"));
                self.block_after_move(m, &e, why);
                keeps_memory(&e.to)
            }
        };
        if left || e.stuck {
            self.supervisor.request_restart_in_place("memory of a device a model left");
        }
    }

    fn block_after_move(&self, m: &Measuring, e: &EndedMove, why: &str) {
        let now = Utc::now().timestamp();
        let row = m.measure.rows_of_this_version().into_iter().find(|r| {
            r.setup.model == e.planned.model
                && r.setup.device.same_device(&e.to.device)
                && (e.to.precision.is_none() || r.setup.precision == e.to.precision)
        });
        if let Some(r) = row.filter(|r| r.setup.device != DeviceId::cpu() && !r.is_blocked(now)) {
            let seconds = if r.blocked.is_some() { 4 * BLOCK_SECONDS } else { BLOCK_SECONDS };
            let block = Block { reason: format!("a move there failed: {why}"), until: Some(now + seconds) };
            m.measure.block(&r.setup, Some(block), Instant::now());
        }
    }

    fn no_move_now(&self, model: &str) -> Option<&'static str> {
        if self.save_lock.try_lock().is_err() {
            return Some("a replay is being saved");
        }
        if self.pause.has("panic") || self.panic_armed() {
            return Some("Panic is on");
        }
        let searched = self.worker.last_query_ms();
        let recent = Utc::now().timestamp_millis() - searched < SEARCH_REST_MS;
        (model == KIND_EMBEDDER && recent).then_some("a search is open")
    }

    pub(super) fn start_planned_move(&self, m: &Measuring, facts: &Facts, wish: PlannedMove) {
        if let Some(why) = self.no_move_now(&wish.model) {
            AgentLog::info(&format!("move of {} to {} waits: {why}", wish.model, wish.to));
            return;
        }
        if self.gpu_yield.active() && is_used_card(m, &self.used_cards(m), &wish.to) {
            AgentLog::info(&format!("move of {} to {} waits: {YIELD_REASON}", wish.model, wish.to));
            return;
        }
        let Some(to) = facts.place(&wish.model, &wish.to) else {
            return;
        };
        let detail = format!("moving {} from {} to {} ({})", wish.model, wish.from, wish.to, wish.reason);
        if self.supervisor.placement().start_move(wish, to, None, Instant::now()) {
            AgentLog::info(&detail);
            m.planner().note_moving(detail);
            self.supervisor.send_placement_if_changed();
        }
    }

    pub(super) fn leave_switched_off(&self, m: &Measuring) {
        let placement = self.supervisor.placement();
        let hand = super::measuring::set_by_hand(&self.core.settings().effective());
        let facts = Facts {
            rows: m.measure.rows_of_this_version(),
            unix: Utc::now().timestamp(),
            barred: m.gate().barred(),
            ..Facts::default()
        };
        for (model, r) in placement.running() {
            if !m.is_off_for(&r.device, hand.contains(&model)) || placement.is_moving(Some(&model)) {
                continue;
            }
            let npu = facts.place(&model, &DeviceId::npu()).filter(|_| m.has_npu() && !m.is_off(&DeviceId::npu()));
            let to = npu.unwrap_or(ModelPlacement { device: DeviceId::cpu(), precision: None, runtime: None });
            let step = planned(&model, &r.device, &to.device, OFF_REASON);
            AgentLog::info(&format!("moving {model} from {} to {} ({OFF_REASON})", r.device, to.device));
            placement.start_move(step, to, None, Instant::now());
        }
        self.supervisor.send_placement_if_changed();
    }

    fn used_cards(&self, m: &Measuring) -> HashSet<u64> {
        let mut taken = m.moving.taken.lock().unwrap_or_else(|e| e.into_inner());
        taken.extend(self.gpu_yield.cards_in_use());
        if self.gpu_yield.is_requested() { HashSet::new() } else { taken.clone() }
    }

    pub(super) fn leave_used_cards(&self, m: &Measuring, now_please: bool) {
        let used = self.used_cards(m);
        let is_used = |d: &DeviceId| is_used_card(m, &used, d);
        let facts = Facts {
            rows: m.measure.rows_of_this_version(),
            unix: Utc::now().timestamp(),
            barred: m.gate().barred(),
            ..Facts::default()
        };
        let placement = self.supervisor.placement();
        let on_used = || {
            let mut all = placement.running();
            all.retain(|_, r| is_used(&r.device) || r.text_device.as_ref().is_some_and(is_used));
            all
        };
        let processor = ModelPlacement { device: DeviceId::cpu(), precision: None, runtime: None };
        let other_place = |model: &str| {
            let npu = facts.place(model, &DeviceId::npu()).filter(|_| m.has_npu() && !m.is_taken(&DeviceId::npu(), &used));
            npu.unwrap_or_else(|| processor.clone())
        };
        for (model, r) in on_used() {
            if placement.is_moving(Some(&model)) {
                continue;
            }
            let to = other_place(&model);
            let step = planned(&model, &r.device, &to.device, YIELD_REASON);
            AgentLog::info(&format!("moving {model} from {} to {} ({YIELD_REASON})", r.device, to.device));
            if placement.start_move(step, to, Some(processor.clone()), Instant::now()) {
                m.moving.remember(model, r.as_placed());
            }
        }
        let running = placement.running();
        let mut may_load = false;
        for (model, from) in placement.wanted().models {
            if !is_used(&from.device) {
                continue;
            }
            let stays = running.get(&model).filter(|r| !is_used(&r.device)).map(|r| r.as_placed());
            let to = stays.unwrap_or_else(|| other_place(&model));
            let line = format!("{model} stays off {}, it runs on {} ({YIELD_REASON})", from.device, to.device);
            if let Some(was_moving) = placement.want_elsewhere(&model, &from, to) {
                AgentLog::info(&line);
                may_load = true;
                if was_moving && !now_please && keeps_memory(&from) {
                    self.supervisor.request_restart_in_place("memory of a device a model left");
                }
                m.moving.remember(model, from);
            }
        }
        self.supervisor.send_placement_if_changed();
        if !now_please {
            return;
        }
        let until = Instant::now() + CARD_WAIT;
        while !may_load && !on_used().is_empty() && Instant::now() < until && !self.cts.is_cancelled() {
            thread::sleep(Duration::from_millis(250));
            self.supervisor.ask_worker_models();
        }
        if may_load || !on_used().is_empty() {
            self.supervisor.restart_in_place_now("gpu-yield");
        }
    }

    pub(super) fn back_to_cards(&self, m: &Measuring) {
        m.moving.taken.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.return_models(m);
        if self.started_off_cards.swap(false, Ordering::AcqRel) {
            let hand = super::measuring::set_by_hand(&self.core.settings().effective());
            let hand: Vec<&str> = hand.iter().map(String::as_str).collect();
            self.supervisor.placement().forget_models(&hand);
            self.supervisor.request_restart_in_place("gpu-yield");
        }
    }

    pub(super) fn return_models(&self, m: &Measuring) {
        let left = std::mem::take(&mut *m.moving.left.lock().unwrap_or_else(|e| e.into_inner()));
        if left.is_empty() {
            return;
        }
        let placement = self.supervisor.placement();
        let hand = super::measuring::set_by_hand(&self.core.settings().effective());
        let now = Utc::now().timestamp();
        for (model, back) in left {
            let blocked = |f: &Figure| f.is_blocked(now) && (back.precision.is_none() || f.setup.precision == back.precision);
            if !m.may_use_for(&model, &back.device, hand.contains(&model)) || m.measure.rows_on(&model, &back.device).iter().any(blocked) {
                AgentLog::info(&format!("{model} does not go back to {}", back.device));
                continue;
            }
            let is_back = !placement.is_moving(Some(&model))
                && match placement.running().get(&model) {
                    Some(r) if r.device.same_device(&back.device) => true,
                    Some(r) => {
                        let step = planned(&model, &r.device, &back.device, "the graphics card is free again");
                        placement.start_move(step, back.clone(), None, Instant::now())
                    }
                    None => placement.wanted().models.get(&model).is_none_or(|at| {
                        at.device.same_device(&back.device) || placement.want_elsewhere(&model, at, back.clone()).is_some()
                    }),
                };
            if !is_back {
                m.moving.remember(model, back);
            }
        }
        self.supervisor.send_placement_if_changed();
    }

    // PRIVACY: the work of a device that answered wrong is withheld from connected apps and the AI features before it is done again, and no visible screen is hidden or deleted for it.
    pub(super) fn redo_doubtful_work(&self, m: &Measuring) {
        let Some(store) = self.store() else {
            return;
        };
        store.note_ai_times(true);
        let now = Utc::now();
        {
            let mut forgot = m.moving.forgot.lock().unwrap_or_else(|e| e.into_inner());
            if forgot.is_none_or(|at| at.elapsed() >= FORGET_EVERY) {
                *forgot = Some(Instant::now());
                if let Err(e) = store.forget_ai_times(now.timestamp_millis() - KEEP_AI_TIMES_MS) {
                    AgentLog::debug(&format!("old AI times not removed: {e}"));
                }
            }
        }
        let running = self.supervisor.placement().running();
        let mut hold = false;
        let mut queued = false;
        for d in m.measure.doubtful() {
            let still_there = running.get(&d.model).is_some_and(|r| r.device.same_device(&d.device));
            match self.queue_doubtful(&store, &d, now.timestamp_millis()) {
                Ok(n) => {
                    queued |= n > 0;
                    if still_there {
                        hold = true;
                    } else {
                        AgentLog::warn(&format!("{} on {}: {n} screens are checked again", d.model, d.device));
                        m.measure.forget_doubtful(&d, Instant::now());
                    }
                }
                Err(e) => AgentLog::warn_err("work of a faulty device not queued", &e.to_string()),
            }
        }
        if (m.moving.held.swap(hold, Ordering::AcqRel) != hold || queued)
            && let Some(r) = self.reindex()
        {
            r.hold_redo(hold);
        }
    }

    fn queue_doubtful(&self, store: &EncryptedStore, d: &Doubtful, now_ms: i64) -> Result<usize, br_core::store::StoreError> {
        let from = d.since.unwrap_or(d.until - NO_START) * 1000;
        let filter = self.settings().privacy.nsfw_filter;
        match d.model.as_str() {
            KIND_OCR | KIND_NER => store.queue_redo(from, now_ms, REDO_READ),
            KIND_NSFW if filter => store.queue_redo(from, now_ms, REDO_CHECK),
            KIND_EMBEDDER => {
                let checks = if filter { store.queue_redo(from, now_ms, REDO_CHECK)? } else { 0 };
                Ok(store.queue_vectors_again(from, now_ms)?.max(checks))
            }
            _ => Ok(0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use br_contracts::{PlacementReport, PowerPlan, RunningModel};

    struct Bench {
        host: Arc<AgentHost>,
        home: PathBuf,
        card: DeviceId,
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            self.host.shutdown();
            let _ = std::fs::remove_dir_all(&self.home);
        }
    }

    impl Bench {
        fn new(name: &str, search_device: &str) -> Self {
            let base = std::env::var_os("BR_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
            let home = base.join(format!("s26-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&home).unwrap();
            let core = CoreHost::create_with_hello_probe(
                br_contracts::CoreHostOptions { home: home.clone(), install_dir: home.clone() },
                false,
            );
            let patch = serde_json::json!({ "inference": { "device": search_device } });
            assert_eq!(None, core.settings().try_update(&patch));
            let host = AgentHost::new(core, AgentOptions { install_dir: home.clone(), home: home.clone(), autostart: false });
            Self { host, home, card: DeviceId::card(true, r"PCI\VEN_8086&DEV_0001\1") }
        }

        fn m(&self) -> &Measuring {
            self.host.measuring.as_ref().expect("automatic placement is on")
        }

        fn on_card(&self) -> ModelPlacement {
            ModelPlacement { device: self.card.clone(), precision: Some("fp16".into()), runtime: Some("DirectML".into()) }
        }

        fn report(&self, worker: u64, sequence: u64, models: &[&str], device: &DeviceId) {
            let generation = self.host.supervisor.placement().wanted().generation;
            let model = RunningModel {
                device: device.clone(),
                precision: Some("fp16".into()),
                runtime: "DirectML".into(),
                text_device: None,
                generation,
                fallback: false,
            };
            let models = models.iter().map(|name| (name.to_string(), model.clone())).collect();
            let report = PlacementReport { sequence, generation, models, ..PlacementReport::default() };
            self.host.supervisor.placement().note_report(worker, &report);
        }

        fn ask_for_the_card(&self) {
            self.host.gpu_yield.request(Utc::now() + ChronoDuration::hours(1), "test");
            self.host.leave_used_cards(self.m(), false);
        }

        fn wanted_on_card(&self, model: &str) -> bool {
            self.host.supervisor.placement().wanted().models.get(model).is_some_and(|p| p.device.same_device(&self.card))
        }
    }

    #[test]
    fn a_device_set_by_hand_is_not_left_to_save_power_s26_g1() {
        let _why = br_testwhy::why!("sweep 26 G1: on a laptop that saves power, a model set by hand to the graphics card was moved off it by the automatic placement; only models without a setting of their own leave it");
        let b = Bench::new("g1", "gpu");
        let placement = b.host.supervisor.placement();
        let (worker, _) = placement.worker_started();
        b.report(worker, 1, &[KIND_EMBEDDER, KIND_OCR], &b.card);
        b.m().set_power(PowerPlan { igpu_allowed: false, ..PowerPlan::UNRESTRICTED });
        b.host.leave_switched_off(b.m());
        assert!(!placement.is_moving(Some(KIND_EMBEDDER)), "set by hand");
        assert!(placement.is_moving(Some(KIND_OCR)), "placed by the app");
    }

    #[test]
    fn a_model_that_still_loads_stays_off_a_used_card_s26_g2() {
        let _why = br_testwhy::why!("sweep 26 G2: only running models left a card another program needs, so one that was still loading, or a worker that had just started, went to that card; its wanted place changes too and comes back later");
        let b = Bench::new("g2", "auto");
        let placement = b.host.supervisor.placement();
        placement.worker_started();
        placement.set(BTreeMap::from([(KIND_EMBEDDER.to_string(), b.on_card())]));
        b.ask_for_the_card();
        assert!(!b.wanted_on_card(KIND_EMBEDDER));
        b.host.gpu_yield.release();
        b.host.back_to_cards(b.m());
        assert!(b.wanted_on_card(KIND_EMBEDDER));
    }

    #[test]
    fn a_model_that_was_still_leaving_comes_back_to_its_card_s26_g3() {
        let _why = br_testwhy::why!("sweep 26 G3: when the other program ended while a model was still moving off the card, its way back was forgotten and a model set by hand stayed on the processor; the way back is kept and tried again");
        let b = Bench::new("g3", "gpu");
        let placement = b.host.supervisor.placement();
        let (worker, _) = placement.worker_started();
        b.report(worker, 1, &[KIND_EMBEDDER], &b.card);
        b.ask_for_the_card();
        assert!(placement.is_moving(Some(KIND_EMBEDDER)) && !b.wanted_on_card(KIND_EMBEDDER));
        b.host.gpu_yield.release();
        b.host.back_to_cards(b.m());
        assert!(b.m().moving.is_off_cards(), "it is still on its way off the card");
        b.report(worker, 2, &[KIND_EMBEDDER], &DeviceId::cpu());
        assert!(!placement.is_moving(None));
        b.host.return_models(b.m());
        assert!(b.wanted_on_card(KIND_EMBEDDER));
        assert!(!b.m().moving.is_off_cards());
    }

    #[test]
    fn a_device_chosen_during_the_pause_is_kept_at_its_end_s26_g3() {
        let _why = br_testwhy::why!("sweep 26 G3: a device set by hand while another program used the graphics card was overruled at the end, because the model went back to the card it had before; a change of its setting forgets that card, and other models still go back");
        let b = Bench::new("g3b", "auto");
        let (worker, _) = b.host.supervisor.placement().worker_started();
        b.report(worker, 1, &[KIND_EMBEDDER, KIND_OCR], &b.card);
        b.ask_for_the_card();
        let left = || b.m().moving.left.lock().unwrap().iter().map(|l| l.0.clone()).collect::<Vec<_>>();
        assert_eq!(2, left().len());
        let mut s = b.host.core.settings().effective();
        s.inference.device = "cpu".to_string();
        b.host.on_settings_changed(s);
        assert_eq!([KIND_OCR], left()[..]);
    }
}
