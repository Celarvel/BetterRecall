// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! What the agent knows about the AI models in the worker: where each one should run (the placement)
//! and where it really runs (the last report). Sends nothing unless automatic placement is on.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};

use br_contracts::placement::auto_placement_on;
use br_contracts::{ModelPlacement, ModelRuns, Placement, PlacementReport, RunTotals, RunningModel};

use crate::util::AgentLog;

#[derive(Debug, Clone, Default)]
struct Book {
    enabled: bool,
    want: Placement,
    changed: bool,
    sent: u64,
    restarting: bool,
    worker: u64,
    seen: PlacementReport,
    totals: Vec<ModelRuns>,
    new_runs: Vec<ModelRuns>,
}

#[derive(Debug, Default)]
pub struct PlacementBook {
    book: Mutex<Book>,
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
        }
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
        b.restarting = false;
        b.changed = b.enabled && !b.want.models.is_empty();
        (b.worker, b.changed.then(|| b.want.clone()))
    }

    pub fn worker_ended(&self, worker: u64) {
        let mut b = self.lock();
        if b.worker == worker {
            b.seen = PlacementReport::default();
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
        b.seen = report.clone();
        b.learn();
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

    pub fn forget_for_restart(&self) {
        let mut b = self.lock();
        b.restarting = true;
        b.decide(BTreeMap::new());
    }

    pub fn learn_again(&self) {
        self.lock().decide(BTreeMap::new());
    }

    pub fn to_send(&self) -> Option<(u64, Placement)> {
        let b = self.lock();
        (b.enabled && b.changed && !b.restarting).then(|| (b.worker, b.want.clone()))
    }
}

impl Book {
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
    use br_contracts::DeviceId;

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
        book.forget_for_restart();
        assert!(book.to_send().is_none());
        assert!(book.worker_started().1.is_none());
        assert_ne!(new, old);
    }
}
