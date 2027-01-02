// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Works out where every AI model should run, from the measured times and the user's order of devices.
//! It names the next move, its reason and the checks it needs. The host makes the move, and only a move
//! that was really made counts. As a dry run, every wish counts as a move and nothing moves.

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

use br_contracts::model_pick::{KIND_EMBEDDER, KIND_NER, KIND_NSFW, KIND_OCR, KIND_WHISPER};
use br_contracts::run_times::RUNS_SEARCH_TEXT;
use br_contracts::usage::ProcMem;
use br_contracts::{
    CheckRequest, DeviceClass, DeviceId, MeasuredModel, ModelMeasurements, ModelPlacement, PlacementPlan, PlanState,
    PlannedCheck, PlannedMove, PlannedPlace, PlannedShare, Shortage,
};

use crate::worker::run_figures::Figure;

const LOOK_BACK: f64 = 300.0;
const FIRST_LOOK_BACK: f64 = 60.0;
const MIN_RUNS: f64 = 20.0;
const FIRST_RUNS: f64 = 3.0;
const REAL_RUNS: u64 = 20;
const AIM: f64 = 0.9;
const GAIN: f64 = 0.8;
const ROOM: f64 = 0.7;
const REST: Duration = Duration::from_secs(10 * 60);
const RETURN_AFTER: Duration = Duration::from_secs(30 * 60);
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
const MOVES_A_DAY: usize = 6;
const KEPT_MOVES: usize = 50;
const SLOWEST_TEXT_MS: u32 = 15_000;
const CLEAR_LOAD: f64 = 5.0;
const NOT_COMPARED: f64 = 2.0;
const SAFE_SHARE: f64 = 0.7;

#[derive(Debug, Clone, PartialEq)]
pub struct PlanDevice {
    pub id: DeviceId,
    pub cap: f64,
    pub taken: bool,
    pub card_room_mb: Option<f64>,
}

#[derive(Debug, Clone, Default)]
pub struct Facts {
    pub devices: Vec<PlanDevice>,
    pub fixed: Vec<String>,
    pub barred: Vec<(String, DeviceId)>,
    pub first: Vec<String>,
    pub memory_limit_mb: f64,
    pub rows: Vec<Figure>,
    pub unix: i64,
    pub given_up: Vec<CheckRequest>,
}

#[derive(Debug, Clone, Copy)]
struct Spot {
    ratio: f64,
    busy: f64,
    processor: f64,
    memory_mb: f64,
    card_mb: f64,
}

struct Part {
    model: String,
    on: ModelPlacement,
    at: usize,
    work: f64,
    lane: usize,
    runs: f64,
    spots: Vec<Option<Spot>>,
}

struct Setting<'a> {
    facts: &'a Facts,
    devices: Vec<PlanDevice>,
    parts: Vec<Part>,
    text: f64,
    text_at: Option<usize>,
    base_processor: f64,
    memory_mb: f64,
}

#[derive(Debug, Clone)]
struct Shares {
    devices: Vec<f64>,
    lanes: [f64; 3],
    memory: f64,
}

impl Shares {
    fn time(&self) -> f64 {
        self.devices.iter().chain(&self.lanes).copied().fold(0.0, f64::max)
    }

    fn worst(&self) -> f64 {
        self.time().max(self.memory)
    }

    fn short_of(&self) -> Shortage {
        let device = self.devices.iter().copied().fold(0.0, f64::max);
        if self.memory > 1.0 {
            Shortage::Memory
        } else if self.lanes[2] >= device && self.lanes[2] >= self.lanes[0].max(self.lanes[1]) {
            Shortage::Speech
        } else {
            Shortage::Speed
        }
    }
}

#[derive(Debug, Clone)]
struct Grown {
    model: String,
    from: DeviceId,
    to: DeviceId,
    mb: f64,
}

type Order = (i32, usize, usize, f64);

const LANES: [&str; 3] = ["text recognition", "search and filter", "speech"];

fn lane_of(model: &str) -> usize {
    match model {
        KIND_OCR | KIND_NER => 0,
        KIND_WHISPER => 2,
        _ => 1,
    }
}

fn percent(v: f64) -> u32 {
    (v * 100.0).round().clamp(0.0, 9_999.0) as u32
}

pub fn is_graphics(d: &DeviceId) -> bool {
    matches!(d.class(), Some(DeviceClass::Igpu | DeviceClass::Gpu))
}

// PRIVACY: the same rule as in the worker (nsfw_precision::order), also for old rows of the figures file.
pub fn is_allowed(r: &Figure) -> bool {
    let only = br_contracts::nsfw::NPU_PRECISION;
    r.setup.model != KIND_NSFW || r.setup.device != DeviceId::npu() || r.setup.precision.as_deref().is_none_or(|p| p == only)
}

fn is_good(r: &Figure, unix: i64) -> bool {
    let trusted = r.tested.is_some() || r.setup.device == DeviceId::cpu();
    let slow = r.setup.model == KIND_OCR && r.slow_ms > SLOWEST_TEXT_MS;
    is_allowed(r) && !r.is_blocked(unix) && trusted && !slow && (r.checked.is_some() || r.real_runs() >= REAL_RUNS)
}

impl Facts {
    fn rows_of<'a, 'b>(&'a self, model: &'b str, device: &'b DeviceId) -> impl Iterator<Item = &'a Figure> + use<'a, 'b> {
        self.rows
            .iter()
            .filter(move |r| r.setup.model == model && r.setup.device.same_device(device))
    }

    fn is_barred(&self, model: &str, device: &DeviceId) -> bool {
        self.barred.iter().any(|(m, d)| m == model && d.same_device(device))
    }

    fn good(&self, model: &str, device: &DeviceId) -> Option<&Figure> {
        self.rows_of(model, device)
            .filter(|r| is_good(r, self.unix) && !self.is_barred(model, device))
            .max_by_key(|r| (r.checked.is_some(), r.last_good))
    }

    pub fn place(&self, model: &str, device: &DeviceId) -> Option<ModelPlacement> {
        self.good(model, device).map(|r| ModelPlacement {
            device: device.clone(),
            precision: r.setup.precision.clone(),
            runtime: Some(r.setup.runtime.clone()),
        })
    }

    fn least_memory_mb(&self, model: &str) -> f64 {
        let known = self.rows.iter().filter(|r| r.setup.model == model).filter_map(|r| r.checked);
        known.map(|c| f64::from(c.costs.memory_mb)).reduce(f64::min).unwrap_or(0.0) * SAFE_SHARE
    }

    fn is_known(&self, model: &str, device: &DeviceId) -> bool {
        self.is_barred(model, device) || self.good(model, device).is_some() || self.rows_of(model, device).any(|r| is_allowed(r) && r.is_blocked(self.unix))
    }
}

impl<'a> Setting<'a> {
    fn new(facts: &'a Facts, view: &ModelMeasurements, grown: &[Grown]) -> Self {
        let mut devices = facts.devices.clone();
        for m in &view.models {
            if !devices.iter().any(|d| d.id.same_device(&m.setup.device)) {
                devices.push(PlanDevice { id: m.setup.device.clone(), cap: 1.0, taken: true, card_room_mb: None });
            }
        }
        let at = |id: &DeviceId| devices.iter().position(|d| d.id.same_device(id)).unwrap_or(0);
        let work = |m: &MeasuredModel| m.wanted_per_minute * m.average_ms / 60_000.0;
        let done = |m: &MeasuredModel| m.done_per_minute * m.average_ms / 60_000.0;
        let text = view.models.iter().find(|m| m.setup.model == RUNS_SEARCH_TEXT);
        let mut own_models = 0.0;
        let mut parts = Vec::new();
        for m in view.models.iter().filter(|m| m.setup.model != RUNS_SEARCH_TEXT) {
            let here = at(&m.setup.device);
            let load = view.devices.iter().find(|d| d.device.same_device(&m.setup.device));
            let live = load
                .filter(|l| l.models_percent >= CLEAR_LOAD && m.setup.device != DeviceId::cpu())
                .and_then(|l| Some((l.own_percent? / l.models_percent).min(1.0)));
            let row = facts
                .rows_of(&m.setup.model, &m.setup.device)
                .find(|r| r.setup == m.setup)
                .or_else(|| facts.good(&m.setup.model, &m.setup.device));
            let mut now = spot_of(row, &m.setup.device, 1.0);
            now.busy = live.unwrap_or(now.busy);
            if row.is_none_or(|r| r.checked.is_none()) {
                let on_processor = m.setup.device == DeviceId::cpu();
                now.memory_mb = if on_processor { 0.0 } else { facts.least_memory_mb(&m.setup.model) };
            }
            own_models += done(m) * now.processor;
            let mut spots: Vec<Option<Spot>> = devices
                .iter()
                .map(|d| {
                    let r = facts.good(&m.setup.model, &d.id).filter(|_| !d.taken)?;
                    Some(spot_of(Some(r), &d.id, ratio(m, row, r)?))
                })
                .collect();
            if facts.fixed.contains(&m.setup.model) {
                spots.fill(None);
            }
            spots[here] = Some(now);
            for g in grown.iter().filter(|g| g.model == m.setup.model) {
                let before = spots[at(&g.from)].filter(|_| devices.iter().any(|d| d.id.same_device(&g.from))).map_or(0.0, |s| s.memory_mb);
                if let Some(s) = spots[at(&g.to)].as_mut().filter(|_| devices.iter().any(|d| d.id.same_device(&g.to))) {
                    s.memory_mb = s.memory_mb.max(before + g.mb);
                }
            }
            parts.push(Part {
                model: m.setup.model.clone(),
                on: ModelPlacement {
                    device: m.setup.device.clone(),
                    precision: m.setup.precision.clone(),
                    runtime: Some(m.setup.runtime.clone()),
                },
                at: here,
                work: work(m),
                lane: lane_of(&m.setup.model),
                runs: m.done_per_minute,
                spots,
            });
        }
        let own = view.devices.iter().find(|d| d.device == DeviceId::cpu()).and_then(|d| d.own_percent);
        Self {
            facts,
            text: text.map_or(0.0, work),
            text_at: text.map(|t| at(&t.setup.device)),
            base_processor: (own.unwrap_or(0.0) / 100.0 - own_models).max(0.0),
            memory_mb: view.worker_memory.map_or(0.0, |m| m.ram_mb() as f64),
            devices,
            parts,
        }
    }

    fn now(&self) -> Vec<usize> {
        self.parts.iter().map(|p| p.at).collect()
    }

    fn shares(&self, places: &[usize]) -> Option<Shares> {
        let n = self.devices.len();
        let (mut wall, mut used, mut card) = (vec![0.0; n], vec![0.0; n], vec![0.0; n]);
        let mut lanes = [0.0; 3];
        let (mut processor, mut memory) = (self.base_processor, self.memory_mb);
        for (p, &d) in self.parts.iter().zip(places) {
            let (s, before) = (p.spots[d]?, p.spots[p.at]?);
            let mut work = p.work * s.ratio;
            if p.model == KIND_EMBEDDER {
                match self.text_at {
                    Some(t) if t != p.at => {
                        wall[t] += self.text;
                        lanes[p.lane] += self.text;
                    }
                    _ => work += self.text * s.ratio,
                }
            }
            wall[d] += work;
            used[d] += work * s.busy;
            lanes[p.lane] += work;
            processor += work * s.processor;
            if d != p.at {
                memory += s.memory_mb - before.memory_mb;
                card[d] += s.card_mb;
            }
        }
        let mut devices = Vec::with_capacity(n);
        for (i, d) in self.devices.iter().enumerate() {
            if card[i] > 0.0 && d.card_room_mb.is_some_and(|room| card[i] > room) {
                return None;
            }
            let use_now = if d.id == DeviceId::cpu() { processor } else { used[i] };
            devices.push((use_now / d.cap.max(0.01)).max(wall[i]));
        }
        Some(Shares { devices, lanes, memory: memory.max(0.0) / self.facts.memory_limit_mb.max(1.0) })
    }

    fn rank(&self, places: &[usize]) -> usize {
        places.iter().sum()
    }

    fn best(&self, now: &Shares, limit: f64, over: f64) -> Option<(Vec<usize>, Shares)> {
        let only_memory = now.time() <= over && now.memory > over;
        let choices: Vec<Vec<usize>> = self
            .parts
            .iter()
            .map(|p| {
                let from_npu = self.devices[p.at].id == DeviceId::npu();
                (0..self.devices.len())
                    .filter(|&d| p.spots[d].is_some())
                    .filter(|&d| !(only_memory && from_npu && is_graphics(&self.devices[d].id)))
                    .collect()
            })
            .collect();
        let at = self.now();
        let key = |places: &[usize], s: &Shares| {
            let moved = places.iter().zip(&at).filter(|(a, b)| a != b).count();
            if s.worst() <= limit {
                (0, self.rank(places), moved, s.worst())
            } else {
                (if s.memory <= 1.0 { 1 } else { 2 }, 0, 0, s.worst())
            }
        };
        let mut best: Option<(Order, Vec<usize>, Shares)> = None;
        let mut idx = vec![0usize; choices.len()];
        loop {
            let places: Vec<usize> = idx.iter().zip(&choices).map(|(&i, c)| c[i]).collect();
            if let Some(s) = self.shares(&places).filter(|s| s.memory <= now.memory.max(1.0)) {
                let k = key(&places, &s);
                if best.as_ref().is_none_or(|b| k < b.0) {
                    best = Some((k, places, s));
                }
            }
            let Some(i) = (0..idx.len()).find(|&i| idx[i] + 1 < choices[i].len()) else {
                break;
            };
            idx[i] += 1;
            idx[..i].fill(0);
        }
        best.map(|b| (b.1, b.2))
    }

    fn is_first(&self, part: usize) -> bool {
        self.facts.first.contains(&self.parts[part].model)
    }

    fn first_step(&self, to: &[usize], present: &Shares, at_most: f64) -> Option<(usize, Shares)> {
        if present.memory > 1.0 {
            let less = |s: &Shares| s.memory < present.memory;
            return self.step_of(to, |_| true, less, |s| s.memory);
        }
        let fits = |most: f64| move |s: &Shares| s.worst() <= most && s.memory <= 1.0;
        self.step_of(to, |i| self.is_first(i), fits(at_most.max(present.worst())), Shares::worst)
            .or_else(|| self.step_of(to, |_| true, fits(at_most), Shares::worst))
    }

    fn step_of(
        &self,
        to: &[usize],
        which: impl Fn(usize) -> bool,
        fits: impl Fn(&Shares) -> bool,
        cost: impl Fn(&Shares) -> f64,
    ) -> Option<(usize, Shares)> {
        let at = self.now();
        (0..at.len())
            .filter(|&i| at[i] != to[i] && which(i))
            .filter_map(|i| {
                let mut one = at.clone();
                one[i] = to[i];
                Some((i, self.shares(&one)?))
            })
            .filter(|(_, s)| fits(s))
            .min_by(|a, b| cost(&a.1).total_cmp(&cost(&b.1)))
    }

    fn why_short(&self, s: &Shares) -> String {
        if s.memory > 1.0 || s.memory >= s.time() {
            return format!("too much memory: {} % of the limit", percent(s.memory));
        }
        let device = (0..s.devices.len()).max_by(|&a, &b| s.devices[a].total_cmp(&s.devices[b]));
        let lane = (0..3).max_by(|&a, &b| s.lanes[a].total_cmp(&s.lanes[b])).unwrap_or(0);
        match device {
            Some(d) if s.devices[d] >= s.lanes[lane] => {
                format!("too slow: {} needs {} % of what it may use", self.devices[d].id, percent(s.devices[d]))
            }
            _ => format!("too slow: {} needs {} % of the time", LANES[lane], percent(s.lanes[lane])),
        }
    }

    fn on_short_part(&self, s: &Shares, p: &Part, over: f64) -> bool {
        s.memory > over || s.devices[p.at] > over || s.lanes[p.lane] > over
    }

    fn wanted_checks(&self, short: Option<&Shares>, over: f64) -> Vec<CheckRequest> {
        let mut parts: Vec<&Part> = self.parts.iter().filter(|p| !self.facts.fixed.contains(&p.model)).collect();
        parts.sort_by(|a, b| b.work.total_cmp(&a.work));
        let mut out: Vec<CheckRequest> = Vec::new();
        let mut want = |model: &str, on: ModelPlacement| {
            let req = CheckRequest { model: model.to_string(), on };
            if !out.contains(&req) && !self.facts.given_up.contains(&req) {
                out.push(req);
            }
        };
        let only_memory = short.is_some_and(|s| s.time() <= over);
        for (d, device) in self.facts.devices.iter().enumerate() {
            for p in &parts {
                if only_memory && is_graphics(&device.id) && self.devices[p.at].id == DeviceId::npu() {
                    continue;
                }
                let useful = short.map_or(d < p.at, |s| d != p.at && self.on_short_part(s, p, over));
                let good = self.facts.good(&p.model, &device.id).is_some();
                if !useful || (!good && self.facts.is_known(&p.model, &device.id)) {
                    continue;
                }
                let same = |r: &Figure| r.setup.precision == p.on.precision && r.was_checked(self.facts.unix);
                if !self.facts.rows_of(&p.model, &p.on.device).any(same) {
                    want(&p.model, p.on.clone());
                }
                if !good {
                    want(&p.model, ModelPlacement { device: device.id.clone(), precision: None, runtime: None });
                }
            }
        }
        out
    }
}

fn spot_of(row: Option<&Figure>, device: &DeviceId, ratio: f64) -> Spot {
    let on_processor = *device == DeviceId::cpu();
    let costs = row.and_then(|r| r.checked).map(|c| c.costs);
    let part = |v: u32| f64::from(v) / 100.0;
    Spot {
        ratio,
        busy: costs.map_or(1.0, |c| part(c.device_percent)),
        processor: costs.map_or(if on_processor { 0.5 } else { 0.05 }, |c| part(c.processor_percent)),
        memory_mb: costs.map_or(0.0, |c| f64::from(c.memory_mb)),
        card_mb: costs.map_or(0.0, |c| f64::from(c.card_mb)),
    }
}

fn ratio(m: &MeasuredModel, here: Option<&Figure>, there: &Figure) -> Option<f64> {
    let real = |r: &Figure| (r.real_runs() >= REAL_RUNS && r.median_ms > 0).then(|| f64::from(r.median_ms));
    let test = |r: &Figure| r.checked.map(|c| f64::from(c.median_ms.max(1)));
    if let (Some(a), Some(b)) = (here.and_then(real), real(there)) {
        return Some(b / a);
    }
    if let (Some(a), Some(b)) = (here.and_then(test), test(there)) {
        return Some(b / a);
    }
    let safety = match m.setup.model.as_str() {
        KIND_NER | KIND_WHISPER => return None,
        KIND_OCR => NOT_COMPARED,
        _ => 1.0,
    };
    let alone = real(there).or_else(|| test(there).map(|ms| ms * safety));
    alone.filter(|_| m.average_ms > 0.0).map(|b| b / m.average_ms)
}

#[derive(Default)]
pub struct Planner {
    live: bool,
    next: Option<PlannedMove>,
    first: Vec<String>,
    short_of: Option<Shortage>,
    worked: bool,
    seen: VecDeque<ModelMeasurements>,
    on_battery: bool,
    room_since: Option<Instant>,
    moved: VecDeque<Made>,
    wish: Option<PlannedMove>,
    ram_mb: f64,
    asked: Option<(PlannedMove, f64)>,
    grows: Option<(PlannedMove, f64)>,
    grown: Vec<Grown>,
    checks: Vec<CheckRequest>,
    plan: PlacementPlan,
}

struct Made {
    at: Instant,
    step: PlannedMove,
    first: bool,
}

struct Decision {
    state: PlanState,
    detail: String,
    wish: Option<PlannedMove>,
}

impl Planner {
    pub fn live() -> Self {
        Self { live: true, ..Self::default() }
    }

    pub fn take_wish(&mut self) -> Option<PlannedMove> {
        let wish = self.next.take()?;
        self.asked = Some((wish.clone(), self.ram_mb));
        Some(wish)
    }

    pub fn note_moved(&mut self, now: Instant, m: PlannedMove) {
        self.grows = self.asked.take().filter(|(w, mb)| w.is_same(&m) && *mb > 0.0);
        self.wish = Some(m.clone());
        self.keep_move(now, m);
        self.plan.moves = self.moved.iter().map(|m| m.step.clone()).collect();
        self.start_again();
    }

    fn keep_move(&mut self, at: Instant, step: PlannedMove) {
        let first = self.first.contains(&step.model);
        self.first.retain(|m| *m != step.model);
        self.moved.push_back(Made { at, step, first });
        if self.moved.len() > KEPT_MOVES {
            self.moved.pop_front();
        }
    }

    pub fn note_moving(&mut self, detail: String) {
        self.plan.state = PlanState::Moving;
        self.plan.detail = detail;
    }

    pub fn plan(&self) -> PlacementPlan {
        self.plan.clone()
    }

    pub fn short_of(&self) -> Option<Shortage> {
        self.short_of
    }

    pub fn has_worked(&self) -> bool {
        self.worked
    }

    pub fn set_notice(&mut self, notice: Option<Shortage>) {
        self.plan.notice = notice;
    }

    pub fn checks(&self) -> &[CheckRequest] {
        &self.checks
    }

    pub fn start_again(&mut self) {
        self.seen.clear();
        self.checks.clear();
        self.room_since = None;
    }

    pub fn note(&mut self, view: &ModelMeasurements, on_battery: bool) {
        let places = |v: &ModelMeasurements| -> BTreeMap<String, DeviceId> {
            v.models.iter().map(|m| (m.setup.model.clone(), m.setup.device.clone())).collect()
        };
        let moved = self.seen.back().is_some_and(|old| {
            let now = places(view);
            places(old).iter().any(|(model, d)| now.get(model).is_some_and(|n| n != d))
        });
        if moved || on_battery != self.on_battery {
            self.start_again();
        }
        self.on_battery = on_battery;
        self.seen.push_back(view.clone());
        while self.covered() - self.seen[0].window_seconds >= LOOK_BACK {
            self.seen.pop_front();
        }
        self.ram_mb = self.steady_memory().map_or(0.0, |m| m.ram_mb() as f64);
    }

    fn steady_memory(&self) -> Option<ProcMem> {
        let mut all: Vec<ProcMem> = self.seen.iter().filter_map(|v| v.worker_memory).collect();
        all.sort_by_key(ProcMem::ram_mb);
        all.get(all.len().saturating_sub(1) / 2).copied()
    }

    fn covered(&self) -> f64 {
        self.seen.iter().map(|v| v.window_seconds).sum()
    }

    fn average(&self) -> Option<ModelMeasurements> {
        let mut out = self.seen.back()?.clone();
        out.worker_memory = self.steady_memory();
        let secs = self.covered().max(1.0);
        for m in &mut out.models {
            let (mut done, mut wanted, mut ms) = (0.0, 0.0, 0.0);
            for v in &self.seen {
                for o in v.models.iter().filter(|o| o.setup.model == m.setup.model) {
                    done += o.done_per_minute * v.window_seconds;
                    wanted += o.wanted_per_minute * v.window_seconds;
                    ms += o.done_per_minute * v.window_seconds * o.average_ms;
                }
            }
            if done > 0.0 {
                m.average_ms = ms / done;
            }
            m.done_per_minute = done / secs;
            m.wanted_per_minute = wanted / secs;
        }
        for d in &mut out.devices {
            let mean = |f: &dyn Fn(&br_contracts::MeasuredDevice) -> Option<f64>| {
                let (mut sum, mut over) = (0.0, 0.0);
                for v in &self.seen {
                    if let Some(x) = v.devices.iter().find(|o| o.device == d.device).and_then(f) {
                        sum += x * v.window_seconds;
                        over += v.window_seconds;
                    }
                }
                (over > 0.0).then_some(sum / over)
            };
            let own = mean(&|o| o.own_percent);
            let models = mean(&|o| Some(o.models_percent)).unwrap_or(0.0);
            (d.own_percent, d.models_percent) = (own, models);
        }
        Some(out)
    }

    pub fn decide(&mut self, facts: &Facts, now: Instant) -> Option<String> {
        let mut plan = PlacementPlan {
            dry_run: !self.live,
            order: facts.devices.iter().map(|d| d.id.clone()).collect(),
            memory_limit_mb: facts.memory_limit_mb as u32,
            ..PlacementPlan::default()
        };
        self.checks.clear();
        self.first.clone_from(&facts.first);
        (self.short_of, self.worked) = (None, false);
        let covered = self.covered();
        if covered >= FIRST_LOOK_BACK - 1.0 && self.ram_mb > 0.0 {
            self.keep_growth();
        }
        let needed = if facts.first.is_empty() { LOOK_BACK } else { FIRST_LOOK_BACK };
        let d = match self.average() {
            Some(view) if covered >= needed - 1.0 => self.judge(&Setting::new(facts, &view, &self.grown), &mut plan, now),
            _ => Decision {
                state: PlanState::Measuring,
                detail: format!("{covered:.0} of {needed:.0} s measured"),
                wish: None,
            },
        };
        let is_new = d.wish.as_ref().is_some_and(|w| !self.wish.as_ref().is_some_and(|o| o.is_same(w)));
        if self.live {
            if d.state == PlanState::Fits {
                self.wish = None;
            }
        } else if is_new || d.wish.is_none() {
            self.wish.clone_from(&d.wish);
        }
        if self.live {
            self.next = d.wish;
        } else if let Some(w) = d.wish.filter(|_| is_new) {
            self.keep_move(now, w);
        }
        let changed = is_new || d.state != self.plan.state;
        plan.state = d.state;
        plan.checks = self
            .checks
            .iter()
            .map(|c| PlannedCheck { model: c.model.clone(), device: c.on.device.clone() })
            .collect();
        plan.moves = self.moved.iter().map(|m| m.step.clone()).collect();
        plan.detail = d.detail;
        plan.notice = self.plan.notice;
        self.plan = plan;
        changed.then(|| self.line())
    }

    fn keep_growth(&mut self) {
        let Some((step, before)) = self.grows.take() else {
            return;
        };
        self.grown.retain(|g| g.model != step.model || !g.to.same_device(&step.to));
        self.grown.push(Grown { model: step.model, from: step.from, to: step.to, mb: self.ram_mb - before });
    }

    fn line(&self) -> String {
        let p = &self.plan;
        let run = if p.dry_run { ", dry run" } else { "" };
        let places: Vec<String> =
            p.places.iter().map(|x| format!("{} {} (now {})", x.model, x.best, x.now)).collect();
        let shares: Vec<String> =
            p.shares.iter().filter(|s| s.now_percent + s.best_percent > 0).map(|s| format!("{} {} % (now {} %)", s.of, s.best_percent, s.now_percent)).collect();
        let checks: Vec<String> = p.checks.iter().map(|c| format!("{} on {}", c.model, c.device)).collect();
        let part = |name: &str, list: Vec<String>| {
            if list.is_empty() { String::new() } else { format!("; {name}: {}", list.join(", ")) }
        };
        format!(
            "placement{run}: {:?}: {}{}{}{}",
            p.state,
            p.detail,
            part("best", places),
            part("use", shares),
            part("to check", checks)
        )
    }

    fn own_moves(&self, now: Instant) -> impl Iterator<Item = &Made> {
        self.moved.iter().filter(move |m| m.step.now_percent > 0 && now.saturating_duration_since(m.at) < DAY)
    }

    fn times_left(&self, model: &str, device: &DeviceId, now: Instant) -> u32 {
        let of = |m: &PlannedMove| m.model == model && m.from.same_device(device);
        self.own_moves(now).filter(|m| of(&m.step)).count() as u32
    }

    fn may_wish(&self, wish: &PlannedMove, now: Instant, too_much_memory: bool) -> Result<(), String> {
        if !self.live && self.wish.as_ref().is_some_and(|w| w.is_same(wish)) {
            return Ok(());
        }
        if too_much_memory || self.first.contains(&wish.model) {
            return Ok(());
        }
        let since = |m: &Made| now.saturating_duration_since(m.at);
        if self.moved.back().is_some_and(|m| since(m) < REST) {
            return Err("less than 10 minutes since the last move".to_string());
        }
        if self.own_moves(now).filter(|m| !m.first).count() >= MOVES_A_DAY {
            return Err(format!("{MOVES_A_DAY} moves in 24 hours already"));
        }
        Ok(())
    }

    fn judge(&mut self, s: &Setting, plan: &mut PlacementPlan, now: Instant) -> Decision {
        let at = s.now();
        let only = |state, detail: String| Decision { state, detail, wish: None };
        let Some(present) = s.shares(&at).filter(|_| !at.is_empty()) else {
            return only(PlanState::Measuring, "no model has run yet".to_string());
        };
        let show = |plan: &mut PlacementPlan, best: &[usize], after: &Shares| {
            plan.places = s
                .parts
                .iter()
                .zip(best)
                .map(|(p, &b)| PlannedPlace {
                    model: p.model.clone(),
                    now: s.devices[p.at].id.clone(),
                    best: s.devices[b].id.clone(),
                })
                .collect();
            let share = |of: String, a: f64, b: f64| PlannedShare { of, now_percent: percent(a), best_percent: percent(b) };
            let devices = s.devices.iter().zip(present.devices.iter().zip(&after.devices));
            plan.shares = devices.map(|(d, (a, b))| share(d.id.to_string(), *a, *b)).collect();
            let lanes = LANES.iter().zip(present.lanes.iter().zip(&after.lanes));
            plan.shares.extend(lanes.map(|(l, (a, b))| share((*l).to_string(), *a, *b)));
            plan.shares.push(share("memory".to_string(), present.memory, after.memory));
        };
        show(plan, &at, &present);
        let minutes = self.covered() / 60.0;
        let still_short = self.wish.as_ref().is_some_and(|w| w.now_percent > 100) && present.worst() > AIM;
        let over = if still_short { AIM } else { 1.0 };
        let short = present.worst() > over;
        let runs: f64 = s.parts.iter().filter(|p| s.on_short_part(&present, p, over)).map(|p| p.runs * minutes).sum();
        self.worked = s.parts.iter().map(|p| p.runs * minutes).sum::<f64>() >= MIN_RUNS;
        let needed = if (0..s.parts.len()).any(|i| s.is_first(i)) { FIRST_RUNS } else { MIN_RUNS };
        if short && present.memory <= over && runs < needed {
            self.room_since = None;
            let why = s.why_short(&present);
            return only(PlanState::Measuring, format!("{why}, but only {runs:.0} of {needed:.0} runs"));
        }
        let (limit, step_limit) = if short { (AIM, present.worst()) } else { (ROOM, ROOM) };
        let found = s.best(&present, limit, over).filter(|(places, after)| {
            if short {
                (present.memory > 1.0 && after.memory <= 1.0) || after.worst() <= AIM || after.worst() <= 1.0 || after.worst() <= present.worst() * GAIN
            } else {
                after.worst() <= ROOM && s.rank(places) < s.rank(&at)
            }
        });
        let fits_after = found.as_ref().is_some_and(|f| f.1.worst() <= AIM);
        if !(short && fits_after) {
            self.checks = s.wanted_checks(short.then_some(&present), over);
        }
        let why = if short { s.why_short(&present) } else { format!("everything fits, {} %", percent(present.worst())) };
        let step = found.as_ref().filter(|f| f.0 != at).and_then(|f| s.first_step(&f.0, &present, step_limit));
        let (Some((places, after)), Some((i, after_step))) = (found, step) else {
            self.room_since = None;
            let checking = if self.checks.is_empty() { None } else { Some(PlanState::Checking) };
            return match (short, checking) {
                (_, Some(state)) => only(state, why),
                (true, None) => {
                    self.short_of = Some(present.short_of());
                    only(PlanState::NothingBetter, format!("{why}; no checked place is clearly better"))
                }
                (false, None) => only(PlanState::Fits, why),
            };
        };
        show(plan, &places, &after);
        let (from, to) = (&s.devices[at[i]].id, &s.devices[places[i]].id);
        let wish = PlannedMove {
            at: s.facts.unix,
            model: s.parts[i].model.clone(),
            from: from.clone(),
            to: to.clone(),
            reason: if short {
                why.clone()
            } else if places[i] > at[i] {
                format!("makes room on {from} for other models")
            } else {
                format!("{to} is higher in the order and has room")
            },
            now_percent: percent(present.worst()),
            after_percent: percent(after_step.worst()),
        };
        if short || s.is_first(i) {
            self.room_since = None;
        } else {
            let since = *self.room_since.get_or_insert(now);
            let wait = (RETURN_AFTER * 2u32.saturating_pow(self.times_left(&wish.model, to, now).min(6))).min(DAY);
            let have = now.saturating_duration_since(since);
            if have < wait {
                let (have, wait) = (have.as_secs() / 60, wait.as_secs() / 60);
                return only(PlanState::Waiting, format!("{}; room for {have} of {wait} minutes", wish.reason));
            }
        }
        if let Err(wait) = self.may_wish(&wish, now, present.memory > 1.0) {
            return only(PlanState::Waiting, format!("{}; {wait}", wish.reason));
        }
        let detail = format!(
            "{} {} from {} to {} ({}); the fullest part goes from {} % to {} %",
            if self.live { "to move:" } else { "would move" }, wish.model, wish.from, wish.to, wish.reason, wish.now_percent, wish.after_percent
        );
        Decision { state: if self.live { PlanState::Moving } else { PlanState::WouldMove }, detail, wish: Some(wish) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::run_figures::{Block, Checked};
    use br_contracts::{CheckCosts, MeasuredDevice, ModelSetup};

    fn igpu() -> DeviceId {
        DeviceId::card(true, r"PCI\VEN_8086&DEV_1\A")
    }

    fn card() -> DeviceId {
        DeviceId::card(false, r"PCI\VEN_10DE&DEV_1\A")
    }

    fn setup(model: &str, device: DeviceId) -> ModelSetup {
        ModelSetup {
            model: model.into(),
            variant: None,
            model_hash: "aa".into(),
            device,
            precision: Some("fp16".into()),
            runtime: "x".into(),
            runtime_version: "1".into(),
            driver: "1".into(),
        }
    }

    fn row(model: &str, device: DeviceId, ms: u32, memory_mb: u32) -> Figure {
        let on_processor = device == DeviceId::cpu();
        let costs = CheckCosts {
            device_percent: 100,
            processor_percent: if on_processor { 50 } else { 0 },
            memory_mb,
            card_mb: 0,
        };
        let mut f = Figure::new(setup(model, device));
        f.tested = Some(1);
        f.checked = Some(Checked { median_ms: ms, costs });
        f
    }

    fn model(name: &str, device: DeviceId, ms: f64, per_minute: f64) -> MeasuredModel {
        MeasuredModel {
            setup: setup(name, device),
            runs: 100,
            median_ms: ms,
            slow_ms: ms,
            average_ms: ms,
            ms_per_audio_second: None,
            other_program_factor: None,
            done_per_minute: per_minute,
            wanted_per_minute: per_minute,
            failures: 0,
        }
    }

    fn view(models: Vec<MeasuredModel>, private_mb: i64) -> ModelMeasurements {
        let device = models[0].setup.device.clone();
        let percent = models.iter().map(|m| m.done_per_minute * m.average_ms / 600.0).sum::<f64>();
        ModelMeasurements {
            on: true,
            window_seconds: 300.0,
            devices: vec![MeasuredDevice {
                device,
                models_percent: percent,
                wanted_percent: percent,
                own_percent: Some(percent),
                others_percent: Some(0.0),
            }],
            models,
            worker_memory: Some(ProcMem { private_mb, ..ProcMem::default() }),
            ..ModelMeasurements::default()
        }
    }

    fn facts(devices: &[(DeviceId, f64)], rows: Vec<Figure>, memory_limit_mb: f64) -> Facts {
        let devices = devices
            .iter()
            .map(|(id, cap)| PlanDevice { id: id.clone(), cap: *cap, taken: false, card_room_mb: None })
            .collect();
        Facts { devices, memory_limit_mb, rows, unix: 100, ..Facts::default() }
    }

    fn wide() -> Vec<(DeviceId, f64)> {
        vec![(DeviceId::npu(), 1.0), (igpu(), 0.6), (card(), 0.6), (DeviceId::cpu(), 0.5)]
    }

    fn busy_npu(per_minute: f64) -> ModelMeasurements {
        let on = |m, ms, n| model(m, DeviceId::npu(), ms, n);
        view(vec![on(KIND_OCR, 2600.0, per_minute), on(KIND_EMBEDDER, 1500.0, 8.0)], 3400)
    }

    fn rows() -> Vec<Figure> {
        vec![
            row(KIND_OCR, DeviceId::npu(), 1300, 900),
            row(KIND_OCR, igpu(), 1300, 900),
            row(KIND_OCR, card(), 500, 300),
            row(KIND_EMBEDDER, DeviceId::npu(), 1500, 1900),
        ]
    }

    #[test]
    fn a_short_device_gives_one_move_to_the_first_place_in_the_order_that_is_enough() {
        let _why = br_testwhy::why!("verified behavior (hardware order, step E): with text recognition too slow for the NPU the move goes to the first device in the order that is quick enough on the same test pages, not to the next one, and the same wish is written once");
        let mut p = Planner::default();
        let now = Instant::now();
        p.note(&busy_npu(25.0), false);
        let line = p.decide(&facts(&wide(), rows(), 6000.0), now).expect("a line");
        let plan = p.plan();
        assert_eq!(plan.state, PlanState::WouldMove, "{line}");
        assert_eq!((plan.moves[0].model.as_str(), &plan.moves[0].to), (KIND_OCR, &card()));
        assert_eq!((plan.moves[0].now_percent, plan.moves[0].after_percent), (128, 69), "{line}");
        assert!(plan.moves[0].reason.starts_with("too slow: npu"), "{line}");
        assert!(plan.checks.is_empty());
        for minute in 1..60 {
            p.note(&busy_npu(25.0), false);
            assert_eq!(p.decide(&facts(&wide(), rows(), 6000.0), now + Duration::from_secs(minute * 60)), None);
        }
        assert_eq!(p.plan().moves.len(), 1);
    }

    #[test]
    fn unknown_devices_are_checked_in_the_order_and_only_when_needed() {
        let _why = br_testwhy::why!("verified behavior (hardware order, step E): a device without a check is never the target of a move; when the present place is too slow the devices are checked in the order of the user, after the present one for the comparison, and nothing is checked while everything fits at the top of the order");
        let mut p = Planner::default();
        let now = Instant::now();
        p.note(&busy_npu(25.0), false);
        p.decide(&facts(&wide(), Vec::new(), 6000.0), now);
        assert_eq!(p.plan().state, PlanState::Checking);
        let wanted: Vec<(String, DeviceId)> =
            p.checks().iter().take(3).map(|c| (c.model.clone(), c.on.device.clone())).collect();
        let ocr = |d: DeviceId| (KIND_OCR.to_string(), d);
        assert_eq!(wanted[..2], [ocr(DeviceId::npu()), ocr(igpu())]);

        let mut p = Planner::default();
        p.note(&busy_npu(5.0), false);
        p.decide(&facts(&wide(), Vec::new(), 6000.0), now);
        assert_eq!((p.plan().state, p.checks().len()), (PlanState::Fits, 0));
    }

    #[test]
    fn memory_alone_moves_nothing_from_the_npu_to_graphics() {
        let _why = br_testwhy::why!("verified behavior (hardware order, step E): the memory limit of a preset must not push models from the NPU to a graphics card; from integrated graphics a model does leave for the processor when memory is short");
        let mut p = Planner::default();
        let now = Instant::now();
        p.note(&busy_npu(5.0), false);
        p.decide(&facts(&wide(), rows(), 3000.0), now);
        assert!(p.plan().moves.is_empty(), "{:?}", p.plan());

        let small = [(igpu(), 0.6), (DeviceId::cpu(), 0.5)];
        let on = |m, ms, n| model(m, igpu(), ms, n);
        let seen = view(vec![on(KIND_OCR, 2850.0, 6.0), on(KIND_EMBEDDER, 2800.0, 2.0)], 3700);
        let known = vec![
            row(KIND_OCR, igpu(), 2850, 1500),
            row(KIND_OCR, DeviceId::cpu(), 3100, 300),
            row(KIND_EMBEDDER, igpu(), 2800, 1300),
            row(KIND_EMBEDDER, DeviceId::cpu(), 12_000, 1200),
        ];
        let mut p = Planner::default();
        p.note(&seen, false);
        p.decide(&facts(&small, known, 2800.0), now);
        let plan = p.plan();
        assert_eq!((plan.moves[0].model.as_str(), &plan.moves[0].to), (KIND_OCR, &DeviceId::cpu()), "{plan:?}");
        assert!(plan.moves[0].reason.starts_with("too much memory"), "{plan:?}");
    }

    #[test]
    fn without_a_comparison_a_test_page_time_is_not_taken_for_a_real_one() {
        let _why = br_testwhy::why!("2026-12-29 dry run: the present device was too busy for its check, and a real run took 0.8 s for names against 0.03 s on the test page; names stay where they are then, and text recognition is planned with twice the test page time");
        let on = |m, ms| model(m, DeviceId::npu(), ms, 10.0);
        let known = vec![row(KIND_OCR, DeviceId::cpu(), 1400, 100), row(KIND_NER, DeviceId::cpu(), 30, 100)];
        let mut p = Planner::default();
        p.note(&view(vec![on(KIND_OCR, 7800.0), on(KIND_NER, 800.0)], 1000), false);
        p.decide(&facts(&wide(), known, 6000.0), Instant::now());
        let plan = p.plan();
        assert_eq!((plan.moves.len(), plan.moves[0].model.as_str()), (1, KIND_OCR), "{plan:?}");
        assert_eq!(plan.moves[0].after_percent, 60, "{plan:?}");
        assert!(plan.places.iter().all(|x| x.model != KIND_NER || x.best == DeviceId::npu()), "{plan:?}");
    }

    #[test]
    fn it_does_not_go_back_and_forth() {
        let _why = br_testwhy::why!("verified behavior (hardware order, step E): a model goes back up the order only after 30 minutes with room, twice as long after it left that device once, and a load around the limit gives one wish and not one per look");
        let now = Instant::now();
        let at = |minute: u64| now + Duration::from_secs(minute * 60);
        let on_card = view(vec![model(KIND_OCR, card(), 1000.0, 5.0)], 1000);
        let f = facts(&wide(), rows(), 6000.0);
        let first_return = |p: &mut Planner| {
            (0..300).find(|&m| {
                p.note(&on_card, false);
                p.decide(&f, at(100 + m));
                p.plan().state == PlanState::WouldMove
            })
        };
        assert_eq!(first_return(&mut Planner::default()), Some(30));
        let mut left_once = Planner::default();
        left_once.note(&busy_npu(25.0), false);
        left_once.decide(&f, at(0));
        assert_eq!(first_return(&mut left_once), Some(60));

        let mut p = Planner::default();
        for m in 0..120 {
            p.note(&busy_npu(if m % 10 < 5 { 19.0 } else { 17.5 }), false);
            p.decide(&f, at(m));
        }
        assert_eq!(p.plan().moves.len(), 1, "{:?}", p.plan().moves);
    }

    #[test]
    fn a_move_for_another_program_does_not_lengthen_the_wait() {
        let _why = br_testwhy::why!("hand-check round 1 of 0.8.0, check 173: after a switch-off and a game the way back to the graphics took 120 minutes instead of 30, because moves that were not the planner's choice counted as failed tries; now only its own moves count");
        let now = Instant::now();
        let step = |now_percent| PlannedMove {
            at: 0,
            model: KIND_OCR.into(),
            from: igpu(),
            to: DeviceId::cpu(),
            reason: String::new(),
            now_percent,
            after_percent: 0,
        };
        let mut p = Planner::live();
        p.note_moved(now, step(0));
        p.note_moved(now, step(0));
        assert_eq!(p.times_left(KIND_OCR, &igpu(), now), 0);
        p.note_moved(now, step(130));
        assert_eq!(p.times_left(KIND_OCR, &igpu(), now), 1);
    }

    #[test]
    fn a_missing_check_of_the_own_device_is_asked_again() {
        let _why = br_testwhy::why!("hand-check round 1 of 0.8.0, check 172: the check of text recognition on the processor was interrupted and never asked again once the graphics were checked, so the model stayed on the processor; now it is asked for as long as it is missing");
        let f = facts(&wide(), vec![row(KIND_OCR, igpu(), 1300, 900)], 6000.0);
        let mut p = Planner::default();
        p.note(&view(vec![model(KIND_OCR, DeviceId::cpu(), 4000.0, 25.0)], 1000), false);
        p.decide(&f, Instant::now());
        let asked = |p: &Planner, d: &DeviceId| p.checks().iter().any(|c| c.model == KIND_OCR && c.on.device == *d);
        assert!(asked(&p, &DeviceId::cpu()), "{:?}", p.checks());
        assert!(!asked(&p, &igpu()), "{:?}", p.checks());

        let f = facts(&wide(), vec![row(KIND_OCR, igpu(), 1300, 900), row(KIND_OCR, DeviceId::cpu(), 4000, 900)], 6000.0);
        let mut p = Planner::default();
        p.note(&view(vec![model(KIND_OCR, DeviceId::cpu(), 4000.0, 25.0)], 1000), false);
        p.decide(&f, Instant::now());
        assert!(!asked(&p, &DeviceId::cpu()), "{:?}", p.checks());
    }

    #[test]
    fn blocked_taken_and_left_out_rows_are_no_target() {
        let _why = br_testwhy::why!("verified behavior (hardware order, step E): a blocked device, a device another program uses and an old row with a precision the worker does not offer are never proposed; the device is checked again instead");
        let now = Instant::now();
        let mut f = facts(&wide(), rows(), 6000.0);
        f.rows[2].blocked = Some(Block { reason: "x".into(), until: None });
        f.devices[1].taken = true;
        let mut p = Planner::default();
        p.note(&busy_npu(25.0), false);
        p.decide(&f, now);
        assert!(p.plan().moves.is_empty(), "{:?}", p.plan());

        let mut old = row(KIND_NSFW, DeviceId::npu(), 20, 100);
        old.setup.precision = Some("int8".into());
        let f = facts(&wide(), vec![old, row(KIND_NSFW, DeviceId::cpu(), 200, 100)], 6000.0);
        let mut p = Planner::default();
        for m in 0..90 {
            p.note(&view(vec![model(KIND_NSFW, DeviceId::cpu(), 200.0, 10.0)], 1000), false);
            p.decide(&f, now + Duration::from_secs(m * 60));
        }
        assert!(p.plan().moves.is_empty(), "{:?}", p.plan());
        assert_eq!((p.checks()[0].model.as_str(), &p.checks()[0].on.device), (KIND_NSFW, &DeviceId::npu()));
        assert_eq!(p.checks()[0].on.precision, None);
    }

    fn soak_view(ocr: DeviceId, ms: f64, per_minute: f64, private_mb: i64) -> ModelMeasurements {
        let mut v = view(vec![model(KIND_OCR, ocr, ms, per_minute), model(KIND_EMBEDDER, DeviceId::cpu(), 5000.0, 1.0)], private_mb);
        v.window_seconds = 300.0;
        v
    }

    #[test]
    fn no_move_goes_over_the_memory_limit_however_slow_a_model_is() {
        let _why = br_testwhy::why!("0.8.0 soak of round 1, fault 1: text recognition moved to the graphics with 96 % of the memory limit planned and took 138 %, because a processor copy without a check was taken to give back 70 % of what the graphics need; it counts as nothing now, and a move over the limit is never planned");
        let small = [(igpu(), 0.6), (DeviceId::cpu(), 0.5)];
        let rows = || vec![row(KIND_OCR, igpu(), 1300, 1518), row(KIND_EMBEDDER, DeviceId::cpu(), 5000, 1200)];
        let mut p = Planner::live();
        p.note(&soak_view(DeviceId::cpu(), 14_000.0, 12.0, 2054), false);
        p.decide(&facts(&small, rows(), 3038.0), Instant::now());
        assert_eq!(p.take_wish(), None, "{:?}", p.plan());
        p.decide(&facts(&small, rows(), 6000.0), Instant::now());
        assert_eq!(p.take_wish().map(|w| w.to), Some(igpu()), "with enough memory it moves: {:?}", p.plan());
    }

    #[test]
    fn a_model_that_took_too_much_memory_goes_back_and_stays() {
        let _why = br_testwhy::why!("0.8.0 soak of round 1, fault 1: the worker stayed over its memory limit for almost four hours, because the graphics were also too slow and only a faster place was accepted; the memory limit decides first now, without the wait between two moves, and the memory a move really took is remembered");
        let small = [(igpu(), 0.6), (DeviceId::cpu(), 0.5)];
        let rows = || vec![row(KIND_OCR, igpu(), 1300, 700), row(KIND_OCR, DeviceId::cpu(), 5900, 400), row(KIND_EMBEDDER, DeviceId::cpu(), 5000, 1200)];
        let limits = facts(&small, rows(), 3038.0);
        let mut p = Planner::live();
        let now = Instant::now();
        p.note(&soak_view(DeviceId::cpu(), 14_000.0, 12.0, 2054), false);
        p.decide(&limits, now);
        let there = p.take_wish().expect("a move to the graphics");
        assert_eq!(there.to, igpu());
        p.note_moved(now, there);

        p.note(&soak_view(igpu(), 40_000.0, 12.0, 4180), false);
        p.decide(&limits, now + Duration::from_secs(120));
        let back = p.take_wish().unwrap_or_else(|| panic!("a move back: {:?}", p.plan()));
        assert_eq!((back.model.as_str(), &back.to), (KIND_OCR, &DeviceId::cpu()));
        assert!(back.reason.starts_with("too much memory"), "{}", back.reason);
        p.note_moved(now + Duration::from_secs(150), back);

        for minute in 5..120 {
            p.note(&soak_view(DeviceId::cpu(), 14_000.0, 12.0, 2054), false);
            p.decide(&limits, now + Duration::from_secs(minute * 60));
            assert_eq!(p.take_wish(), None, "minute {minute}: {:?}", p.plan());
        }
    }

    #[test]
    fn a_short_memory_peak_moves_nothing_and_a_lasting_one_does() {
        let _why = br_testwhy::why!("second soak of 16323d87, 2026-12-30: one memory reading of 102 % during a peak of a few seconds sent the search model back to the processor three times while the steady use was 76 to 85 %; the planner now takes the middle reading of the last 5 minutes");
        let small = [(igpu(), 0.6), (DeviceId::cpu(), 0.5)];
        let known = vec![row(KIND_EMBEDDER, igpu(), 1500, 1300), row(KIND_EMBEDDER, DeviceId::cpu(), 3000, 600)];
        let moves = |readings: &[i64]| {
            let mut p = Planner::live();
            for mb in readings {
                let on = vec![model(KIND_EMBEDDER, igpu(), 1500.0, 6.0)];
                p.note(&ModelMeasurements { window_seconds: 30.0, ..view(on, *mb) }, false);
                p.decide(&facts(&small, known.clone(), 3038.0), Instant::now());
            }
            p.take_wish().map(|w| w.reason)
        };
        assert_eq!(moves(&[2250, 2250, 2400, 2300, 2250, 2210, 2280, 2240, 2250, 3100]), None);
        let lasting = moves(&[2250, 2250, 2250, 2250, 3300, 3300, 3300, 3300, 3300, 3300]);
        assert!(lasting.as_deref().is_some_and(|r| r.starts_with("too much memory")), "{lasting:?}");
    }

    #[test]
    fn a_full_memory_limit_is_named_also_while_a_model_is_slow() {
        let _why = br_testwhy::why!("0.8.0 Auto hardware, seen in a real run: the time over the memory limit started again whenever a model was slower than the memory was full, so the message never came; the memory is named first");
        let of = |memory, lane| Shares { devices: vec![0.5], lanes: [lane, 0.0, 0.0], memory }.short_of();
        assert_eq!(Shortage::Memory, of(3.1, 4.0));
        assert_eq!(Shortage::Memory, of(3.1, 0.2));
        assert_eq!(Shortage::Speed, of(0.9, 4.0));
    }

    #[test]
    fn a_check_that_was_given_up_is_not_asked_for_again_s26_g4() {
        let _why = br_testwhy::why!("sweep 26 G4: a check that never finished was asked for without end, so the plan stayed at 'Checking'; after the last try it is left out");
        let now = Instant::now();
        let checks = |given_up: Vec<CheckRequest>| {
            let mut p = Planner::default();
            p.note(&busy_npu(25.0), false);
            p.decide(&Facts { given_up, ..facts(&wide(), Vec::new(), 6000.0) }, now);
            p.checks().to_vec()
        };
        let first = checks(Vec::new());
        assert!(!first.is_empty());
        assert!(checks(first.clone()).iter().all(|c| !first.contains(c)));
    }
}
