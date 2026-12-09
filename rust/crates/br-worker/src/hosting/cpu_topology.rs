// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! CPU topology for thread counts (0.4.4). Intel hybrid CPUs have efficiency cores; AMD and older
//! Intel CPUs do not, so nothing in the worker may assume them.

use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use br_contracts::{CpuThreadsBench, DataPaths};
use windows::Win32::System::SystemInformation::{
    GetSystemCpuSetInformation, SYSTEM_CPU_SET_INFORMATION,
};

/// Threads chosen at worker start ([`CpuTopology::set_session_threads`]); 0 until then.
static SESSION_THREADS: AtomicUsize = AtomicUsize::new(0);

/// Why a thread count was chosen (the `cpu threads:` log line).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadSource {
    /// `inference.cpuThreads` set by the user.
    Setting,
    /// Auto on a hybrid CPU: the efficiency cores.
    AutoHybrid,
    /// Auto on a uniform CPU with a benchmark result.
    AutoBench,
    /// Auto on a uniform CPU before a benchmark: a quarter of the logical processors.
    AutoDefault,
}

impl ThreadSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Setting => "setting",
            Self::AutoHybrid => "auto-hybrid",
            Self::AutoBench => "auto-bench",
            Self::AutoDefault => "auto-default",
        }
    }
}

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

    /// Threads for `inference.cpuThreads` (0.4.5). A user value (1 or more) wins on any CPU,
    /// capped at the logical processors. Auto: [`Self::background_threads`] on a hybrid CPU; on a
    /// uniform one the benchmark's pick when there is one (1..=logical), else
    /// [`Self::background_threads`]. Pure.
    pub fn resolve_threads(&self, setting: i32, bench: Option<usize>) -> (usize, ThreadSource) {
        let logical = self.logical.max(1);
        if setting > 0 {
            return ((setting as usize).min(logical), ThreadSource::Setting);
        }
        if self.hybrid() {
            return (self.background_threads(), ThreadSource::AutoHybrid);
        }
        match bench.filter(|n| (1..=logical).contains(n)) {
            Some(n) => (n, ThreadSource::AutoBench),
            None => (self.background_threads(), ThreadSource::AutoDefault),
        }
    }

    /// Threads background sessions get now: the count set at worker start
    /// ([`Self::set_session_threads`]), else [`Self::background_threads`].
    pub fn session_threads(&self) -> usize {
        match SESSION_THREADS.load(Ordering::Relaxed) {
            0 => self.background_threads(),
            n => n,
        }
    }

    /// OpenVINO `SCHEDULING_CORE_TYPE` `ECORE_ONLY`: on a hybrid CPU, unless the user's
    /// `inference.cpuThreads` asks for more threads than there are efficiency cores (0.4.5).
    pub fn ecore_only(&self) -> bool {
        self.ecore_only_with(self.session_threads())
    }

    /// [`Self::ecore_only`] for a given thread count. Pure.
    pub fn ecore_only_with(&self, threads: usize) -> bool {
        self.hybrid() && (threads <= self.efficiency || threads == self.background_threads())
    }

    /// Sets the thread count for sessions created from now on (0 goes back to the topology rule).
    pub fn set_session_threads(n: usize) {
        SESSION_THREADS.store(n, Ordering::Relaxed);
    }

    /// The thread line: `cpu threads: N (setting|auto-hybrid|auto-bench|auto-default)`.
    pub fn threads_log_line(threads: usize, source: ThreadSource) -> String {
        format!("cpu threads: {threads} ({})", source.as_str())
    }

    pub fn apply_setting(setting: i32, home: &Path) -> (usize, ThreadSource) {
        Self::apply_setting_with_rule(setting, br_contracts::ThreadsRule::Auto, home)
    }

    pub fn apply_setting_with_rule(
        setting: i32,
        rule: br_contracts::ThreadsRule,
        home: &Path,
    ) -> (usize, ThreadSource) {
        let cpu = Self::current();
        let bench = if setting > 0 || cpu.hybrid() {
            None
        } else {
            read_bench(home).and_then(|b| b.recommended_for(cpu.logical))
        };
        let (auto_n, source) = cpu.resolve_threads(setting, bench);
        let n = if setting > 0 {
            auto_n
        } else {
            br_contracts::performance::threads(rule, auto_n, cpu.logical)
        };
        Self::set_session_threads(n);
        crate::hosting::Log::info(&Self::threads_log_line(n, source));
        (n, source)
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

/// The stored CPU thread benchmark (`cache\cpu-threads.json`), or `None` when missing or unreadable.
pub fn read_bench(home: &Path) -> Option<CpuThreadsBench> {
    let text = std::fs::read_to_string(DataPaths::cpu_threads_cache(home)).ok()?;
    serde_json::from_str(&text).ok()
}

/// Stores the CPU thread benchmark for the next worker start (temp file, then replace).
pub fn write_bench(home: &Path, bench: &CpuThreadsBench) -> std::io::Result<()> {
    let path = DataPaths::cpu_threads_cache(home);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let json = serde_json::to_string(bench).map_err(std::io::Error::other)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, &path)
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

#[cfg(test)]
mod tests {
    use br_contracts::{ThreadsRule, performance};

    #[test]
    fn threads_rule_maps_auto() {
        assert_eq!(1, performance::threads(ThreadsRule::One, 4, 16));
        assert_eq!(2, performance::threads(ThreadsRule::AutoHalf, 4, 16));
        assert_eq!(1, performance::threads(ThreadsRule::AutoHalf, 1, 16));
        assert_eq!(4, performance::threads(ThreadsRule::Auto, 4, 16));
        assert_eq!(8, performance::threads(ThreadsRule::AutoDouble, 4, 16));
        assert_eq!(8, performance::threads(ThreadsRule::AutoDouble, 6, 16));
        assert_eq!(8, performance::threads(ThreadsRule::HalfLogical, 4, 16));
        assert_eq!(15, performance::threads(ThreadsRule::AllButOne, 4, 16));
        assert_eq!(1, performance::threads(ThreadsRule::AllButOne, 1, 1));
    }
}
