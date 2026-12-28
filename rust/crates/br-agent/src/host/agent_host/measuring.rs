// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Gathers what the model measurements need: use per device, waiting work and finished runs.

use br_contracts::usage::{ProcMem, cpu_ms, is_npu_adapter};
use br_contracts::{DataPaths, DeviceId, GraphicsCard, ModelMeasurements};

use super::checking::Checks;
use super::*;
use crate::scheduling::SystemProbe;
use crate::scheduling::gpu_apps::{GpuRead, gpu_counters, load_per_card};
use crate::worker::measure::{Load, Look, Measure, Work};
use crate::worker::run_figures::RunFigures;

pub(super) struct Measuring {
    pub(super) measure: Measure,
    pub(super) checks: Checks,
    counters: Mutex<Counters>,
}

struct Counters {
    cpu: SystemProbe,
    own_cpu: Option<(Instant, Vec<u32>, f64)>,
    cards: Option<(u32, Vec<GraphicsCard>)>,
}

impl Measuring {
    pub fn new(home: &Path, launcher: Arc<ProcessWorkerLauncher>) -> Self {
        Self {
            checks: Checks::new(launcher),
            measure: Measure::new(RunFigures::load(DataPaths::run_figures(home), Instant::now())),
            counters: Mutex::new(Counters {
                cpu: SystemProbe::new(),
                own_cpu: None,
                cards: None,
            }),
        }
    }

    pub fn view(&self) -> ModelMeasurements {
        self.measure.view()
    }

    pub fn note_memory(&self, worker: Option<ProcMem>) {
        self.measure.note_memory(worker);
    }
}

impl Counters {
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
        if self.cards.as_ref().is_none_or(|c| c.0 != worker) {
            let cards = br_contracts::graphics_cards();
            for c in &cards {
                m.driver_is(&c.id, &c.driver);
            }
            self.cards = Some((worker, cards));
        }
        let cards = self.cards.as_ref().map_or(&[][..], |c| &c.1);
        if let GpuRead::Ready(c) = gpu_counters() {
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
        self.act_on_tests(m);
        self.start_check_if_due(m);
        let look = Look {
            worker_running: worker.is_some(),
            other_program: self.gpu_yield.sees_programs(),
            on_battery: self.core.settings().perf_context().on_battery,
            loads,
        };
        if !m.measure.look(look, Instant::now()) {
            return;
        }
        let work = worker.is_some().then(|| self.work_now());
        let runs = self.supervisor.placement().take_runs();
        if let Some(line) = m.measure.calculate(&runs, work, Instant::now(), Utc::now().timestamp()) {
            AgentLog::info(&line);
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
