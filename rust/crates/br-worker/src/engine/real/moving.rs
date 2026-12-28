// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! A loaded model moves to another device: the new copy is loaded and tested beside the old one,
//! then the two are swapped. When that fails, the old one stays.

use std::any::Any;

use br_contracts::model_pick::KIND_WHISPER;
use br_contracts::usage::sample_ram_mb;
use br_contracts::{DeviceId, ModelMove, ModelPlacement};

use super::*;

const BACK_WAIT: Duration = Duration::from_secs(5 * 60);
const SPARE_MB: f64 = 1024.0;
const CANCELLED: &str = "no longer wanted";

struct Job {
    kind: &'static str,
    slot: Slot,
    want: ModelPlacement,
    was: ModelPlacement,
    was_generation: u64,
    generation: u64,
}

#[derive(Default)]
pub(super) struct MoveBook {
    waiting: Vec<Job>,
    current: Option<(&'static str, u64)>,
    working: bool,
    done: Vec<ModelMove>,
}

impl MoveBook {
    pub fn add(&mut self, kind: &'static str, slot: Slot, want: &ModelPlacement, now: &br_contracts::RunningModel, generation: u64) {
        self.cancel(kind);
        self.waiting.push(Job {
            kind,
            slot,
            want: want.clone(),
            was: now.as_placed(),
            was_generation: now.generation,
            generation,
        });
    }

    pub fn cancel(&mut self, kind: &str) {
        self.waiting.retain(|j| j.kind != kind);
    }

    pub fn generation_before(&self, kind: &str) -> Option<u64> {
        let waits = self.waiting.iter().find(|j| j.kind == kind).map(|j| j.was_generation);
        self.current.filter(|c| c.0 == kind).map(|c| c.1).or(waits)
    }

    pub fn done(&self) -> Vec<ModelMove> {
        self.done.clone()
    }

    fn next(&mut self) -> Option<Job> {
        self.current = None;
        if self.waiting.is_empty() {
            self.working = false;
            return None;
        }
        let job = self.waiting.remove(0);
        self.current = Some((job.kind, job.was_generation));
        Some(job)
    }

    fn finish(&mut self, m: ModelMove) {
        self.current = None;
        self.done.retain(|d| d.model != m.model);
        self.done.push(m);
    }
}

#[derive(PartialEq)]
struct Version {
    model: String,
    vision: bool,
    head: bool,
}

fn slots(slot: Slot) -> Vec<Slot> {
    if slot == Slot::TextTower { vec![slot, Slot::VisionTower] } else { vec![slot] }
}

impl RealState {
    fn version_of(&self, slot: Slot) -> Version {
        let model = match slot {
            Slot::Ocr => self.ocr_loaded_model.map(|m| m.as_str().to_string()),
            Slot::Whisper => self.whisper_model.map(|m| m.component_id().to_string()),
            Slot::TextTower => self.embedder.as_ref().map(|e| {
                format!("{} {} {:?} {}", e.manifest.id, e.manifest.revision, e.manifest.index_version, e.image_tokens())
            }),
            Slot::Nsfw => self.nsfw.as_ref().map(|g| g.filter.manifest.hash.clone()),
            _ => None,
        };
        Version {
            model: model.unwrap_or_default(),
            vision: slot == Slot::TextTower && self.embedder.as_ref().is_some_and(Embedder::has_vision),
            head: slot == Slot::TextTower && self.nsfw_head.is_some(),
        }
    }

    fn take_model(&mut self, slot: Slot) -> Box<dyn Any + Send> {
        for s in slots(slot) {
            self.residency.unloaded(s);
        }
        match slot {
            Slot::Ocr => {
                self.ocr_loaded_model = None;
                Box::new(self.ocr.take())
            }
            Slot::TextTower => {
                self.choice = None;
                Box::new((self.embedder.take(), self.nsfw_head.take()))
            }
            Slot::Nsfw => Box::new(self.nsfw.take()),
            Slot::Ner => Box::new(self.ner.take()),
            Slot::Whisper => {
                self.whisper_device = None;
                self.whisper_model = None;
                Box::new(self.whisper.take())
            }
            _ => Box::new(()),
        }
    }

    fn put_model(&mut self, slot: Slot, from: &mut Self) {
        self.absorb(from);
        if slot == Slot::Ner && self.ner.is_none() && from.ner.is_some() {
            self.ner = from.ner.take();
            self.ner_precision_loaded = from.ner_precision_loaded.take();
            self.residency.loaded(slot, Residency::estimate_mb(slot), Instant::now());
        }
    }

    fn note_place(&mut self, kind: &str, slot: Slot) {
        match self.loaded_model(slot) {
            Some(r) => self.running.insert(kind.to_string(), r),
            None => self.running.remove(kind),
        };
    }

    fn is_wanted(&self, job: &Job) -> bool {
        self.placement.models.get(job.kind) == Some(&job.want)
    }

    // PRIVACY: a moved model sees no screen before it gave the right answers to the built-in test on its new device.
    fn load_moved(&mut self, job: &Job, before: &Version, choice: Option<DeviceChoice>) -> Result<(), String> {
        self.tests.helper = true;
        let loaded = self.load_for_check(job.kind);
        self.tests.helper = false;
        loaded.map_err(|e| WorkerErrors::clean(&e.wire_message()))?;
        let Some(now) = self.loaded_model(job.slot) else {
            return Err("the model did not load".to_string());
        };
        if !now.device.same_device(&job.want.device) {
            return Err(format!("it loaded on {}", now.device));
        }
        if job.want.precision.is_some() && now.precision != job.want.precision {
            return Err(format!("it loaded as {}", now.precision.as_deref().unwrap_or("-")));
        }
        if self.version_of(job.slot) != *before {
            return Err("another version of the model loaded".to_string());
        }
        if let Some(e) = &self.embedder {
            self.choice = choice.map(|c| DeviceChoice {
                device: e.device.label().to_string(),
                device_id: e.device.id.clone(),
                ep: e.device.ep.clone(),
                model: c.model,
                text_device_id: None,
                precision: e.precision.clone(),
            });
        }
        if now.device == DeviceId::cpu() || self.passes_new_test(job.kind, job.slot) {
            return Ok(());
        }
        if job.kind == KIND_WHISPER && let Some(w) = self.whisper.take() {
            std::mem::forget(w);
        }
        Err("the built-in test did not pass".to_string())
    }

    fn is_short_for(&self, slot: Slot) -> bool {
        let estimate: u32 = slots(slot).into_iter().map(Residency::estimate_mb).sum();
        let (free, _) = crate::memory::system_memory_mb();
        slot != Slot::Ner && free > 0.0 && free < f64::from(estimate) * 3.0 + SPARE_MB
    }
}

impl RealEngine {
    pub(super) fn start_moves(&self) {
        let home = {
            let mut st = self.state.lock().expect("real engine lock");
            if st.moves.working || st.moves.waiting.is_empty() {
                return;
            }
            st.moves.working = true;
            st.home.clone()
        };
        if self.background {
            let state = Arc::clone(&self.state);
            let back = Arc::clone(&self.slot_back);
            let thread = std::thread::Builder::new().name("BetterRecall.ModelMove".to_string()).spawn(move || {
                crate::models::needs::init_thread(home);
                run_moves(&state, &back);
            });
            match thread {
                Ok(_) => return,
                Err(e) => Log::warn(&format!("no thread for a move ({e}); moving now")),
            }
        }
        run_moves(&self.state, &self.slot_back);
    }
}

fn run_moves(state: &Mutex<RealState>, back: &Condvar) {
    let lock = || state.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        let Some(job) = lock().moves.next() else {
            return;
        };
        let started = Instant::now();
        let me = std::process::id();
        let before = sample_ram_mb(me);
        let mut held = false;
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| swap(state, back, &job, &mut held)))
            .unwrap_or_else(|_| Err("the move ended with an internal error".to_string()));
        let note = res.err();
        if note.is_some() {
            stay(state, back, &job, held);
        }
        crate::memory::trim_working_set("move");
        let after = sample_ram_mb(me);
        let ok = note.is_none();
        let line = format!("move {} {} -> {} in {} ms, memory {before} -> {after} MB", job.kind, job.was.device, job.want.device, started.elapsed().as_millis());
        match &note {
            None => Log::info(&format!("{line}: done")),
            Some(n) => Log::warn(&format!("{line}: not done ({n})")),
        }
        let mut st = lock();
        st.report_seq += 1;
        st.moves.finish(ModelMove {
            model: job.kind.to_string(),
            generation: job.generation,
            from: job.was.device,
            to: job.want.device,
            ok,
            note,
            ms: started.elapsed().as_millis() as u64,
            memory_before_mb: before.max(0) as u32,
            memory_after_mb: after.max(0) as u32,
        });
    }
}

fn wait_back<'a>(st: MutexGuard<'a, RealState>, back: &Condvar, slot: Slot) -> Result<MutexGuard<'a, RealState>, String> {
    let (st, _) = back.wait_timeout_while(st, BACK_WAIT, |s| s.out.contains(&slot)).unwrap_or_else(|e| e.into_inner());
    if st.out.contains(&slot) { Err("the old copy is still in use".to_string()) } else { Ok(st) }
}

// LOCK: loading and testing run without the state lock, so requests go on with the old copy; only the swap holds it.
fn swap(state: &Mutex<RealState>, back: &Condvar, job: &Job, held: &mut bool) -> Result<(), String> {
    let lock = || state.lock().unwrap_or_else(|e| e.into_inner());
    let mut st = wait_back(lock(), back, job.slot)?;
    if !st.is_wanted(job) {
        return Err(CANCELLED.to_string());
    }
    let version = st.version_of(job.slot);
    let choice = st.choice.clone();
    let mut new = st.scratch();
    if new.main.as_ref().is_some_and(|b| b.is_openvino_backend()) && new.probe_dml {
        new.main = None;
    }
    if st.is_short_for(job.slot) {
        Log::info(&format!("move {}: little free memory, the old copy goes first", job.kind));
        let old = st.take_model(job.slot);
        st.out.extend(slots(job.slot));
        *held = true;
        drop(st);
        drop(old);
        crate::memory::trim_working_set("old copy");
    } else {
        drop(st);
    }
    new.load_moved(job, &version, choice).inspect_err(|_| {
        let mut st = lock();
        if st.tests.absorb(std::mem::take(&mut new.tests)) {
            st.report_seq += 1;
        }
    })?;
    let mut st = lock();
    if !*held {
        st = wait_back(st, back, job.slot)?;
    }
    if !st.is_wanted(job) {
        return Err(CANCELLED.to_string());
    }
    let old = st.take_model(job.slot);
    st.put_model(job.slot, &mut new);
    st.run_failures.remove(job.kind);
    st.note_place(job.kind, job.slot);
    release(&mut st, back, job, *held);
    drop(st);
    drop(old);
    Ok(())
}

fn release(st: &mut RealState, back: &Condvar, job: &Job, held: bool) {
    if held {
        let mine = slots(job.slot);
        st.out.retain(|s| !mine.contains(s));
        st.keep_returned(job.slot);
        back.notify_all();
    }
}

fn stay(state: &Mutex<RealState>, back: &Condvar, job: &Job, held: bool) {
    let lock = || state.lock().unwrap_or_else(|e| e.into_inner());
    let mut st = lock();
    if st.is_wanted(job) {
        st.placement.models.insert(job.kind.to_string(), job.was.clone());
    }
    if !held {
        return;
    }
    let mut old = st.scratch();
    drop(st);
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match job.slot {
        Slot::TextTower => old.ensure_embedder(),
        Slot::Nsfw => old.ensure_nsfw(),
        Slot::Whisper => old.load_whisper(),
        Slot::Ner => old.ensure_ner(),
        _ => old.ensure_ocr(),
    }));
    if let Ok(Err(e)) = &res {
        Log::warn(&format!("move {}: the old copy did not load again: {}", job.kind, e.wire_message()));
    }
    let mut st = lock();
    st.put_model(job.slot, &mut old);
    st.note_place(job.kind, job.slot);
    release(&mut st, back, job, true);
}
