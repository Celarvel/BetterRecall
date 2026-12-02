// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! CPU topology for thread counts (0.4.4). Intel hybrid CPUs have efficiency cores; AMD and older
//! Intel CPUs do not, so nothing in the worker may assume them.

use std::sync::OnceLock;

use windows::Win32::System::SystemInformation::{
    GetSystemCpuSetInformation, SYSTEM_CPU_SET_INFORMATION,
};

/// Logical processors and their efficiency classes, from `GetSystemCpuSetInformation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuTopology {
    /// Logical processors.
    pub logical: usize,
    /// Logical processors in the lowest efficiency class (the efficiency cores) on a hybrid CPU;
    /// 0 on a uniform one.
    pub efficiency: usize,
    /// Distinct efficiency classes: more than one means a hybrid CPU.
    pub classes: usize,
}

impl CpuTopology {
    /// From the `EfficiencyClass` of each logical processor. An empty list (probe failed) gives a
    /// uniform CPU with `fallback_logical` processors. Pure.
    pub fn from_classes(classes: &[u8], fallback_logical: usize) -> Self {
        if classes.is_empty() {
            return Self {
                logical: fallback_logical.max(1),
                efficiency: 0,
                classes: 1,
            };
        }
        let mut distinct: Vec<u8> = classes.to_vec();
        distinct.sort_unstable();
        distinct.dedup();
        let efficiency = if distinct.len() > 1 {
            classes.iter().filter(|&&c| c == distinct[0]).count()
        } else {
            0
        };
        Self {
            logical: classes.len(),
            efficiency,
            classes: distinct.len(),
        }
    }

    pub fn hybrid(&self) -> bool {
        self.classes > 1
    }

    /// Threads for one background inference session (OpenVINO CPU `INFERENCE_NUM_THREADS`, ONNX
    /// Runtime intra-op threads). Hybrid: every efficiency core when there are at least two
    /// (0.4.4-beta.hotfix1 user rule; 0.4.4-beta used at most 4), else a quarter of the logical
    /// processors, 2 to 4 (OpenVINO keeps the work on the efficiency cores by core type, never by
    /// affinity). Uniform: a quarter of the logical processors, at least 2; EcoQoS keeps it in the
    /// background. Pure.
    pub fn background_threads(&self) -> usize {
        let logical = self.logical.max(1);
        let quarter = logical / 4;
        if self.hybrid() {
            if self.efficiency >= 2 {
                self.efficiency
            } else {
                quarter.clamp(2, 4)
            }
        } else {
            quarter.max(2)
        }
    }

    /// The start line: `cpu: hybrid|uniform, N logical, M efficiency`.
    pub fn log_line(&self) -> String {
        format!(
            "cpu: {}, {} logical, {} efficiency",
            if self.hybrid() { "hybrid" } else { "uniform" },
            self.logical,
            self.efficiency
        )
    }

    /// Probes this PC once per process.
    pub fn current() -> &'static Self {
        static TOPOLOGY: OnceLock<CpuTopology> = OnceLock::new();
        TOPOLOGY.get_or_init(Self::probe)
    }

    /// `GetSystemCpuSetInformation`; falls back to a uniform CPU of `available_parallelism`.
    pub fn probe() -> Self {
        let fallback = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        Self::from_classes(&efficiency_classes(), fallback)
    }
}

/// `EfficiencyClass` of every CPU set (one per logical processor), or empty when the call fails.
fn efficiency_classes() -> Vec<u8> {
    let mut len = 0u32;
    // First call sizes the buffer (fails with ERROR_INSUFFICIENT_BUFFER).
    let _ = unsafe { GetSystemCpuSetInformation(None, 0, &mut len, None, None) };
    if len == 0 {
        return Vec::new();
    }
    // u64 storage keeps the records (which hold a u64) aligned.
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    let ok = unsafe {
        GetSystemCpuSetInformation(
            Some(buf.as_mut_ptr().cast::<SYSTEM_CPU_SET_INFORMATION>()),
            len,
            &mut len,
            None,
            None,
        )
    };
    if !ok.as_bool() {
        return Vec::new();
    }
    let bytes = len as usize;
    let base = buf.as_ptr().cast::<u8>();
    let mut out = Vec::new();
    let mut offset = 0usize;
    // Records are variable sized; each starts with its Size and Type (0 = CpuSetInformation).
    while offset + 8 <= bytes {
        let size = unsafe { base.add(offset).cast::<u32>().read_unaligned() } as usize;
        let kind = unsafe { base.add(offset + 4).cast::<u32>().read_unaligned() };
        if size == 0 || offset + size > bytes {
            break;
        }
        if kind == 0 && size >= std::mem::size_of::<SYSTEM_CPU_SET_INFORMATION>() {
            let rec = unsafe {
                base.add(offset)
                    .cast::<SYSTEM_CPU_SET_INFORMATION>()
                    .read_unaligned()
            };
            out.push(unsafe { rec.Anonymous.CpuSet.EfficiencyClass });
        }
        offset += size;
    }
    out
}
