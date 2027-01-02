// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! What the agent knows about the AI models in the worker: where each one should run (the placement)
//! and where it really runs (the last report). Sends nothing unless automatic placement is on.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use br_contracts::crash_trace::Active;
use br_contracts::model_pick::{KIND_EMBEDDER, KIND_NER, KIND_NSFW, KIND_OCR, KIND_WHISPER};
use br_contracts::placement::auto_placement_on;
use br_contracts::{
    DeviceId, DeviceTrouble, ModelMove, ModelPlacement, ModelRuns, Placement, PlacementReport, PlannedMove, RunTotals, RunningModel,
    SelfTest,
};

use crate::util::AgentLog;

pub const MOVE_LIMIT: Duration = Duration::from_secs(10 * 60);
const WORKER_ENDED: &str = "the AI worker ended during the move";
const TOO_LONG: &str = "it took too long";
const ON_PROCESSOR: &str = "it did not start there";
const LIMIT_STEP_MB: u32 = 512;

#[derive(Debug, Clone)]
struct Step {
    planned: PlannedMove,
    to: ModelPlacement,
    was: ModelPlacement,
    back: ModelPlacement,
    generation: u64,
    since: Instant,
}

#[derive(Debug, Clone)]
pub struct EndedMove {
    pub planned: PlannedMove,
    pub to: ModelPlacement,
    pub was: ModelPlacement,
    pub failed: Option<String>,
    pub stuck: bool,
    pub report: Option<ModelMove>,
}

#[derive(Debug, Clone)]
pub struct BadEnd {
    pub model: String,
    pub device: DeviceId,
    pub loading: bool,
    pub hung: bool,
    pub others: bool,
}

fn processor() -> ModelPlacement {
    ModelPlacement { device: DeviceId::cpu(), precision: None, runtime: None }
}

pub fn models_placed_by(key: &str) -> &'static [&'static str] {
    match forget_after(key) {
        Forget::Device(which) => which,
        _ => &[],
    }
}

enum Forget {
    Device(&'static [&'static str]),
    Precision(&'static [&'static str]),
    Version,
    Nothing,
}

fn forget_after(why: &str) -> Forget {
    match why {
        "inference.device" | "inference.gpuAdapter" | "inference.runtime" => {
            Forget::Device(&[KIND_EMBEDDER, KIND_NER, KIND_WHISPER])
        }
        "ocr.device" => Forget::Device(&[KIND_OCR, KIND_NER]),
        "privacy.nsfwDevice" | "privacy.nsfwGpuAdapter" => Forget::Device(&[KIND_NSFW]),
        "ocr.precision" | "perf.ocrPrecisionBest" => Forget::Precision(&[KIND_OCR]),
        "privacy.nsfwPrecision" => Forget::Precision(&[KIND_NSFW]),
        "inference.embeddingPrecision" => Forget::Precision(&[KIND_EMBEDDER]),
        "inference.nerPrecision" => Forget::Precision(&[KIND_NER]),
        "models" | "inference.modelDir" | "inference.edition" | "inference.embeddingModel" | "ocr.model"
        | "inference.imageTokens" | "audio.whisperModel" => Forget::Version,
        _ => Forget::Nothing,
    }
}

#[derive(Debug, Clone, Default)]
struct Book {
    enabled: bool,
    want: Placement,
    changed: bool,
    sent: u64,
    restarting: bool,
    worker: u64,
    seen: PlacementReport,
    tests: Vec<SelfTest>,
    new_tests: Vec<SelfTest>,
    totals: Vec<ModelRuns>,
    new_runs: Vec<ModelRuns>,
    steps: Vec<Step>,
    ended: Vec<EndedMove>,
    closing: bool,
    troubles_seen: u64,
    new_troubles: Vec<DeviceTrouble>,
    bad_ends: Vec<BadEnd>,
}

#[derive(Default)]
pub struct PlacementBook {
    book: Mutex<Book>,
    on_fault: OnceLock<Box<dyn Fn() + Send + Sync>>,
}

impl PlacementBook {
    pub fn on_by_env() -> bool {
        auto_placement_on()
    }

    pub fn new(enabled: bool) -> Self {
        Self {
            book: Mutex::new(Book {
                enabled,
                ..Book::default()
            }),
            on_fault: OnceLock::new(),
        }
    }

    pub fn call_on_fault(&self, f: impl Fn() + Send + Sync + 'static) {
        let _ = self.on_fault.set(Box::new(f));
    }

    fn tell_fault(&self) {
        if let Some(f) = self.on_fault.get() {
            f();
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.lock().enabled
    }

    fn lock(&self) -> MutexGuard<'_, Book> {
        self.book.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn running(&self) -> BTreeMap<String, RunningModel> {
        self.lock().seen.models.clone()
    }

    pub fn wanted(&self) -> Placement {
        self.lock().want.clone()
    }

    pub fn worker_started(&self) -> (u64, Option<Placement>) {
        let mut b = self.lock();
        b.worker += 1;
        b.sent = 0;
        b.seen = PlacementReport::default();
        b.totals.clear();
        b.tests.clear();
        b.restarting = false;
        b.closing = false;
        b.troubles_seen = 0;
        let something = !b.want.models.is_empty() || b.want.paused.is_some() || b.want.memory_limit_mb.is_some() || b.want.amd;
        b.changed = b.enabled && something;
        (b.worker, b.changed.then(|| b.want.clone()))
    }

    pub fn worker_ended(&self, worker: u64) {
        let mut b = self.lock();
        if b.worker == worker {
            b.seen = PlacementReport::default();
            if !b.closing && !b.restarting {
                b.end_steps(|_| true, WORKER_ENDED, false);
            }
        }
    }

    pub fn worker_closing(&self) {
        self.lock().closing = true;
    }

    pub fn restore(&self, models: BTreeMap<String, ModelPlacement>) {
        let mut b = self.lock();
        if b.want.models.is_empty() && !models.is_empty() {
            b.decide(models);
        }
    }

    pub fn allow_amd(&self, allowed: bool) -> Vec<String> {
        let mut b = self.lock();
        if b.want.amd == allowed || !b.enabled {
            return Vec::new();
        }
        b.want.amd = allowed;
        let mut models = b.want.models.clone();
        let mut left = Vec::new();
        for (name, m) in models.iter_mut().filter(|(_, m)| !allowed && m.device.is_amd_card()) {
            *m = processor();
            left.push(name.clone());
        }
        b.steps.retain(|s| allowed || !s.to.device.is_amd_card());
        for s in &mut b.steps {
            if !allowed && s.back.device.is_amd_card() {
                s.back = processor();
            }
        }
        b.decide(models);
        left
    }

    pub fn note_bad_end(&self, active: &[Active], hung: bool) {
        let mut b = self.lock();
        let running = b.seen.models.clone();
        let mut models = b.want.models.clone();
        for a in active {
            let places = models.get(&a.model).map(|m| &m.device);
            let place = places.into_iter().chain(running.get(&a.model).map(|r| &r.device)).find(|d| a.is_on(d)).cloned();
            let Some(device) = place else { continue };
            let elsewhere = |d: &DeviceId| *d != DeviceId::cpu() && !d.same_device(&device);
            let others = running.values().any(|r| elsewhere(&r.device));
            models.insert(a.model.clone(), processor());
            b.bad_ends.push(BadEnd { model: a.model.clone(), device, loading: a.loading, hung, others });
        }
        if models != b.want.models {
            b.decide(models);
        }
        let any = !b.bad_ends.is_empty();
        drop(b);
        if any {
            self.tell_fault();
        }
    }

    pub fn take_bad_ends(&self) -> Vec<BadEnd> {
        std::mem::take(&mut self.lock().bad_ends)
    }

    pub fn take_troubles(&self) -> Vec<DeviceTrouble> {
        std::mem::take(&mut self.lock().new_troubles)
    }

    pub fn start_move(&self, planned: PlannedMove, to: ModelPlacement, back: Option<ModelPlacement>, now: Instant) -> bool {
        let mut b = self.lock();
        let Some(was) = b.seen.models.get(&planned.model).map(RunningModel::as_placed) else {
            return false;
        };
        if !b.enabled || b.restarting || b.steps.iter().any(|s| s.planned.model == planned.model) {
            return false;
        }
        let same = |wanted: &Option<String>, runs: &Option<String>| wanted.is_none() || wanted == runs;
        if was.device == to.device && same(&to.precision, &was.precision) && same(&to.runtime, &was.runtime) {
            return false;
        }
        let mut models = b.want.models.clone();
        models.insert(planned.model.clone(), to.clone());
        b.decide(models);
        let generation = b.want.generation;
        b.steps.push(Step { planned, to, back: back.unwrap_or_else(|| was.clone()), was, generation, since: now });
        true
    }

    pub fn want_elsewhere(&self, model: &str, from: &ModelPlacement, to: ModelPlacement) -> Option<bool> {
        let mut b = self.lock();
        if !b.enabled || b.want.models.get(model) != Some(from) {
            return None;
        }
        let steps = b.steps.len();
        b.steps.retain(|s| s.planned.model != model);
        let was_moving = b.steps.len() != steps;
        let mut models = b.want.models.clone();
        models.insert(model.to_string(), to);
        b.decide(models);
        Some(was_moving)
    }

    pub fn leave_out(&self, slept: Duration, now: Instant) {
        for s in &mut self.lock().steps {
            s.since = (s.since + slept).min(now);
        }
    }

    pub fn is_moving(&self, model: Option<&str>) -> bool {
        self.lock().steps.iter().any(|s| model.is_none_or(|m| m == s.planned.model))
    }

    pub fn take_ended(&self, now: Instant) -> Vec<EndedMove> {
        let mut b = self.lock();
        let late = |s: &Step| now.saturating_duration_since(s.since) >= MOVE_LIMIT;
        let loaded = b.seen.models.clone();
        b.steps.retain(|s| !late(s) || loaded.contains_key(&s.planned.model));
        b.end_steps(late, TOO_LONG, true);
        std::mem::take(&mut b.ended)
    }

    pub fn set_memory_limit(&self, mb: u32) {
        let mut b = self.lock();
        let mb = mb / LIMIT_STEP_MB * LIMIT_STEP_MB;
        if b.want.memory_limit_mb != Some(mb) {
            let models = b.want.models.clone();
            b.want.memory_limit_mb = Some(mb);
            b.decide(models);
        }
    }

    pub fn note_sent(&self, worker: u64, generation: u64) {
        let mut b = self.lock();
        if b.worker != worker {
            return;
        }
        b.sent = b.sent.max(generation);
        if generation == b.want.generation {
            b.changed = false;
        }
        b.learn();
    }

    pub fn note_report(&self, worker: u64, report: &PlacementReport) {
        let mut b = self.lock();
        if b.worker != worker {
            return;
        }
        if let Some(runs) = report.runs.as_ref().filter(|_| b.enabled) {
            b.count(runs);
        }
        if report.sequence <= b.seen.sequence {
            return;
        }
        let line = format!("worker models: {} (placement {})", report.summary(), report.generation);
        if b.enabled {
            AgentLog::info(&line);
        } else {
            AgentLog::debug(&line);
        }
        for t in &report.tests {
            if b.enabled && !b.tests.contains(t) {
                b.new_tests.push(t.clone());
            }
        }
        b.tests.clone_from(&report.tests);
        let seen = b.troubles_seen;
        if b.enabled {
            b.new_troubles.extend(report.troubles.iter().filter(|t| t.number > seen).cloned());
            b.troubles_seen = report.troubles.iter().map(|t| t.number).max().unwrap_or(0).max(seen);
        }
        b.seen = report.clone();
        b.follow_steps();
        b.learn();
        let any = !b.new_troubles.is_empty() || b.new_tests.iter().any(|t| t.wrong.is_some());
        drop(b);
        if any {
            self.tell_fault();
        }
    }

    pub fn take_tests(&self) -> Vec<SelfTest> {
        std::mem::take(&mut self.lock().new_tests)
    }

    pub fn move_off(&self, model: &str, bad: &DeviceId) -> bool {
        let mut b = self.lock();
        if b.steps.iter().any(|s| s.planned.model == model && s.to.device.same_device(bad)) {
            return false;
        }
        let mut models = b.want.models.clone();
        let was_there = models.get(model).is_some_and(|m| m.device.same_device(bad));
        if was_there {
            models.insert(model.to_string(), processor());
            b.decide(models);
        }
        was_there
    }

    pub fn pause(&self, model: Option<&str>) {
        let mut b = self.lock();
        if b.want.paused.as_deref() != model {
            let models = b.want.models.clone();
            b.want.paused = model.map(str::to_string);
            b.decide(models);
        }
    }

    pub fn take_runs(&self) -> Vec<ModelRuns> {
        std::mem::take(&mut self.lock().new_runs)
    }

    pub fn set(&self, models: BTreeMap<String, ModelPlacement>) {
        let mut b = self.lock();
        if b.want.models != models {
            b.decide(models);
        }
    }

    pub fn forget_for_restart(&self, why: &str) {
        let mut b = self.lock();
        b.restarting = true;
        b.forget(why);
    }

    pub fn forget_after_change(&self, keys: &[&str]) {
        let mut b = self.lock();
        for key in keys {
            b.forget(key);
        }
    }

    pub fn forget_models(&self, which: &[&str]) {
        let mut b = self.lock();
        let mut models = b.want.models.clone();
        models.retain(|k, _| !which.contains(&k.as_str()));
        b.steps.retain(|s| !which.contains(&s.planned.model.as_str()));
        if models != b.want.models {
            b.decide(models);
        }
    }

    pub fn to_ask(&self) -> Option<(u64, Placement)> {
        let b = self.lock();
        (b.enabled && !b.restarting && !b.steps.is_empty()).then(|| (b.worker, b.want.clone()))
    }

    pub fn to_send(&self) -> Option<(u64, Placement)> {
        let b = self.lock();
        (b.enabled && b.changed && !b.restarting).then(|| (b.worker, b.want.clone()))
    }
}

impl Book {
    fn forget(&mut self, why: &str) {
        let mut models = self.want.models.clone();
        match forget_after(why) {
            Forget::Nothing => return,
            Forget::Device(which) => models.retain(|k, _| !which.contains(&k.as_str())),
            Forget::Precision(which) => {
                models.retain(|k, m| !(which.contains(&k.as_str()) && m.device.is_amd_card()));
                for (_, m) in models.iter_mut().filter(|(k, _)| which.contains(&k.as_str())) {
                    m.precision = None;
                }
            }
            Forget::Version => {
                models.retain(|_, m| !m.device.is_amd_card());
                for m in models.values_mut() {
                    m.precision = None;
                }
            }
        }
        if models != self.want.models {
            let kept = models.clone();
            self.steps.retain(|s| kept.get(&s.planned.model) == Some(&s.to));
            self.decide(models);
        }
    }

    fn end_steps(&mut self, which: impl Fn(&Step) -> bool, why: &str, stuck: bool) {
        let (over, on): (Vec<Step>, Vec<Step>) = std::mem::take(&mut self.steps).into_iter().partition(which);
        self.steps = on;
        for s in over {
            self.end(s, Some(why.to_string()), stuck, None);
        }
    }

    fn end(&mut self, s: Step, failed: Option<String>, stuck: bool, report: Option<ModelMove>) {
        let mut models = self.want.models.clone();
        if failed.is_some() && models.get(&s.planned.model) == Some(&s.to) && s.back != s.to {
            models.insert(s.planned.model.clone(), s.back.clone());
            self.decide(models);
            if !s.back.device.same_device(&s.was.device) {
                self.steps.push(Step {
                    planned: PlannedMove { to: s.back.device.clone(), ..s.planned.clone() },
                    to: s.back.clone(),
                    generation: self.want.generation,
                    since: Instant::now(),
                    ..s.clone()
                });
            }
        }
        self.ended.push(EndedMove { planned: s.planned, to: s.to, was: s.was, failed, stuck, report });
    }

    fn follow_steps(&mut self) {
        let seen = self.seen.clone();
        for s in std::mem::take(&mut self.steps) {
            let model = &s.planned.model;
            let told = seen.moves.iter().find(|m| m.model == *model && m.generation >= s.generation);
            let runs = seen.models.get(model).filter(|r| r.generation >= s.generation);
            match (told, runs) {
                (Some(m), _) => {
                    let note = (!m.ok).then(|| m.note.clone().unwrap_or_default());
                    self.end(s, note, false, Some(m.clone()));
                }
                (None, Some(r)) if r.fallback => self.end(s, Some(ON_PROCESSOR.to_string()), false, None),
                (None, Some(r)) if r.device.same_device(&s.to.device) => self.end(s, None, false, None),
                _ => self.steps.push(s),
            }
        }
    }

    fn count(&mut self, runs: &[ModelRuns]) {
        for r in runs {
            let before = self.totals.iter().find(|t| t.setup == r.setup).map(|t| &t.totals);
            let new = before.map_or_else(|| r.totals.clone(), |b| r.totals.since(b));
            if new == RunTotals::default() {
                continue;
            }
            if let Some(have) = self.new_runs.iter_mut().find(|n| n.setup == r.setup) {
                have.totals.merge(&new);
            } else {
                self.new_runs.push(ModelRuns {
                    setup: r.setup.clone(),
                    totals: new,
                });
            }
        }
        self.totals = runs.to_vec();
    }

    fn decide(&mut self, models: BTreeMap<String, ModelPlacement>) {
        if self.enabled {
            self.want.models = models;
            self.want.generation += 1;
            self.changed = true;
        }
    }

    fn learn(&mut self) {
        if !self.enabled || self.changed || self.restarting || self.seen.generation != self.sent {
            return;
        }
        let mut models = self.want.models.clone();
        for (k, m) in &self.seen.models {
            models.entry(k.clone()).or_insert_with(|| m.as_placed());
        }
        if models != self.want.models {
            self.decide(models);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(sequence: u64, generation: u64) -> PlacementReport {
        let model = RunningModel {
            device: DeviceId::npu(),
            precision: Some("fp16".into()),
            runtime: "OpenVINO".into(),
            text_device: None,
            generation: 0,
            fallback: false,
        };
        PlacementReport {
            sequence,
            generation,
            models: BTreeMap::from([("ocr".to_string(), model)]),
            runs: None,
            tests: Vec::new(),
            moves: Vec::new(),
            troubles: Vec::new(),
        }
    }

    #[test]
    fn switched_off_it_only_listens() {
        let _why = br_testwhy::why!("verified behavior (hardware order, step B): with automatic placement off the agent keeps the report but must never send a placement");
        let book = PlacementBook::new(false);
        let (worker, first) = book.worker_started();
        assert!(first.is_none());
        book.note_report(worker, &report(1, 0));
        book.set(BTreeMap::from([("ocr".to_string(), report(1, 0).models["ocr"].as_placed())]));
        assert_eq!(book.running()["ocr"].device, DeviceId::npu());
        assert!(book.to_send().is_none());
        assert_eq!(book.wanted().generation, 0);
        assert!(book.worker_started().1.is_none());
    }

    #[test]
    fn learned_choice_is_sent_to_the_next_worker() {
        let _why = br_testwhy::why!("verified behavior (hardware order, step B): the first placement is what the worker chose itself; the next worker gets it at its start, and a report of an old worker changes nothing");
        let book = PlacementBook::new(true);
        let (old, _) = book.worker_started();
        book.note_report(old, &report(1, 0));
        let (_, sent) = book.to_send().expect("learned placement");
        assert_eq!(sent.models["ocr"].device, DeviceId::npu());
        let (new, first) = book.worker_started();
        assert_eq!(first, Some(sent));
        book.note_report(old, &report(9, 0));
        assert!(book.running().is_empty());
        book.forget_for_restart("ocr.device");
        assert!(book.to_send().is_none());
        assert!(book.worker_started().1.is_none());
        assert_ne!(new, old);
    }

    #[test]
    fn a_change_of_settings_forgets_only_the_places_it_is_about() {
        let _why = br_testwhy::why!("verified behavior (hardware order, step G): every change of settings that restarts the worker forgot all places, so all models began on the processor again; only the changed device forgets its models");
        let book = PlacementBook::new(true);
        let models = [KIND_OCR, KIND_NER, KIND_EMBEDDER, KIND_NSFW];
        book.set(models.iter().map(|m| (m.to_string(), on(DeviceId::npu()))).collect());
        book.forget_for_restart("log.level");
        assert_eq!(book.wanted().models.len(), 4);
        book.forget_after_change(&["log.level", "ocr.device"]);
        let left: Vec<String> = book.wanted().models.into_keys().collect();
        assert_eq!(left, [KIND_EMBEDDER, KIND_NSFW]);
    }

    #[test]
    fn amd_that_is_turned_off_leaves_no_model_there() {
        let _why = br_testwhy::why!("verified behavior (hardware order, step G): when AMD is turned off every model on the card goes to the processor in one step, and models on other devices stay");
        let card = DeviceId::card(false, r"PCI\VEN_1002&DEV_73FF\1");
        let book = PlacementBook::new(true);
        book.allow_amd(true);
        book.set(BTreeMap::from([(KIND_NSFW.to_string(), on(card.clone())), (KIND_OCR.to_string(), on(DeviceId::npu()))]));
        assert_eq!(book.allow_amd(false), [KIND_NSFW]);
        let want = book.wanted();
        assert!(!want.amd && want.models[KIND_NSFW].device == DeviceId::cpu() && want.models[KIND_OCR].device == DeviceId::npu());
    }

    #[test]
    fn a_wrong_answer_moves_the_model_to_the_processor() {
        let _why = br_testwhy::why!("verified behavior (hardware order, step D): after a wrong answer in the built-in test only that model on that device goes to the processor, and the agent hears of each test once");
        let book = PlacementBook::new(true);
        let (worker, _) = book.worker_started();
        let on = |device: DeviceId| ModelPlacement { device, precision: None, runtime: None };
        book.set(BTreeMap::from([("ocr".to_string(), on(DeviceId::npu())), ("ner".to_string(), on(DeviceId::npu()))]));
        let setup = br_contracts::ModelSetup {
            model: "ocr".into(),
            variant: None,
            model_hash: "aa".into(),
            device: DeviceId::npu(),
            precision: None,
            runtime: "OpenVINO".into(),
            runtime_version: "1".into(),
            driver: "1".into(),
        };
        let test = SelfTest { setup, at: 50, last_good: Some(10), wrong: Some("12 % other characters".into()) };
        for sequence in 1..3 {
            book.note_report(worker, &PlacementReport { tests: vec![test.clone()], ..report(sequence, 1) });
        }
        assert_eq!(book.take_tests(), [test]);
        assert!(book.take_tests().is_empty());

        book.move_off("ocr", &DeviceId::npu());
        let want = book.wanted();
        assert_eq!(want.models["ocr"].device, DeviceId::cpu());
        assert_eq!(want.models["ner"].device, DeviceId::npu());

        book.pause(Some("embedder"));
        assert_eq!(book.to_send().and_then(|(_, p)| p.paused).as_deref(), Some("embedder"));
        book.pause(None);
        assert_eq!(book.wanted().paused, None);
    }

    fn on(device: DeviceId) -> ModelPlacement {
        ModelPlacement { device, precision: Some("fp16".into()), runtime: Some("OpenVINO".into()) }
    }

    fn moving(to: DeviceId, back: Option<ModelPlacement>) -> (PlacementBook, u64, u64) {
        let book = PlacementBook::new(true);
        let (worker, _) = book.worker_started();
        book.note_report(worker, &report(1, 0));
        let planned = PlannedMove {
            at: 1,
            model: "ocr".into(),
            from: DeviceId::npu(),
            to: to.clone(),
            reason: "x".into(),
            now_percent: 0,
            after_percent: 0,
        };
        assert!(book.start_move(planned, on(to), back, Instant::now()));
        let generation = book.wanted().generation;
        book.note_sent(worker, generation);
        (book, worker, generation)
    }

    fn told(generation: u64, to: DeviceId, ok: bool) -> ModelMove {
        ModelMove {
            model: "ocr".into(),
            generation,
            from: DeviceId::npu(),
            to,
            ok,
            note: (!ok).then(|| "no".to_string()),
            ms: 1,
            memory_before_mb: 1,
            memory_after_mb: 1,
        }
    }

    #[test]
    fn a_model_already_on_the_device_is_not_moved_again() {
        let _why = br_testwhy::why!("verified behavior (hardware order, step F): a second move to the same device loaded the model twice while another program used the card; the same place is no move");
        let book = PlacementBook::new(true);
        let (worker, _) = book.worker_started();
        book.note_report(worker, &report(1, 0));
        let runs = book.running()["ocr"].as_placed();
        let planned = PlannedMove {
            at: 1,
            model: "ocr".into(),
            from: runs.device.clone(),
            to: runs.device.clone(),
            reason: "x".into(),
            now_percent: 0,
            after_percent: 0,
        };
        let generation = book.wanted().generation;
        assert!(!book.start_move(planned.clone(), runs.clone(), None, Instant::now()));
        assert!(!book.start_move(planned, ModelPlacement { precision: None, runtime: None, ..runs }, None, Instant::now()));
        assert!(!book.is_moving(None) && book.wanted().generation == generation);
    }

    #[test]
    fn a_move_ends_only_when_the_worker_reports_it() {
        let _why = br_testwhy::why!("verified behavior (hardware order, step F): a move counts only after the worker says it is done, else a wish that failed counts as a move and the planner waits for nothing");
        let card = DeviceId::card(true, "x");
        let (book, worker, generation) = moving(card.clone(), None);
        book.note_report(worker, &report(2, generation));
        assert!(book.take_ended(Instant::now()).is_empty() && book.is_moving(Some("ocr")));
        book.note_report(worker, &PlacementReport { moves: vec![told(generation, card.clone(), true)], ..report(3, generation) });
        let ended = book.take_ended(Instant::now());
        assert!(ended.len() == 1 && ended[0].failed.is_none() && !book.is_moving(None));
        assert_eq!(book.wanted().models["ocr"].device, card);
    }

    #[test]
    fn a_failed_move_leaves_the_model_where_it_was() {
        let _why = br_testwhy::why!("verified behavior (hardware order, step F): after a failed move the next worker must not start the model on the device that failed");
        let card = DeviceId::card(true, "x");
        let (book, worker, generation) = moving(card.clone(), None);
        book.note_report(worker, &PlacementReport { moves: vec![told(generation, card.clone(), false)], ..report(2, generation) });
        assert_eq!(book.take_ended(Instant::now())[0].failed.as_deref(), Some("no"));
        assert_eq!(book.wanted().models["ocr"].device, DeviceId::npu());

        let (book, worker, _) = moving(card.clone(), None);
        book.worker_ended(worker);
        assert_eq!(book.wanted().models["ocr"].device, DeviceId::npu(), "the worker crashed during the move");
        assert!(book.take_ended(Instant::now())[0].failed.is_some());

        let (book, worker, _) = moving(card, None);
        book.worker_closing();
        book.worker_ended(worker);
        assert!(book.is_moving(None), "a worker that was stopped on purpose is not a failed move");
    }

    #[test]
    fn a_failed_move_off_a_used_card_ends_on_the_processor() {
        let _why = br_testwhy::why!("verified behavior (hardware order, step F): a model that must leave a card and cannot go to its first choice goes to the processor, not back to the card another program uses");
        let card = DeviceId::card(true, "x");
        let (book, worker, generation) = moving(card.clone(), Some(on(DeviceId::cpu())));
        book.note_report(worker, &PlacementReport { moves: vec![told(generation, card, false)], ..report(2, generation) });
        assert_eq!(book.take_ended(Instant::now()).len(), 1);
        assert_eq!(book.wanted().models["ocr"].device, DeviceId::cpu());
        assert!(book.is_moving(Some("ocr")), "the way to the processor is a move of its own");
    }

    #[test]
    fn a_move_that_never_ends_is_given_up() {
        let _why = br_testwhy::why!("verified behavior (hardware order, step F): a load that hangs on a device must not stop all later moves");
        let (book, _, _) = moving(DeviceId::card(true, "x"), None);
        assert!(book.take_ended(Instant::now()).is_empty());
        let ended = book.take_ended(Instant::now() + MOVE_LIMIT);
        assert!(ended.len() == 1 && ended[0].stuck);
        assert_eq!(book.wanted().models["ocr"].device, DeviceId::npu());
    }

    #[test]
    fn sleep_does_not_count_as_the_time_of_a_move_s26_g4() {
        let _why = br_testwhy::why!("sweep 26 G4: a PC that slept during a move came back after the limit, so the move counted as hung and the device was blocked; the time asleep is left out");
        let (book, _, _) = moving(DeviceId::card(true, "x"), None);
        let awake = Instant::now() + MOVE_LIMIT + Duration::from_secs(60);
        book.leave_out(MOVE_LIMIT, awake);
        assert!(book.take_ended(awake).is_empty() && book.is_moving(Some("ocr")));
        let ended = book.take_ended(awake + MOVE_LIMIT);
        assert!(ended.len() == 1 && ended[0].stuck, "a move that hangs still ends");
    }
}
