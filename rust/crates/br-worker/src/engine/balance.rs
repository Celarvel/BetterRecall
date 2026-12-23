// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Worker side of the hardware balancer: measured rows per model kind on disk, this PC's devices and demand, one joint solve per pick.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use br_contracts::DataPaths;
use br_contracts::hw_balance::{
    BalanceDemand, BalanceDevice, BalanceOption, DeviceClass, load_cap, solve,
};
use br_contracts::model_pick::{KIND_EMBEDDER, KIND_NER, KIND_NSFW, KIND_OCR, KIND_WHISPER};
use serde::{Deserialize, Serialize};

use crate::hosting::{CpuTopology, Log, WorkerSettings};
use crate::inference::dxgi::DxgiAdapters;
use crate::inference::device_selection::BenchOutcome;
use crate::inference::{DeviceInfo, DeviceKind};

pub const WHISPER_SPEECH_SHARE: f64 = 0.3;
pub const HOST_SHARE_OFF_CPU: f64 = 0.1;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BalanceStore {
    pub key: String,
    pub rows: Vec<BalanceOption>,
    pub base_mb: f64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub at_load: Vec<String>,
}

static DEFERRED: Mutex<Vec<(PathBuf, Option<BalanceStore>)>> = Mutex::new(Vec::new());

impl BalanceStore {
    pub fn load(home: &Path, key: &str) -> Self {
        if let Some(s) = Self::deferred(home).filter(|s| s.key == key) {
            return s;
        }
        let read = std::fs::read_to_string(DataPaths::balance_cache(home))
            .ok()
            .and_then(|t| serde_json::from_str::<Self>(&t).ok());
        match read {
            Some(s) if s.key == key => s,
            _ => Self {
                key: key.to_string(),
                ..Self::default()
            },
        }
    }

    fn deferred(home: &Path) -> Option<Self> {
        DEFERRED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|(h, _)| h == home)
            .and_then(|(_, s)| s.clone())
    }

    fn in_benchmark(home: &Path) -> bool {
        DEFERRED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .any(|(h, _)| h == home)
    }

    fn keep(self, home: &Path) {
        let mut list = DEFERRED.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = list.iter_mut().find(|(h, _)| h == home) {
            entry.1 = Some(self);
            return;
        }
        drop(list);
        self.save(home);
    }

    pub fn defer_writes(home: &Path) {
        let mut list = DEFERRED.lock().unwrap_or_else(PoisonError::into_inner);
        list.retain(|(h, _)| h != home);
        list.push((home.to_path_buf(), None));
    }

    pub fn end_deferred(home: &Path, commit: bool) {
        let entry = {
            let mut list = DEFERRED.lock().unwrap_or_else(PoisonError::into_inner);
            let i = list.iter().position(|(h, _)| h == home);
            i.map(|i| list.remove(i))
        };
        if commit && let Some((_, Some(store))) = entry {
            store.save(home);
        }
    }

    pub fn replace_kind(&mut self, kind: &str, rows: Vec<BalanceOption>) {
        self.rows.retain(|r| r.kind != kind);
        self.rows.extend(rows.into_iter().filter(|r| r.kind == kind));
    }

    pub fn save(&self, home: &Path) {
        let path = DataPaths::balance_cache(home);
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = path.with_extension("json.tmp");
        let Ok(text) = serde_json::to_string_pretty(self) else {
            return;
        };
        if std::fs::write(&tmp, text).is_ok() && std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }

    pub fn record(home: &Path, key: &str, kind: &str, rows: Vec<BalanceOption>) {
        if rows.is_empty() {
            return;
        }
        let mut store = Self::load(home, key);
        let n = rows.len();
        store.replace_kind(kind, rows);
        store.at_load.retain(|k| k != kind);
        if !Self::in_benchmark(home) {
            store.at_load.push(kind.to_string());
        }
        store.keep(home);
        Log::info(&format!("balance: {n} measured {kind} rows stored"));
    }

    pub fn record_base(home: &Path, key: &str, base_mb: f64) {
        let mut store = Self::load(home, key);
        store.base_mb = base_mb;
        store.keep(home);
        Log::info(&format!("balance: worker base {base_mb:.0} MB without models"));
    }
}

pub const BASE_ALLOWANCE_MB: f64 = 512.0;

pub fn budget_after_base(share_mb: f64, base_mb: f64) -> f64 {
    (share_mb - (base_mb - BASE_ALLOWANCE_MB).max(0.0)).max(br_contracts::hw_balance::RAM_FLOOR_MB)
}

pub fn model_budget_mb(home: &Path, main: &[DeviceInfo], lite: bool) -> f64 {
    let store = BalanceStore::load(home, &store_key(main));
    budget_after_base(br_contracts::model_pick::worker_share_mb(lite), store.base_mb)
}

pub fn class_of(d: &DeviceInfo) -> DeviceClass {
    match d.kind {
        DeviceKind::Cpu => DeviceClass::Cpu,
        DeviceKind::Npu => DeviceClass::Npu,
        DeviceKind::Gpu if d.integrated == Some(true) => DeviceClass::IntegratedGpu,
        DeviceKind::Gpu if d.integrated == Some(false) || d.ep == "DirectML" => {
            DeviceClass::DiscreteGpu
        }
        DeviceKind::Gpu => DeviceClass::IntegratedGpu,
    }
}

pub const fn class_id(c: DeviceClass) -> &'static str {
    match c {
        DeviceClass::Cpu => "cpu",
        DeviceClass::IntegratedGpu => "igpu",
        DeviceClass::DiscreteGpu => "gpu",
        DeviceClass::Npu => "npu",
    }
}

pub fn device_id(d: &DeviceInfo) -> &'static str {
    class_id(class_of(d))
}

pub fn class_from_id(id: &str) -> Option<DeviceClass> {
    match id.trim().to_ascii_lowercase().as_str() {
        "cpu" => Some(DeviceClass::Cpu),
        "igpu" => Some(DeviceClass::IntegratedGpu),
        "gpu" | "dgpu" => Some(DeviceClass::DiscreteGpu),
        "npu" => Some(DeviceClass::Npu),
        _ => None,
    }
}

pub fn cpu_share() -> f64 {
    let cpu = CpuTopology::current();
    let logical = cpu.logical.max(1) as f64;
    (cpu.session_threads().max(1) as f64 / logical).min(1.0)
}

pub fn device_ms(class: DeviceClass, wall_ms: f64) -> f64 {
    if class == DeviceClass::Cpu {
        wall_ms * cpu_share()
    } else {
        wall_ms
    }
}

pub fn host_ms(class: DeviceClass, wall_ms: f64) -> f64 {
    if class == DeviceClass::Cpu {
        0.0
    } else {
        wall_ms * HOST_SHARE_OFF_CPU * cpu_share()
    }
}

#[allow(clippy::too_many_arguments)]
pub fn row(
    kind: &str,
    class: DeviceClass,
    precision: Option<&str>,
    variant: &str,
    class_rank: i32,
    wall_ms: f64,
    ram_mb: Option<f64>,
    vram_mb: f64,
) -> BalanceOption {
    BalanceOption {
        kind: kind.to_string(),
        device: class_id(class).to_string(),
        precision: precision.map(str::to_string),
        variant: variant.to_string(),
        class_rank,
        device_ms: device_ms(class, wall_ms),
        host_cpu_ms: host_ms(class, wall_ms),
        ram_mb: ram_mb.unwrap_or_else(|| estimate_mb(kind)),
        vram_mb,
    }
}

pub fn estimate_mb(kind: &str) -> f64 {
    match kind {
        KIND_EMBEDDER => 1100.0,
        KIND_OCR => 400.0,
        KIND_NER => 180.0,
        KIND_NSFW => 150.0,
        KIND_WHISPER => 850.0,
        _ => 200.0,
    }
}

fn placeholder(kind: &str) -> BalanceOption {
    BalanceOption {
        kind: kind.to_string(),
        device: class_id(DeviceClass::Cpu).to_string(),
        precision: None,
        variant: "unmeasured".to_string(),
        class_rank: 0,
        device_ms: 1.0,
        host_cpu_ms: 0.0,
        ram_mb: estimate_mb(kind),
        vram_mb: 0.0,
    }
}

pub fn discrete_gpu_mb() -> f64 {
    DxgiAdapters::first_choices(&DxgiAdapters::enumerate())
        .iter()
        .map(|a| a.dedicated_video_memory as f64 / (1024.0 * 1024.0))
        .fold(0.0, f64::max)
}

pub fn devices(main: &[DeviceInfo], s: &WorkerSettings) -> Vec<BalanceDevice> {
    let mut classes = vec![DeviceClass::Cpu];
    for d in main {
        let c = class_of(d);
        if !classes.contains(&c) {
            classes.push(c);
        }
    }
    let dgpu_mb = if classes.contains(&DeviceClass::DiscreteGpu) {
        discrete_gpu_mb() * 0.85
    } else {
        0.0
    };
    classes
        .into_iter()
        .map(|c| BalanceDevice {
            id: class_id(c).to_string(),
            class: c,
            load_cap: load_cap(c, s.perf_mode),
            dedicated_mb: if c == DeviceClass::DiscreteGpu {
                dgpu_mb
            } else {
                0.0
            },
        })
        .collect()
}

pub fn store_key(main: &[DeviceInfo]) -> String {
    let mut ids: Vec<String> = main
        .iter()
        .map(|d| format!("{}:{}", device_id(d), d.name))
        .collect();
    ids.sort();
    ids.dedup();
    let ram_gb = (br_contracts::hw_balance::total_ram_mb() / 1024.0).round() as i64;
    format!("{}|{ram_gb}", ids.join(","))
}

pub fn demands(s: &WorkerSettings, keyframes_per_second: f64) -> Vec<BalanceDemand> {
    let mut out = Vec::new();
    let mut add = |kind: &str, runs_per_s: f64| {
        out.push(BalanceDemand {
            kind: kind.to_string(),
            runs_per_s,
            max_ms: f64::INFINITY,
        });
    };
    add(KIND_EMBEDDER, keyframes_per_second);
    if s.ocr_enabled && s.ocr_engine != "windows" {
        add(KIND_OCR, keyframes_per_second);
        add(KIND_NER, keyframes_per_second);
    }
    if s.nsfw_filter {
        add(KIND_NSFW, keyframes_per_second);
    }
    if s.audio_on && !s.lite_edition {
        add(KIND_WHISPER, WHISPER_SPEECH_SHARE);
    }
    out
}

pub struct Pick {
    pub index: usize,
    pub line: String,
}

pub fn pick(
    home: &Path,
    main: &[DeviceInfo],
    s: &WorkerSettings,
    keyframes_per_second: f64,
    kind: &str,
    fresh: &[BalanceOption],
) -> Option<Pick> {
    if fresh.is_empty() {
        return None;
    }
    let key = store_key(main);
    let store = BalanceStore::load(home, &key);
    let mut demand = demands(s, keyframes_per_second);
    if !demand.iter().any(|d| d.kind == kind) {
        demand.push(BalanceDemand {
            kind: kind.to_string(),
            runs_per_s: keyframes_per_second,
            max_ms: f64::INFINITY,
        });
    }
    let mut options: Vec<BalanceOption> =
        store.rows.into_iter().filter(|r| r.kind != kind).collect();
    for d in &demand {
        if d.kind != kind && !options.iter().any(|o| o.kind == d.kind) {
            options.push(placeholder(&d.kind));
        }
    }
    let base = options.len();
    options.extend(fresh.iter().cloned());
    let mut devs = devices(main, s);
    for o in &options {
        if devs.iter().any(|d| d.id == o.device) {
            continue;
        }
        if let Some(c) = class_from_id(&o.device) {
            devs.push(BalanceDevice {
                id: o.device.clone(),
                class: c,
                load_cap: load_cap(c, s.perf_mode),
                dedicated_mb: if c == DeviceClass::DiscreteGpu { discrete_gpu_mb() * 0.85 } else { 0.0 },
            });
        }
    }
    let budget = model_budget_mb(home, main, s.lite_edition);
    let plan = solve(&devs, &demand, &options, budget)?;
    let index = plan.pick(kind)?.checked_sub(base)?;
    Some(Pick {
        index,
        line: plan.diag_line(&options, budget),
    })
}

pub fn embedder_rows(outcomes: &[BenchOutcome], primary: &str) -> Vec<(usize, BalanceOption)> {
    outcomes
        .iter()
        .enumerate()
        .filter(|(_, o)| o.ok && !o.split() && o.model == primary && o.image_ms > 0.0)
        .map(|(i, o)| {
            (
                i,
                row(
                    KIND_EMBEDDER,
                    class_of(&o.device),
                    o.precision.as_deref(),
                    &o.model,
                    2,
                    o.image_ms,
                    o.mem_mb,
                    o.vram_mb,
                ),
            )
        })
        .collect()
}

pub fn pick_embedder(
    home: &Path,
    main: &[DeviceInfo],
    s: &WorkerSettings,
    keyframes_per_second: f64,
    outcomes: &[BenchOutcome],
    primary: &str,
) -> Option<usize> {
    let rows = embedder_rows(outcomes, primary);
    let fresh: Vec<BalanceOption> = rows.iter().map(|(_, r)| r.clone()).collect();
    let p = pick(home, main, s, keyframes_per_second, KIND_EMBEDDER, &fresh)?;
    Log::info(&p.line);
    rows.get(p.index).map(|(i, _)| *i)
}

pub fn pick_measured(
    home: &Path,
    main: &[DeviceInfo],
    s: &WorkerSettings,
    keyframes_per_second: f64,
    kind: &str,
    cands: &[(usize, br_contracts::model_pick::PickCandidate)],
    ms_per_cost: f64,
) -> Option<usize> {
    let rows: Vec<(usize, BalanceOption)> = cands
        .iter()
        .filter(|(_, c)| c.ok && !c.capped && c.cost > 0.0)
        .filter_map(|(i, c)| {
            let class = class_from_id(&c.device)?;
            Some((
                *i,
                row(
                    kind,
                    class,
                    c.precision.as_deref(),
                    &c.class,
                    c.class_rank,
                    c.cost * ms_per_cost,
                    c.mem_mb,
                    0.0,
                ),
            ))
        })
        .collect();
    let fresh: Vec<BalanceOption> = rows.iter().map(|(_, r)| r.clone()).collect();
    BalanceStore::record(home, &store_key(main), kind, fresh.clone());
    let p = pick(home, main, s, keyframes_per_second, kind, &fresh)?;
    Log::info(&p.line);
    rows.get(p.index).map(|(i, _)| *i)
}

pub fn unmeasured_estimate_mb(kind: &str, class: DeviceClass) -> f64 {
    match (kind, class) {
        (KIND_OCR, DeviceClass::IntegratedGpu) => 2200.0,
        (KIND_OCR, DeviceClass::Npu) => 600.0,
        (KIND_OCR, DeviceClass::DiscreteGpu) => 300.0,
        (KIND_NSFW, DeviceClass::IntegratedGpu) => 400.0,
        (KIND_NSFW, DeviceClass::Npu) => 200.0,
        (KIND_NSFW, DeviceClass::DiscreteGpu) => 100.0,
        _ => estimate_mb(kind),
    }
}

pub fn fits_unmeasured(home: &Path, main: &[DeviceInfo], s: &WorkerSettings, kind: &str, class: DeviceClass) -> bool {
    let store = BalanceStore::load(home, &store_key(main));
    let others: f64 = demands(s, 1.0)
        .iter()
        .filter(|d| d.kind != kind)
        .map(|d| {
            store
                .rows
                .iter()
                .filter(|r| r.kind == d.kind)
                .map(|r| r.ram_mb + if class_from_id(&r.device).is_some_and(DeviceClass::uses_system_memory) { r.vram_mb } else { 0.0 })
                .fold(f64::INFINITY, f64::min)
        })
        .map(|m| if m.is_finite() { m } else { 0.0 })
        .sum();
    let others = others.max(
        demands(s, 1.0)
            .iter()
            .filter(|d| d.kind != kind && !store.rows.iter().any(|r| r.kind == d.kind))
            .map(|d| estimate_mb(&d.kind))
            .sum::<f64>(),
    );
    let budget = model_budget_mb(home, main, s.lite_edition);
    unmeasured_estimate_mb(kind, class) + others <= budget
}

pub fn order_unmeasured(
    home: &Path,
    main: &[DeviceInfo],
    s: &WorkerSettings,
    kind: &str,
    order: &mut [DeviceInfo],
) {
    let fits: Vec<bool> = order
        .iter()
        .map(|d| fits_unmeasured(home, main, s, kind, class_of(d)))
        .collect();
    let estimates: Vec<f64> = order
        .iter()
        .map(|d| unmeasured_estimate_mb(kind, class_of(d)))
        .collect();
    let idx = unmeasured_rank(&fits, &estimates);
    let sorted: Vec<DeviceInfo> = idx.iter().map(|&i| order[i].clone()).collect();
    order.clone_from_slice(&sorted);
}

pub fn unmeasured_rank(fits: &[bool], estimates: &[f64]) -> Vec<usize> {
    let mut idx: Vec<usize> = (0..fits.len()).collect();
    idx.sort_by(|&a, &b| {
        fits[b].cmp(&fits[a]).then_with(|| {
            if fits[a] {
                std::cmp::Ordering::Equal
            } else {
                estimates[a].total_cmp(&estimates[b])
            }
        })
    });
    idx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_base_over_the_allowance_comes_out_of_the_model_budget() {
        let _why = br_testwhy::why!("7cde3b5: balancer ignored worker base RSS over 512 MB allowance; excess must come out of model budget down to RAM_FLOOR_MB");
        assert_eq!(2526.0, budget_after_base(2526.0, 0.0), "no base measured yet");
        assert_eq!(2526.0, budget_after_base(2526.0, 500.0), "within the 512 MB allowance");
        assert_eq!(2249.0, budget_after_base(2526.0, 789.0));
        assert_eq!(br_contracts::hw_balance::RAM_FLOOR_MB, budget_after_base(1000.0, 5000.0));
    }

    #[test]
    fn base_survives_a_store_round_trip() {
        let _why = br_testwhy::why!("7cde3b5: measured worker base RSS must persist per key in balance.json across loads");
        let dir = std::env::var_os("BR_TEST_TMP")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(format!("br-bal-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        BalanceStore::record_base(&dir, "k", 789.0);
        assert_eq!(789.0, BalanceStore::load(&dir, "k").base_mb);
        assert_eq!(0.0, BalanceStore::load(&dir, "other").base_mb);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn tmp_home(tag: &str) -> PathBuf {
        let dir = std::env::var_os("BR_TEST_TMP")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(format!("br-bal-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn unmeasured_order_puts_the_smaller_device_first_when_nothing_fits() {
        let _why = br_testwhy::why!("S17-3-01 (bcd1132): unbenched Lite OCR and NSFW fell back to iGPU; when nothing fits budget, smallest estimate must come first");
        let igpu = unmeasured_estimate_mb(KIND_OCR, DeviceClass::IntegratedGpu);
        let cpu = unmeasured_estimate_mb(KIND_OCR, DeviceClass::Cpu);
        assert_eq!(vec![1, 0], unmeasured_rank(&[false, false], &[igpu, cpu]));
        let igpu = unmeasured_estimate_mb(KIND_NSFW, DeviceClass::IntegratedGpu);
        let cpu = unmeasured_estimate_mb(KIND_NSFW, DeviceClass::Cpu);
        assert_eq!(vec![1, 0], unmeasured_rank(&[false, false], &[igpu, cpu]));
    }

    #[test]
    fn unmeasured_order_keeps_the_plan_order_among_devices_that_fit() {
        let _why = br_testwhy::why!("S17-3-01 (bcd1132): unmeasured device ranking must preserve plan order among devices that fit the memory budget");
        assert_eq!(vec![0, 1], unmeasured_rank(&[true, true], &[2200.0, 400.0]));
        assert_eq!(vec![1, 0], unmeasured_rank(&[false, true], &[400.0, 2200.0]));
        assert_eq!(vec![2, 1, 0], unmeasured_rank(&[false, false, true], &[2200.0, 400.0, 900.0]));
    }

    #[test]
    fn lite_nsfw_filter_is_part_of_the_demand() {
        let _why = br_testwhy::why!("S17-3-07 (bcd1132): Lite NSFW filter was omitted from balancer demand; KIND_NSFW must be included when nsfw_filter is enabled");
        let dir = tmp_home("lite-nsfw");
        let mut s = WorkerSettings::from(&br_contracts::Settings::default(), &dir);
        s.lite_edition = true;
        s.nsfw_filter = true;
        assert!(demands(&s, 1.0).iter().any(|d| d.kind == KIND_NSFW));
        s.nsfw_filter = false;
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!demands(&s, 1.0).iter().any(|d| d.kind == KIND_NSFW));
    }

    #[test]
    fn rows_measured_at_load_are_no_benchmark() {
        let _why = br_testwhy::why!("B4b rows that the worker measured while it loaded a model looked like a finished benchmark, so the agent deleted model versions although the benchmark was cancelled; they are marked until a benchmark measures the kind");
        let dir = tmp_home("at-load");
        BalanceStore::record(&dir, "k", KIND_OCR, vec![placeholder(KIND_OCR)]);
        assert_eq!(vec![KIND_OCR.to_string()], BalanceStore::load(&dir, "k").at_load);
        let saved = std::fs::read_to_string(DataPaths::balance_cache(&dir)).unwrap();
        assert!(saved.contains("\"atLoad\""));
        BalanceStore::defer_writes(&dir);
        BalanceStore::record(&dir, "k", KIND_OCR, vec![placeholder(KIND_OCR)]);
        BalanceStore::end_deferred(&dir, false);
        assert_eq!(1, BalanceStore::load(&dir, "k").at_load.len(), "a cancelled benchmark measured nothing");
        BalanceStore::defer_writes(&dir);
        BalanceStore::record(&dir, "k", KIND_OCR, vec![placeholder(KIND_OCR)]);
        BalanceStore::end_deferred(&dir, true);
        assert!(BalanceStore::load(&dir, "k").at_load.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deferred_rows_stay_in_memory_until_commit() {
        let _why = br_testwhy::why!("S17-3-05 (bcd1132): balance.json was written mid-bench; defer_writes must hold rows and base in memory until commit or discard");
        let dir = tmp_home("defer");
        BalanceStore::record_base(&dir, "k", 700.0);
        BalanceStore::defer_writes(&dir);
        BalanceStore::record_base(&dir, "k", 900.0);
        BalanceStore::record(&dir, "k", KIND_OCR, vec![placeholder(KIND_OCR)]);
        assert_eq!(900.0, BalanceStore::load(&dir, "k").base_mb);
        assert_eq!(1, BalanceStore::load(&dir, "k").rows.len());
        let saved = std::fs::read_to_string(DataPaths::balance_cache(&dir)).unwrap_or_default();
        assert!(saved.contains("700"), "disk keeps the old base mid-bench");
        BalanceStore::end_deferred(&dir, false);
        assert_eq!(700.0, BalanceStore::load(&dir, "k").base_mb);
        assert!(BalanceStore::load(&dir, "k").rows.is_empty(), "cancelled bench leaves the file alone");
        BalanceStore::defer_writes(&dir);
        BalanceStore::record(&dir, "k", KIND_OCR, vec![placeholder(KIND_OCR)]);
        BalanceStore::end_deferred(&dir, true);
        assert_eq!(1, BalanceStore::load(&dir, "k").rows.len());
        BalanceStore::record_base(&dir, "k", 800.0);
        assert_eq!(800.0, BalanceStore::load(&dir, "k").base_mb, "writes go straight to disk again");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
