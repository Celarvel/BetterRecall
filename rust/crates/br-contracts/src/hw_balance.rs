// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Joint pick of device, precision and model variant for every AI model at once, balancing
//! CPU, GPUs, NPU and memory against what this PC has.

use crate::model_pick::{HEADROOM_MIN_MB, HEADROOM_SHARE, WORKER_SHARE_LITE_MB, precision_rank};
use crate::performance::PerfMode;

pub const RAM_RESERVE_MB: f64 = 6144.0;
pub const RAM_SHARE: f64 = 0.25;
pub const RAM_FLOOR_MB: f64 = 600.0;
pub const RAM_CEIL_MB: f64 = 6144.0;
pub const MAX_COMBINATIONS: usize = 400_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeviceClass {
    Cpu,
    IntegratedGpu,
    DiscreteGpu,
    Npu,
}

impl DeviceClass {
    pub const fn base_load_cap(self) -> f64 {
        match self {
            Self::Cpu => 0.5,
            Self::IntegratedGpu | Self::DiscreteGpu => 0.6,
            Self::Npu => 0.8,
        }
    }

    pub const fn uses_system_memory(self) -> bool {
        !matches!(self, Self::DiscreteGpu)
    }
}

pub fn mode_load_factor(mode: PerfMode) -> f64 {
    match mode {
        PerfMode::Throttled => 0.5,
        PerfMode::Low => 0.75,
        PerfMode::Normal => 1.0,
        PerfMode::High => 1.25,
        PerfMode::Highest => 1.5,
        PerfMode::FullSteam => 2.0,
    }
}

pub fn load_cap(class: DeviceClass, mode: PerfMode) -> f64 {
    (class.base_load_cap() * mode_load_factor(mode)).min(0.95)
}

pub fn physical_cores() -> Option<u32> {
    use windows::Win32::System::SystemInformation::{
        GetLogicalProcessorInformationEx, RelationProcessorCore,
        SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
    };
    let mut len = 0u32;
    // SAFETY: passing None queries the required buffer size into the valid stack u32 len.
    let _ = unsafe { GetLogicalProcessorInformationEx(RelationProcessorCore, None, &mut len) };
    if len == 0 {
        return None;
    }
    let mut buf = vec![0u8; len as usize];
    // SAFETY: buf has len writable heap bytes and len is a valid in/out byte length pointer.
    unsafe {
        GetLogicalProcessorInformationEx(
            RelationProcessorCore,
            Some(buf.as_mut_ptr().cast::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>()),
            &mut len,
        )
    }
    .ok()?;
    let mut cores = 0u32;
    let mut offset = 0usize;
    while offset + 8 <= len as usize {
        let rel = u32::from_ne_bytes(buf[offset..offset + 4].try_into().unwrap());
        let size = u32::from_ne_bytes(buf[offset + 4..offset + 8].try_into().unwrap()) as usize;
        if size == 0 {
            break;
        }
        if rel == RelationProcessorCore.0 as u32 {
            cores += 1;
        }
        offset += size;
    }
    (cores > 0).then_some(cores)
}

pub fn total_ram_mb() -> f64 {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut st = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: st is a valid stack MEMORYSTATUSEX with dwLength initialized to its exact size.
    if unsafe { GlobalMemoryStatusEx(&mut st) }.is_err() {
        return 0.0;
    }
    st.ullTotalPhys as f64 / (1024.0 * 1024.0)
}

pub fn ram_budget_mb(total_mb: f64) -> f64 {
    if total_mb <= 0.0 {
        return RAM_FLOOR_MB;
    }
    ((total_mb - RAM_RESERVE_MB) * RAM_SHARE).clamp(RAM_FLOOR_MB, RAM_CEIL_MB)
}

pub fn ram_budget_now_mb(total_mb: f64, available_mb: f64, worker_mb: f64) -> f64 {
    ram_budget_mb(total_mb).min(room_now_mb(total_mb, available_mb, worker_mb)).max(RAM_FLOOR_MB)
}

fn room_now_mb(total_mb: f64, available_mb: f64, worker_mb: f64) -> f64 {
    if available_mb <= 0.0 || total_mb <= 0.0 {
        return f64::INFINITY;
    }
    let headroom = HEADROOM_MIN_MB.max(total_mb * HEADROOM_SHARE);
    worker_mb.max(0.0) + available_mb - headroom
}

pub fn preset_memory_limit_mb(mode: PerfMode, lite: bool, total_mb: f64) -> f64 {
    plan_memory_limit_mb(mode, lite, 0, total_mb, 0.0, 0.0)
}

pub fn plan_memory_limit_mb(
    mode: PerfMode,
    lite: bool,
    own_mb: i32,
    total_mb: f64,
    available_mb: f64,
    worker_mb: f64,
) -> f64 {
    if own_mb > 0 {
        return f64::from(own_mb).min(room_now_mb(total_mb, available_mb, worker_mb)).max(RAM_FLOOR_MB);
    }
    let of_preset = match mode {
        PerfMode::Throttled | PerfMode::Low => 3072.0,
        PerfMode::Normal => 4096.0,
        PerfMode::High => 5120.0,
        PerfMode::Highest | PerfMode::FullSteam => 6144.0,
    };
    let ceiling = if lite { WORKER_SHARE_LITE_MB.min(of_preset) } else { of_preset };
    ram_budget_now_mb(total_mb, available_mb, worker_mb).min(ceiling)
}

#[derive(Debug, Clone, PartialEq)]
pub struct BalanceDevice {
    pub id: String,
    pub class: DeviceClass,
    pub load_cap: f64,
    pub dedicated_mb: f64,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BalanceOption {
    pub kind: String,
    pub device: String,
    pub precision: Option<String>,
    pub variant: String,
    pub class_rank: i32,
    pub device_ms: f64,
    pub host_cpu_ms: f64,
    pub ram_mb: f64,
    pub vram_mb: f64,
}

impl BalanceOption {
    pub fn accuracy(&self) -> i32 {
        self.class_rank * 10 + precision_rank(self.precision.as_deref())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct BalanceDemand {
    pub kind: String,
    pub runs_per_s: f64,
    pub max_ms: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PlanFit {
    Fits,
    Overloaded,
    OverMemory,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BalancePlan {
    pub picks: Vec<(String, usize)>,
    pub ram_mb: f64,
    pub loads: Vec<(String, f64)>,
    pub peak_load: f64,
    pub accuracy: i32,
    pub fit: PlanFit,
}

impl BalancePlan {
    pub fn pick(&self, kind: &str) -> Option<usize> {
        self.picks.iter().find(|(k, _)| k == kind).map(|(_, i)| *i)
    }

    pub fn diag_line(&self, options: &[BalanceOption], ram_budget_mb: f64) -> String {
        let picks: Vec<String> = self
            .picks
            .iter()
            .map(|(k, i)| {
                let o = &options[*i];
                format!(
                    "{k}={} {} {} {:.0}ms {:.0}MB",
                    o.variant,
                    o.precision.as_deref().unwrap_or("-"),
                    o.device,
                    o.device_ms,
                    o.ram_mb + o.vram_mb
                )
            })
            .collect();
        let loads: Vec<String> = self
            .loads
            .iter()
            .map(|(d, l)| format!("{d}={:.0}%", l * 100.0))
            .collect();
        format!(
            "balance {:?}: {} | ram {:.0}/{:.0} MB | load {} (peak {:.0}% of cap)",
            self.fit,
            picks.join(", "),
            self.ram_mb,
            ram_budget_mb,
            loads.join(" "),
            self.peak_load * 100.0
        )
    }
}

struct Eval {
    ram_mb: f64,
    vram_over_mb: f64,
    loads: Vec<f64>,
    peak: f64,
    cpu_load: f64,
    accuracy: i32,
    fit: PlanFit,
}

fn dominated(a: &BalanceOption, b: &BalanceOption) -> bool {
    a.device == b.device
        && b.accuracy() >= a.accuracy()
        && b.device_ms <= a.device_ms
        && b.host_cpu_ms <= a.host_cpu_ms
        && b.ram_mb <= a.ram_mb
        && b.vram_mb <= a.vram_mb
        && (b.accuracy() > a.accuracy()
            || b.device_ms < a.device_ms
            || b.host_cpu_ms < a.host_cpu_ms
            || b.ram_mb < a.ram_mb
            || b.vram_mb < a.vram_mb)
}

fn kind_choices(
    kind: &str,
    devices: &[BalanceDevice],
    options: &[BalanceOption],
) -> Vec<usize> {
    let mine: Vec<usize> = options
        .iter()
        .enumerate()
        .filter(|(_, o)| {
            o.kind == kind
                && o.device_ms > 0.0
                && devices.iter().any(|d| d.id == o.device)
        })
        .map(|(i, _)| i)
        .collect();
    let mut kept: Vec<usize> = mine
        .iter()
        .copied()
        .filter(|&i| !mine.iter().any(|&j| j != i && dominated(&options[i], &options[j])))
        .collect();
    kept.dedup_by(|a, b| options[*a] == options[*b]);
    kept
}

fn evaluate(
    combo: &[usize],
    demands: &[BalanceDemand],
    devices: &[BalanceDevice],
    options: &[BalanceOption],
    ram_budget_mb: f64,
) -> Eval {
    let mut busy = vec![0.0f64; devices.len()];
    let mut vram = vec![0.0f64; devices.len()];
    let mut ram = 0.0;
    let mut accuracy = 0;
    let mut late = false;
    let cpu = devices.iter().position(|d| d.class == DeviceClass::Cpu);
    for (demand, &i) in demands.iter().zip(combo) {
        let o = &options[i];
        let Some(d) = devices.iter().position(|d| d.id == o.device) else {
            continue;
        };
        busy[d] += o.device_ms * demand.runs_per_s / 1000.0;
        if devices[d].class != DeviceClass::Cpu
            && let Some(c) = cpu
        {
            busy[c] += o.host_cpu_ms * demand.runs_per_s / 1000.0;
        }
        if devices[d].class.uses_system_memory() {
            ram += o.ram_mb + o.vram_mb;
        } else {
            ram += o.ram_mb;
            vram[d] += o.vram_mb;
        }
        accuracy += o.accuracy();
        late |= o.device_ms > demand.max_ms;
    }
    let loads: Vec<f64> = busy
        .iter()
        .zip(devices)
        .map(|(b, d)| if d.load_cap > 0.0 { b / d.load_cap } else if *b > 0.0 { f64::INFINITY } else { 0.0 })
        .collect();
    let peak = loads.iter().copied().fold(0.0, f64::max);
    let cpu_load = cpu.map_or(0.0, |c| loads[c]);
    let vram_over_mb: f64 = vram
        .iter()
        .zip(devices)
        .map(|(v, d)| (v - d.dedicated_mb).max(0.0))
        .sum();
    let fit = if ram > ram_budget_mb || vram_over_mb > 0.0 {
        PlanFit::OverMemory
    } else if peak > 1.0 || late {
        PlanFit::Overloaded
    } else {
        PlanFit::Fits
    };
    Eval {
        ram_mb: ram,
        vram_over_mb,
        loads,
        peak,
        cpu_load,
        accuracy,
        fit,
    }
}

fn better(a: &Eval, b: &Eval) -> bool {
    use std::cmp::Ordering;
    if a.fit != b.fit {
        return a.fit < b.fit;
    }
    let ord = match a.fit {
        PlanFit::Fits => b
            .accuracy
            .cmp(&a.accuracy)
            .then_with(|| a.cpu_load.total_cmp(&b.cpu_load))
            .then_with(|| a.peak.total_cmp(&b.peak))
            .then_with(|| a.ram_mb.total_cmp(&b.ram_mb)),
        PlanFit::Overloaded => a
            .peak
            .total_cmp(&b.peak)
            .then_with(|| b.accuracy.cmp(&a.accuracy))
            .then_with(|| a.ram_mb.total_cmp(&b.ram_mb)),
        PlanFit::OverMemory => (a.ram_mb + a.vram_over_mb)
            .total_cmp(&(b.ram_mb + b.vram_over_mb))
            .then_with(|| a.peak.total_cmp(&b.peak))
            .then_with(|| b.accuracy.cmp(&a.accuracy)),
    };
    ord == Ordering::Less
}

pub fn solve(
    devices: &[BalanceDevice],
    demands: &[BalanceDemand],
    options: &[BalanceOption],
    ram_budget_mb: f64,
) -> Option<BalancePlan> {
    let mut kinds: Vec<&BalanceDemand> = Vec::new();
    let mut choices: Vec<Vec<usize>> = Vec::new();
    for d in demands {
        let c = kind_choices(&d.kind, devices, options);
        if !c.is_empty() && !kinds.iter().any(|k| k.kind == d.kind) {
            kinds.push(d);
            choices.push(c);
        }
    }
    if kinds.is_empty() {
        return None;
    }
    while choices.iter().map(Vec::len).product::<usize>() > MAX_COMBINATIONS {
        let widest = (0..choices.len()).max_by_key(|&k| choices[k].len())?;
        let drop = choices[widest]
            .iter()
            .enumerate()
            .min_by(|a, b| {
                let (x, y) = (&options[*a.1], &options[*b.1]);
                x.accuracy()
                    .cmp(&y.accuracy())
                    .then_with(|| y.device_ms.total_cmp(&x.device_ms))
            })
            .map(|(i, _)| i)?;
        choices[widest].remove(drop);
    }
    let demands_in_order: Vec<BalanceDemand> = kinds.iter().map(|d| (*d).clone()).collect();
    let mut idx = vec![0usize; choices.len()];
    let mut combo: Vec<usize> = choices.iter().map(|c| c[0]).collect();
    let mut best: Option<(Vec<usize>, Eval)> = None;
    loop {
        let e = evaluate(&combo, &demands_in_order, devices, options, ram_budget_mb);
        if best.as_ref().is_none_or(|(_, b)| better(&e, b)) {
            best = Some((combo.clone(), e));
        }
        let mut k = 0;
        loop {
            if k == idx.len() {
                let (combo, e) = best?;
                return Some(BalancePlan {
                    picks: kinds.iter().map(|d| d.kind.clone()).zip(combo).collect(),
                    ram_mb: e.ram_mb,
                    loads: devices.iter().map(|d| d.id.clone()).zip(e.loads).collect(),
                    peak_load: e.peak,
                    accuracy: e.accuracy,
                    fit: e.fit,
                });
            }
            idx[k] += 1;
            if idx[k] < choices[k].len() {
                combo[k] = choices[k][idx[k]];
                break;
            }
            idx[k] = 0;
            combo[k] = choices[k][0];
            k += 1;
        }
    }
}
