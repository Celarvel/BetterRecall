// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Gathers what the model measurements need: use per device, waiting work and finished runs.

use std::collections::HashSet;
use std::sync::MutexGuard;

use br_contracts::hw_balance::{DeviceClass, load_cap, plan_memory_limit_mb, total_ram_mb};
use br_contracts::placement::models_set_by_hand;
use br_contracts::performance::PerfMode;
use br_contracts::usage::{ProcMem, cpu_ms, is_npu_adapter};
use br_contracts::{
    AmdMode, DataPaths, DeviceId, GraphicsCard, HardwareRow, HardwareState, ModelMeasurements, PerformanceSettings, PowerPlan, RunningModel, Settings,
};

use super::amd::{cards_of_this_pc, is_shown};
use super::checking::Checks;
use super::moving::Moving;
use super::*;
use crate::scheduling::SystemProbe;
use crate::scheduling::gpu_apps::{GpuRead, gpu_counters, load_per_card, memory_per_card, no_more_than_in_use};
use crate::worker::amd_gate::AmdGate;
use crate::worker::device_check::{MAX_FOREIGN_CARD, Situation};
use crate::worker::measure::{Load, Look, Measure, Work};
use crate::worker::planner::{Facts, PlanDevice, Planner};
use crate::worker::run_figures::RunFigures;

const CARDS_EVERY: Duration = Duration::from_secs(5 * 60);
const CARD_SHARE: f64 = 0.85;

pub(super) struct Measuring {
    pub(super) measure: Measure,
    pub(super) checks: Checks,
    pub(super) moving: Moving,
    counters: Mutex<Counters>,
    planner: Mutex<Planner>,
    disturbed: AtomicBool,
    gate: Mutex<AmdGate>,
    choice: Mutex<OwnChoice>,
    power: Mutex<PowerPlan>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct OwnChoice {
    order: Vec<DeviceId>,
    off: Vec<DeviceId>,
}

impl OwnChoice {
    fn of(p: &PerformanceSettings) -> Self {
        let ids = |list: &[String]| list.iter().map(|d| DeviceId::from_setting(d)).collect();
        Self { order: ids(&p.device_order), off: ids(&p.devices_off) }
    }

    fn is_off(&self, d: &DeviceId) -> bool {
        *d != DeviceId::cpu() && self.off.iter().any(|o| o.same_device(d))
    }

    fn sort<T>(&self, rows: Vec<T>, id: impl Fn(&T) -> &DeviceId) -> Vec<T> {
        let place = |d: &DeviceId| self.order.iter().position(|o| o.same_device(d));
        let cpu_last = self.order.last().is_none_or(|d| *d == DeviceId::cpu());
        let unknown = if cpu_last { self.order.len().saturating_sub(1) } else { self.order.len() };
        let mut keyed: Vec<((usize, usize), T)> = rows
            .into_iter()
            .map(|r| {
                let key = match place(id(&r)) {
                    Some(at) => (at, usize::from(cpu_last && at == unknown)),
                    None => (unknown, 0),
                };
                (key, r)
            })
            .collect();
        keyed.sort_by_key(|k| k.0);
        keyed.into_iter().map(|k| k.1).collect()
    }
}

struct Counters {
    cpu: SystemProbe,
    own_cpu: Option<(Instant, Vec<u32>, f64)>,
    cards: Vec<GraphicsCard>,
    cards_read: Option<(u32, Instant)>,
    memory: HashMap<u64, (f64, f64)>,
}

impl Measuring {
    pub fn new(home: &Path, launcher: Arc<ProcessWorkerLauncher>) -> Self {
        let now = Instant::now();
        let figures = RunFigures::load(DataPaths::run_figures(home), now).with_amd_copy(DataPaths::amd_faults(home));
        let measure = Measure::new(figures);
        let cards = cards_of_this_pc();
        AgentLog::info(&format!("graphics cards read in {} ms", now.elapsed().as_millis()));
        Self {
            checks: Checks::new(launcher),
            gate: Mutex::new(AmdGate::new(measure.amd(), AmdMode::Auto, &cards)),
            measure,
            counters: Mutex::new(Counters {
                cpu: SystemProbe::new(),
                own_cpu: None,
                cards,
                cards_read: Some((0, now)),
                memory: HashMap::new(),
            }),
            planner: Mutex::new(Planner::live()),
            moving: Moving::default(),
            disturbed: AtomicBool::new(false),
            choice: Mutex::default(),
            power: Mutex::new(PowerPlan::UNRESTRICTED),
        }
    }

    pub fn view(&self, models: &BTreeMap<String, RunningModel>, used: &HashSet<u64>, worker_running: bool) -> ModelMeasurements {
        let seen = self.measure.view();
        let hardware = self.hardware(&seen, models, used, worker_running);
        ModelMeasurements {
            plan: Some(self.planner().plan()),
            hardware,
            total_memory_mb: total_ram_mb() as u32,
            worker_running,
            next_in_seconds: self.measure.next_in(Instant::now()).filter(|_| worker_running).map(|d| d.as_secs()),
            worker_memory: seen.worker_memory.filter(|_| worker_running),
            ..seen
        }
    }

    fn hardware(
        &self,
        seen: &ModelMeasurements,
        models: &BTreeMap<String, RunningModel>,
        used: &HashSet<u64>,
        worker_running: bool,
    ) -> Vec<HardwareRow> {
        let choice = self.choice();
        let (amd, amd_fault, barred) = {
            let gate = self.gate();
            (gate.is_allowed(), gate.record().off, gate.barred())
        };
        let row = |device: DeviceId, name: String| {
            let here: Vec<String> = models.iter().filter(|(_, r)| r.device.same_device(&device)).map(|m| m.0.clone()).collect();
            let state = if choice.is_off(&device) {
                HardwareState::Off
            } else if self.saves_power(&device) && here.is_empty() {
                HardwareState::SavesPower
            } else if device.is_amd_card() && !amd {
                if amd_fault { HardwareState::AmdFault } else { HardwareState::AmdOff }
            } else if device.is_amd_card() && barred.iter().any(|b| b.1.same_device(&device)) {
                HardwareState::AmdFault
            } else if self.is_taken(&device, used) {
                HardwareState::Taken
            } else {
                HardwareState::Used
            };
            let own = seen.devices.iter().find(|d| d.device.same_device(&device)).and_then(|d| d.own_percent);
            HardwareRow { device, name, state, own_percent: own.filter(|_| worker_running), models: here }
        };
        let mut out = Vec::new();
        if self.has_npu() {
            out.push(row(DeviceId::npu(), "NPU".to_string()));
        }
        let mut cards = self.cards();
        cards.sort_by_key(|c| !c.integrated);
        out.extend(cards.into_iter().map(|c| row(c.id, c.name)));
        out.push(row(DeviceId::cpu(), String::new()));
        choice.sort(out, |r| &r.device)
    }

    pub fn choice(&self) -> OwnChoice {
        self.choice.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn set_choice(&self, p: &PerformanceSettings) -> bool {
        let new = OwnChoice::of(p);
        let mut old = self.choice.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::replace(&mut *old, new.clone()) != new
    }

    pub fn is_off(&self, device: &DeviceId) -> bool {
        self.is_off_for(device, false)
    }

    pub fn is_off_for(&self, device: &DeviceId, by_hand: bool) -> bool {
        (!by_hand && self.saves_power(device)) || self.choice.lock().unwrap_or_else(|e| e.into_inner()).is_off(device)
    }

    pub fn set_power(&self, plan: PowerPlan) {
        *self.power.lock().unwrap_or_else(|e| e.into_inner()) = plan;
    }

    fn saves_power(&self, device: &DeviceId) -> bool {
        let plan = *self.power.lock().unwrap_or_else(|e| e.into_inner());
        !plan.igpu_allowed && device.class() == Some(br_contracts::placement::DeviceClass::Igpu)
    }

    pub fn planner(&self) -> MutexGuard<'_, Planner> {
        self.planner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn gate(&self) -> MutexGuard<'_, AmdGate> {
        self.gate.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn has_npu(&self) -> bool {
        br_contracts::usage::has_npu() && is_shown("npu")
    }

    pub fn may_use(&self, model: &str, device: &DeviceId) -> bool {
        self.may_use_for(model, device, false)
    }

    pub fn may_use_for(&self, model: &str, device: &DeviceId, by_hand: bool) -> bool {
        if self.is_off_for(device, by_hand) {
            return false;
        }
        let gate = self.gate();
        !device.is_amd_card() || (gate.is_allowed() && !gate.barred().iter().any(|(m, d)| m == model && d.same_device(device)))
    }

    pub fn cards(&self) -> Vec<GraphicsCard> {
        self.counters.lock().unwrap_or_else(|e| e.into_inner()).cards.clone()
    }

    pub fn cards_now(&self) -> Vec<GraphicsCard> {
        let settled = self.gate().is_settled();
        let mut c = self.counters.lock().unwrap_or_else(|e| e.into_inner());
        if !settled || c.cards_read.is_none_or(|r| r.1.elapsed() >= CARDS_EVERY) {
            let worker = c.cards_read.map_or(0, |r| r.0);
            c.read_cards(&self.measure, worker);
        }
        c.cards.clone()
    }

    pub fn is_taken(&self, device: &DeviceId, used: &HashSet<u64>) -> bool {
        if *device == DeviceId::npu() {
            return used.iter().any(|l| is_npu_adapter(*l));
        }
        self.cards().iter().any(|c| c.id.same_device(device) && used.contains(&c.luid))
    }

    fn devices(&self, mode: PerfMode, own: &PerformanceSettings, view: &ModelMeasurements, used: &HashSet<u64>) -> Vec<PlanDevice> {
        let memory = self.counters.lock().unwrap_or_else(|e| e.into_inner()).memory.clone();
        let device = |id: DeviceId, cap: f64, card_room_mb: Option<f64>| {
            let others = view.devices.iter().find(|d| d.device == id).and_then(|d| d.others_percent);
            let busy = id != DeviceId::cpu() && others.is_some_and(|o| o >= MAX_FOREIGN_CARD);
            PlanDevice { taken: busy || self.is_taken(&id, used), id, cap, card_room_mb }
        };
        let share = |own: i32, preset: f64| if own > 0 { f64::from(own) / 100.0 } else { preset };
        let mut out = Vec::new();
        if self.has_npu() {
            out.push(device(DeviceId::npu(), share(own.limit_npu, 1.0), None));
        }
        let mut cards = self.cards();
        let amd = self.gate().is_allowed();
        cards.retain(|c| amd || !c.id.is_amd_card());
        cards.sort_by_key(|c| !c.integrated);
        for c in cards {
            if c.integrated {
                out.push(device(c.id, share(own.limit_graphics, load_cap(DeviceClass::IntegratedGpu, mode)), None));
            } else {
                let (ours, others) = memory.get(&c.luid).copied().unwrap_or_default();
                let room = f64::from(c.memory_mb) * CARD_SHARE - ours - others;
                out.push(device(c.id, share(own.limit_graphics, load_cap(DeviceClass::DiscreteGpu, mode)), Some(room)));
            }
        }
        out.push(device(DeviceId::cpu(), share(own.limit_cpu, load_cap(DeviceClass::Cpu, mode)), None));
        let choice = self.choice();
        out.retain(|d| !self.is_off(&d.id));
        choice.sort(out, |d| &d.id)
    }

    pub fn note_memory(&self, worker: Option<ProcMem>) {
        self.measure.note_memory(worker);
    }
}

impl Counters {
    fn read_cards(&mut self, m: &Measure, worker: u32) {
        self.cards = cards_of_this_pc();
        for c in &self.cards {
            m.driver_is(&c.id, &c.driver);
        }
        self.cards_read = Some((worker, Instant::now()));
    }

    fn read(&mut self, m: &Measure, worker: u32, own: Vec<u32>) -> BTreeMap<DeviceId, Load> {
        let mut out = BTreeMap::new();
        let all = self.cpu.cpu_percent();
        let used: f64 = own.iter().map(|&p| cpu_ms(p)).sum();
        let now = Instant::now();
        if let Some((at, pids, before)) = self.own_cpu.replace((now, own.clone(), used))
            && pids == own
        {
            let cores = thread::available_parallelism().map_or(1.0, |n| n.get() as f64);
            let ms = now.saturating_duration_since(at).as_secs_f64() * 1000.0 * cores;
            let mine = (100.0 * (used - before) / ms.max(1.0)).clamp(0.0, 100.0);
            let load = Load { own: mine, others: (all - mine).max(0.0) };
            out.insert(DeviceId::cpu(), load);
        }
        if self.cards_read.is_none_or(|c| c.0 != worker) {
            self.read_cards(m, worker);
        }
        let cards = &self.cards;
        if let GpuRead::Ready(c) = gpu_counters() {
            self.memory = memory_per_card(c.memory.as_deref().unwrap_or(&[]), &own);
            no_more_than_in_use(&mut self.memory, &c.cards);
            for (luid, (own, others)) in load_per_card(&c.engines, &own) {
                let id = if is_npu_adapter(luid) {
                    Some(DeviceId::npu())
                } else {
                    cards.iter().find(|c| c.luid == luid).map(|c| c.id.clone())
                };
                if let Some(id) = id {
                    out.insert(id, Load { own, others });
                }
            }
        }
        out
    }
}

pub(super) fn set_by_hand(s: &Settings) -> Vec<String> {
    models_set_by_hand(&s.ocr.device, &s.inference.device, &s.privacy.nsfw_device).into_iter().map(str::to_string).collect()
}

impl AgentHost {
    pub(super) fn measure_tick(self: &Arc<Self>) {
        let Some(m) = &self.measuring else { return };
        let worker = self.memory_report_worker_pid();
        let loads = worker.map_or_else(BTreeMap::new, |pid| {
            let mut own = vec![std::process::id(), pid];
            own.extend(self.memory_report_ui_pids());
            own.extend(m.checks.helper_pid());
            let mut c = m.counters.lock().unwrap_or_else(|e| e.into_inner());
            c.read(&m.measure, pid, own)
        });
        m.checks.note_loads(&loads);
        self.amd_tick(m);
        self.end_moves(m);
        if !self.gpu_yield.active() {
            self.return_models(m);
        }
        self.leave_switched_off(m);
        self.move_as_asked(m);
        self.act_on_tests(m);
        self.redo_doubtful_work(m);
        self.send_memory_limit();
        if worker.is_none() {
            m.planner().start_again();
        }
        if m.checks.is_running() || self.supervisor.placement().is_moving(None) {
            m.disturbed.store(true, Ordering::Release);
        }
        self.start_check_if_due(m);
        self.keep_places(m);
        let look = Look {
            worker_running: worker.is_some(),
            other_program: self.gpu_yield.sees_programs(),
            on_battery: self.core.settings().perf_context().on_battery,
            loads,
        };
        if !m.measure.look(look, Instant::now()) {
            return;
        }
        m.note_memory(worker.map(ProcMem::sample));
        let work = worker.is_some().then(|| self.work_now());
        let runs = self.supervisor.placement().take_runs();
        if let Some(line) = m.measure.calculate(&runs, work, Instant::now(), Utc::now().timestamp()) {
            AgentLog::info(&line);
            self.plan_places(m);
        }
    }

    pub(super) fn hardware_settings_changed(&self, old: &Settings, new: &Settings) {
        let Some(m) = &self.measuring else { return };
        let (a, b) = (&old.performance, &new.performance);
        if m.set_choice(b) {
            m.measure.forget_moved(Instant::now());
            m.planner().start_again();
            self.leave_switched_off(m);
        }
        let limits = |p: &PerformanceSettings| (p.limit_npu, p.limit_graphics, p.limit_cpu, p.limit_memory_mb);
        let need = |s: &Settings| (s.ocr.model.clone(), s.ocr.engine.clone(), s.inference.edition.clone(), s.audio.whisper_model.clone());
        if limits(a) != limits(b) || a.mode != b.mode || a.battery_mode != b.battery_mode || need(old) != need(new) {
            let mut short = m.measure.shortage();
            short.start_again();
            m.measure.set_shortage(short, Instant::now());
            self.show_shortage(m);
        }
        self.send_memory_limit();
        self.supervisor.send_placement_if_changed();
    }

    pub(super) fn forget_measurements(&self) -> Result<(), String> {
        let Some(m) = &self.measuring else {
            return Err("automatic hardware use is off".to_string());
        };
        AgentLog::info("run times and checks of the models forgotten, asked for by the user");
        m.measure.forget_figures(Instant::now());
        m.checks.start_again();
        m.planner().start_again();
        self.show_shortage(m);
        Ok(())
    }

    pub(super) fn measured_now(&self) -> Option<ModelMeasurements> {
        let m = self.measuring.as_ref()?;
        let running = self.supervisor.placement().running();
        Some(m.view(&running, &self.gpu_yield.cards_in_use(), self.memory_report_worker_pid().is_some()))
    }

    fn show_shortage(&self, m: &Measuring) {
        let now = Utc::now().timestamp();
        let mut short = m.measure.shortage();
        m.planner().set_notice(short.is_long());
        match short.notice(now) {
            Some(what) => {
                let tell = short.tell(now);
                super::super::fallbacks::set_once(super::super::fallbacks::SHORTAGE_ID, what.id(), !tell);
                m.measure.set_shortage(short, Instant::now());
            }
            None => super::super::fallbacks::clear(super::super::fallbacks::SHORTAGE_ID),
        }
    }

    pub(super) fn close_shortage(&self) {
        if let Some(m) = &self.measuring {
            let mut short = m.measure.shortage();
            short.close(Utc::now().timestamp());
            m.measure.set_shortage(short, Instant::now());
            self.show_shortage(m);
        }
    }

    fn send_memory_limit(&self) {
        let ctx = self.core.settings().perf_context();
        let s = self.core.settings().effective();
        let mode = br_contracts::performance::active_mode(&s.performance, &ctx);
        let lite = br_contracts::Edition::parse(&s.inference.edition) == br_contracts::Edition::Lite;
        let total = total_ram_mb();
        self.supervisor.placement().set_memory_limit(plan_memory_limit_mb(mode, lite, s.performance.limit_memory_mb, total, total, 0.0) as u32);
    }

    fn plan_places(&self, m: &Measuring) {
        let moving = self.supervisor.placement().is_moving(None);
        if m.disturbed.swap(m.checks.is_running() || moving, Ordering::AcqRel) || moving {
            return;
        }
        self.decide_places(m);
    }

    pub(super) fn plan_first_move(&self, m: &Measuring, model: &str) {
        if !m.measure.has_moved(model) && !self.supervisor.placement().is_moving(None) {
            self.decide_places(m);
        }
    }

    fn decide_places(&self, m: &Measuring) {
        let ctx = self.core.settings().perf_context();
        let s = self.core.settings().effective();
        let mode = br_contracts::performance::active_mode(&s.performance, &ctx);
        let view = m.measure.view();
        let used = self.gpu_yield.cards_in_use();
        let worker = view.worker_memory.map_or(0.0, |w| w.ram_mb() as f64);
        let lite = br_contracts::Edition::parse(&s.inference.edition) == br_contracts::Edition::Lite;
        let fixed = set_by_hand(&s);
        let models = view.models.iter().map(|x| &x.setup.model);
        let first = models.filter(|x| !fixed.contains(x) && !m.measure.has_moved(x)).cloned().collect();
        let facts = Facts {
            devices: m.devices(mode, &s.performance, &view, &used),
            first,
            fixed,
            memory_limit_mb: plan_memory_limit_mb(mode, lite, s.performance.limit_memory_mb, total_ram_mb(), f64::from(Situation::memory().0), worker),
            rows: m.measure.rows_of_this_version(),
            unix: Utc::now().timestamp(),
            barred: m.gate().barred(),
            given_up: m.checks.given_up(),
        };
        let mut planner = m.planner();
        planner.note(&view, ctx.on_battery);
        let line = planner.decide(&facts, Instant::now());
        let wish = planner.take_wish();
        let (state, short_of, worked) = (planner.plan().state, planner.short_of(), planner.has_worked());
        drop(planner);
        let mut short = m.measure.shortage();
        short.note(state, short_of, worked, view.window_seconds);
        m.measure.set_shortage(short, Instant::now());
        self.show_shortage(m);
        if let Some(line) = line {
            AgentLog::info(&line);
        }
        if let Some(wish) = wish {
            self.start_planned_move(m, &facts, wish);
        }
    }

    fn work_now(&self) -> Work {
        let mut w = Work::default();
        if let Some(k) = self.keyframes() {
            w.screens_read = k.ocr_read();
            w.screens_skipped = k.skipped_similar();
            w.screens_replaced = k.superseded() + k.dropped();
            w.screens_kept = k.kept();
        }
        w.index_done = self.scheduler().map_or(0, |s| s.processed() as i64);
        w.index_waiting = self.store().and_then(|s| s.pending_new_count().ok()).unwrap_or(0);
        let st = self.audio_sources.lock().unwrap_or_else(|e| e.into_inner());
        for src in st.system_audio.iter().chain(&st.mic_audio) {
            w.speech_waiting_ms += src.waiting_ms();
            w.speech_lost_ms += src.dropped_ms();
        }
        w
    }

    pub(super) fn save_measurements(&self) {
        if let Some(m) = &self.measuring {
            let runs = self.supervisor.placement().take_runs();
            m.measure.finish(&runs, Instant::now(), Utc::now().timestamp());
        }
    }
}
