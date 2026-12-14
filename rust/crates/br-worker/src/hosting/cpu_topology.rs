// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! CPU topology for thread counts (0.4.4).

use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use br_contracts::{CpuThreadsBench, DataPaths};
use windows::Win32::System::SystemInformation::{
    GetSystemCpuSetInformation, SYSTEM_CPU_SET_INFORMATION,
};

static SESSION_THREADS: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadSource {
    Setting,
    AutoHybrid,
    AutoBench,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuTopology {
    pub logical: usize,
    pub efficiency: usize,
    pub classes: usize,
}

impl CpuTopology {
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

    pub fn session_threads(&self) -> usize {
        match SESSION_THREADS.load(Ordering::Relaxed) {
            0 => self.background_threads(),
            n => n,
        }
    }

    pub fn ecore_only(&self) -> bool {
        self.ecore_only_with(self.session_threads())
    }

    pub fn ecore_only_with(&self, threads: usize) -> bool {
        self.hybrid() && (threads <= self.efficiency || threads == self.background_threads())
    }

    pub fn set_session_threads(n: usize) {
        SESSION_THREADS.store(n, Ordering::Relaxed);
    }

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

    pub fn log_line(&self) -> String {
        format!(
            "cpu: {}, {} logical, {} efficiency",
            if self.hybrid() { "hybrid" } else { "uniform" },
            self.logical,
            self.efficiency
        )
    }

    pub fn current() -> &'static Self {
        static TOPOLOGY: OnceLock<CpuTopology> = OnceLock::new();
        TOPOLOGY.get_or_init(Self::probe)
    }

    pub fn probe() -> Self {
        let fallback = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        Self::from_classes(&efficiency_classes(), fallback)
    }
}

pub fn read_bench(home: &Path) -> Option<CpuThreadsBench> {
    let text = std::fs::read_to_string(DataPaths::cpu_threads_cache(home)).ok()?;
    serde_json::from_str(&text).ok()
}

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

fn efficiency_classes() -> Vec<u8> {
    let mut len = 0u32;
    // SAFETY: passing None with length 0 queries the required byte size into len.
    let _ = unsafe { GetSystemCpuSetInformation(None, 0, &mut len, None, None) };
    if len == 0 {
        return Vec::new();
    }
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: buf is 8-byte aligned and at least len bytes long for GetSystemCpuSetInformation.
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
    while offset + 8 <= bytes {
        // SAFETY: offset + 8 <= bytes <= buf byte length, so reading the leading u32 size is in bounds.
        let size = unsafe { base.add(offset).cast::<u32>().read_unaligned() } as usize;
        // SAFETY: offset + 8 <= bytes <= buf byte length, so reading the u32 type at offset + 4 is in bounds.
        let kind = unsafe { base.add(offset + 4).cast::<u32>().read_unaligned() };
        if size == 0 || offset + size > bytes {
            break;
        }
        if kind == 0 && size >= std::mem::size_of::<SYSTEM_CPU_SET_INFORMATION>() {
            // SAFETY: offset + size <= bytes and size covers SYSTEM_CPU_SET_INFORMATION, read unaligned.
            let rec = unsafe {
                base.add(offset)
                    .cast::<SYSTEM_CPU_SET_INFORMATION>()
                    .read_unaligned()
            };
            // SAFETY: kind == 0 identifies CpuSetInformation, so the CpuSet union variant is active.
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
        let _why = br_testwhy::why!("documented: performance mode ThreadsRule maps Auto, AutoHalf, AutoDouble, HalfLogical, and AllButOne to thread counts (agents.md 3.3, 3.10)");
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
