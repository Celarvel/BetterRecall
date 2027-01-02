// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! What the AI models cost now, from real work only: run times per device, how much work arrives and
//! how full the devices are. Looks every 30 s, calculates less often when nothing changes, decides nothing.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use br_contracts::model_pick::{KIND_EMBEDDER, KIND_NER, KIND_NSFW, KIND_OCR, KIND_WHISPER};
use br_contracts::run_times::RUNS_SEARCH_TEXT;
use br_contracts::usage::ProcMem;
use br_contracts::{CheckResult, DeviceId, MeasuredDevice, MeasuredModel, ModelMeasurements, ModelPlacement, ModelRuns, ModelSetup, SelfTest};

use crate::worker::amd_gate::AmdRecord;
use crate::worker::run_figures::{Block, Checked, Doubtful, Figure, RunFigures};
use crate::worker::shortage::ShortTime;

pub const LOOK_EVERY: Duration = Duration::from_secs(30);
pub const SLEPT: Duration = Duration::from_secs(90);
const FULL_PERCENT: f64 = 90.0;
const CHANGED_POINTS: f64 = 10.0;
const FEW_WAITING: i64 = 10;

#[derive(Debug, Clone, Copy, Default)]
pub struct Load {
    pub own: f64,
    pub others: f64,
}

#[derive(Debug, Clone, Default)]
pub struct Look {
    pub worker_running: bool,
    pub other_program: bool,
    pub on_battery: bool,
    pub loads: BTreeMap<DeviceId, Load>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Work {
    pub screens_read: i64,
    pub screens_skipped: i64,
    pub screens_replaced: i64,
    pub screens_kept: i64,
    pub index_done: i64,
    pub index_waiting: i64,
    pub speech_waiting_ms: i64,
    pub speech_lost_ms: i64,
}

#[derive(Default)]
struct State {
    looked: Option<Instant>,
    since: Option<Instant>,
    quiet_since: Option<Instant>,
    before: Option<Work>,
    situation: (bool, bool),
    game: bool,
    sums: BTreeMap<DeviceId, (Load, u32)>,
    memory: Option<ProcMem>,
    models: BTreeMap<String, ModelSetup>,
    now: ModelMeasurements,
}

pub struct Measure {
    // LOCK: state before figures; neither is held while the counters or the store are read.
    state: Mutex<State>,
    figures: Mutex<RunFigures>,
}

fn interval(quiet: Duration) -> Duration {
    Duration::from_secs(match quiet.as_secs() / 60 {
        0..=9 => 30,
        10..=19 => 60,
        20..=29 => 120,
        _ => 300,
    })
}

fn scaled(runs: f64, wanted: f64, done: f64) -> f64 {
    if done <= 0.0 {
        wanted.max(runs)
    } else {
        runs * (wanted / done).max(0.0)
    }
}

impl Work {
    fn wanted_runs(&self, before: &Self, model: &str, runs: f64, audio_ms: u64) -> f64 {
        let by = |f: fn(&Self) -> i64| (f(self) - f(before)) as f64;
        match model {
            KIND_OCR | KIND_NER => {
                let read = by(|w| w.screens_read);
                let looked = read + by(|w| w.screens_skipped);
                let to_read = if looked > 0.0 { read / looked } else { 1.0 };
                scaled(runs, read + by(|w| w.screens_replaced) * to_read, read)
            }
            KIND_EMBEDDER | RUNS_SEARCH_TEXT | KIND_NSFW => {
                scaled(runs, by(|w| w.screens_kept), by(|w| w.index_done))
            }
            KIND_WHISPER if audio_ms > 0 => {
                let done = audio_ms as f64;
                scaled(runs, done + by(|w| w.speech_waiting_ms) + by(|w| w.speech_lost_ms), done)
            }
            _ => runs,
        }
    }
}

impl Measure {
    pub fn new(figures: RunFigures) -> Self {
        Self {
            state: Mutex::default(),
            figures: Mutex::new(figures),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn figures(&self) -> MutexGuard<'_, RunFigures> {
        self.figures.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn view(&self) -> ModelMeasurements {
        self.state().now.clone()
    }

    pub fn next_in(&self, now: Instant) -> Option<Duration> {
        let s = self.state();
        let quiet = s.quiet_since.map_or(Duration::ZERO, |at| now.saturating_duration_since(at));
        s.since.map(|at| interval(quiet).saturating_sub(now.saturating_duration_since(at)))
    }

    pub fn rows(&self) -> Vec<Figure> {
        self.figures().rows().to_vec()
    }

    pub fn in_use(&self, model: &str) -> Option<ModelSetup> {
        self.state().models.get(model).cloned()
    }

    pub fn runtime_version(&self, names: &[&str]) -> Option<String> {
        let s = self.state();
        let ours = s.models.values().find(|m| names.contains(&m.runtime.as_str()) && !m.runtime_version.is_empty());
        ours.map(|m| m.runtime_version.clone())
    }

    pub fn rows_of_this_version(&self) -> Vec<Figure> {
        let s = self.state();
        self.figures().rows().iter().filter(|r| r.is_of_version(&s.models)).cloned().collect()
    }

    pub fn block(&self, setup: &ModelSetup, block: Option<Block>, now: Instant) {
        self.figures().block(setup, block, now);
    }

    pub fn note_test(&self, t: &SelfTest, now: Instant) {
        match &t.wrong {
            None => self.figures().passed(&t.setup, t.at, None),
            Some(how) => {
                let reason = format!("wrong answer in the built-in test: {how}");
                self.figures().failed_in_use(t, Block { reason, until: None }, now);
            }
        }
    }

    pub fn note_check(&self, r: &CheckResult, peak_mb: u32, unix: i64, now: Instant) {
        let (Some(setup), Some(median)) = (&r.setup, r.totals.times.median()) else {
            return;
        };
        let checked = Checked { median_ms: median.round() as u32, costs: r.costs.unwrap_or_default() };
        let mut f = self.figures();
        f.checked(setup, unix, peak_mb, checked);
        f.write_if_due(now, true);
    }

    pub fn amd(&self) -> AmdRecord {
        self.figures().amd()
    }

    pub fn save_amd(&self, record: &AmdRecord, now: Instant) {
        self.figures().set_amd(record, now);
    }

    pub fn save_places(&self, places: BTreeMap<String, ModelPlacement>, now: Instant) {
        self.figures().set_places(places, now);
    }

    pub fn has_moved(&self, model: &str) -> bool {
        self.figures().has_moved(model)
    }

    pub fn note_moved(&self, model: &str, now: Instant) {
        self.figures().note_moved(model, now);
    }

    pub fn forget_moved(&self, now: Instant) {
        self.figures().forget_moved(now);
    }

    pub fn forget_figures(&self, now: Instant) {
        self.figures().forget_figures(now);
    }

    pub fn shortage(&self) -> ShortTime {
        self.figures().shortage()
    }

    pub fn set_shortage(&self, s: ShortTime, now: Instant) {
        self.figures().set_shortage(s, now);
    }

    pub fn start_amd_cards_again(&self, now: Instant) {
        self.figures().start_amd_cards_again(now);
    }

    pub fn places_to_restore(&self, unix: i64, allowed: impl Fn(&DeviceId) -> bool) -> BTreeMap<String, ModelPlacement> {
        let f = self.figures();
        let known = |model: &str, p: &ModelPlacement| {
            f.rows().iter().any(|r| {
                r.setup.model == model
                    && r.setup.device.same_device(&p.device)
                    && (p.precision.is_none() || r.setup.precision == p.precision)
                    && r.tested.is_some()
                    && !r.is_blocked(unix)
            })
        };
        let mut places = f.places().clone();
        places.retain(|model, p| p.device == DeviceId::cpu() || (allowed(&p.device) && known(model, p)));
        places
    }

    pub fn rows_on(&self, model: &str, device: &DeviceId) -> Vec<Figure> {
        let here = |r: &&Figure| r.setup.model == model && r.setup.device.same_device(device);
        self.figures().rows().iter().filter(here).cloned().collect()
    }

    pub fn doubtful(&self) -> Vec<Doubtful> {
        self.figures().doubtful().to_vec()
    }

    pub fn forget_doubtful(&self, d: &Doubtful, now: Instant) {
        self.figures().forget_doubtful(d, now);
    }

    pub fn driver_is(&self, device: &DeviceId, driver: &str) {
        self.figures().driver_is(device, driver);
    }

    pub fn note_memory(&self, worker: Option<ProcMem>) {
        self.state().memory = worker;
    }

    pub fn look(&self, look: Look, now: Instant) -> bool {
        let mut s = self.state();
        let slept = s.looked.is_none_or(|at| now.saturating_duration_since(at) > SLEPT);
        s.looked = Some(now);
        if slept || !look.worker_running {
            s.since = Some(now);
            s.before = None;
            s.sums.clear();
        }
        let situation = (look.other_program, look.on_battery);
        let busier = s.now.devices.iter().any(|d| {
            let others = look.loads.get(&d.device).map(|l| l.others);
            d.others_percent.zip(others).is_some_and(|(old, new)| (new - old).abs() > CHANGED_POINTS)
        });
        if slept || busier || situation != s.situation {
            s.quiet_since = Some(now);
        }
        s.situation = situation;
        s.game |= look.other_program;
        for (device, load) in look.loads {
            let e = s.sums.entry(device).or_default();
            e.0.own += load.own;
            e.0.others += load.others;
            e.1 += 1;
        }
        let quiet = s.quiet_since.map_or(Duration::ZERO, |at| now.saturating_duration_since(at));
        let window = s.since.map_or(Duration::ZERO, |at| now.saturating_duration_since(at));
        !look.worker_running || window + Duration::from_secs(1) >= interval(quiet)
    }

    pub fn calculate(&self, runs: &[ModelRuns], work: Option<Work>, now: Instant, unix: i64) -> Option<String> {
        let mut s = self.state();
        let game = std::mem::take(&mut s.game);
        let mut f = self.figures();
        for r in runs {
            f.add(r, game, unix);
            s.models.insert(r.setup.model.clone(), r.setup.clone());
        }
        f.write_if_due(now, false);
        let since = s.since.replace(now)?;
        let before = std::mem::replace(&mut s.before, work);
        let work = work?;
        let secs = now.saturating_duration_since(since).as_secs_f64();
        if secs < 1.0 {
            return None;
        }
        let mut devices: BTreeMap<DeviceId, (f64, f64)> = BTreeMap::new();
        let mut models = Vec::new();
        for setup in s.models.values() {
            let Some(row) = f.rows().iter().find(|x| x.setup == *setup) else {
                continue;
            };
            let totals = runs.iter().find(|r| r.setup == *setup).map(|r| r.totals.clone()).unwrap_or_default();
            let done = (totals.count + totals.first) as f64;
            let ms = totals.device_ms();
            let wanted = before.map_or(done, |b| work.wanted_runs(&b, &setup.model, done, totals.audio_ms));
            let each = if done > 0.0 { ms / done } else { f64::from(row.median_ms) };
            let d = devices.entry(setup.device.clone()).or_default();
            d.0 += ms;
            d.1 += wanted * each;
            models.push(MeasuredModel {
                setup: setup.clone(),
                runs: row.runs,
                median_ms: f64::from(row.median_ms),
                slow_ms: f64::from(row.slow_ms),
                average_ms: each,
                ms_per_audio_second: row.ms_per_audio_second,
                other_program_factor: row.game_factor(),
                done_per_minute: done * 60.0 / secs,
                wanted_per_minute: wanted * 60.0 / secs,
                failures: row.failures,
            });
        }
        drop(f);
        let sums = std::mem::take(&mut s.sums);
        for d in sums.keys() {
            devices.entry(d.clone()).or_default();
        }
        let percent = |ms: f64| ms / (secs * 10.0);
        let devices: Vec<MeasuredDevice> = devices
            .into_iter()
            .map(|(device, (used, wanted))| {
                let load = sums.get(&device).map(|(l, n)| (l.own / f64::from(*n), l.others / f64::from(*n)));
                MeasuredDevice {
                    models_percent: percent(used),
                    wanted_percent: percent(wanted),
                    own_percent: load.map(|l| l.0),
                    others_percent: load.map(|l| l.1),
                    device,
                }
            })
            .collect();
        let growing = work.index_waiting > FEW_WAITING && before.is_some_and(|b| work.index_waiting > b.index_waiting);
        let busy = devices.iter().any(|d| {
            let old = s.now.devices.iter().find(|o| o.device == d.device).map_or(0.0, |o| o.models_percent);
            d.wanted_percent >= FULL_PERCENT || (d.models_percent - old).abs() > CHANGED_POINTS
        });
        let failed = runs.iter().any(|r| r.totals.failed > 0);
        if growing || busy || failed {
            s.quiet_since = Some(now);
        }
        let quiet = s.quiet_since.map_or(Duration::ZERO, |at| now.saturating_duration_since(at));
        s.now = ModelMeasurements {
            on: true,
            window_seconds: secs,
            next_seconds: interval(quiet).as_secs(),
            other_program: game,
            models,
            devices,
            waiting_screens: work.index_waiting,
            waiting_speech_seconds: work.speech_waiting_ms as f64 / 1000.0,
            worker_memory: s.memory,
            plan: None,
            ..ModelMeasurements::default()
        };
        Some(s.now.summary())
    }

    pub fn finish(&self, runs: &[ModelRuns], now: Instant, unix: i64) {
        let game = self.state().game;
        let mut f = self.figures();
        for r in runs {
            f.add(r, game, unix);
        }
        f.write_if_due(now, true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use br_contracts::RunTotals;

    fn ocr_runs(ms: f64, n: usize) -> ModelRuns {
        let setup = ModelSetup {
            model: KIND_OCR.to_string(),
            variant: None,
            model_hash: "aa".to_string(),
            device: DeviceId::npu(),
            precision: None,
            runtime: "OpenVINO".to_string(),
            runtime_version: "1".to_string(),
            driver: "1".to_string(),
        };
        let mut totals = RunTotals::default();
        for _ in 0..n {
            totals.add(ms, false, 0);
        }
        ModelRuns { setup, totals }
    }

    fn look(others: f64) -> Look {
        Look {
            worker_running: true,
            loads: BTreeMap::from([(DeviceId::npu(), Load { own: 50.0, others })]),
            ..Look::default()
        }
    }

    fn measure() -> Measure {
        Measure::new(RunFigures::load(std::env::temp_dir().join("br-no-such-figures.json"), Instant::now()))
    }

    #[test]
    fn replaced_screens_count_as_wanted_work() {
        let _why = br_testwhy::why!("verified behavior (hardware order, step C): with finished runs only, a device that is too slow looks fine while screens are replaced unread; replaced screens count as far as the equal-screen filter would have let them pass");
        let m = measure();
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        assert!(!m.look(look(0.0), at(0)));
        m.calculate(&[], Some(Work::default()), at(0), 0);
        assert!(m.look(look(0.0), at(30)));
        let work = Work { screens_read: 10, screens_skipped: 10, screens_replaced: 20, ..Work::default() };
        m.calculate(&[ocr_runs(2000.0, 10)], Some(work), at(30), 0).unwrap();
        let v = m.view();
        assert_eq!(v.models[0].done_per_minute, 20.0);
        assert_eq!(v.models[0].wanted_per_minute, 40.0);
        assert!((v.devices[0].models_percent - 66.7).abs() < 0.1, "{v:?}");
        assert!((v.devices[0].wanted_percent - 133.3).abs() < 0.1, "{v:?}");
        assert_eq!(v.devices[0].own_percent, Some(50.0));
    }

    #[test]
    fn it_calculates_less_often_when_quiet_and_at_once_after_a_change() {
        let _why = br_testwhy::why!("verified behavior (hardware order, step C): after 10, 20 and 30 quiet minutes the calculation runs every 1, 2 and 5 minutes; a change of other programs' use by over 10 points brings it back to 30 s, and time asleep is no window");
        let m = measure();
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let mut calculated = Vec::new();
        for s in (0..=3000).step_by(30) {
            if m.look(look(5.0), at(s)) {
                m.calculate(&[ocr_runs(300.0, 1)], Some(Work::default()), at(s), 0);
                calculated.push(s);
            }
        }
        let within = |from: u64, to: u64| calculated.iter().filter(|&&s| s >= from && s < to).count();
        assert_eq!(
            [within(0, 600), within(600, 1200), within(1200, 1800), within(1800, 3001)],
            [19, 10, 5, 4],
            "{calculated:?}"
        );
        assert_eq!(m.view().next_seconds, 300);
        assert!(m.look(look(40.0), at(3030)));
        m.calculate(&[], Some(Work::default()), at(3030), 0);
        assert_eq!(m.view().next_seconds, 30);
        assert!(!m.look(look(40.0), at(9000)), "asleep in between");
    }
}
