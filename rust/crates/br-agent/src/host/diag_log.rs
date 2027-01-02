// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! 0.4.4 item 7: diagnostic lines in the agent log.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;
use std::time::{Duration, Instant};

use br_contracts::Settings;
use br_contracts::usage::{MemoryReport, ProcMem};
use serde_json::Value;

const HIDDEN_KEYS: [&str; 11] = [
    "endpoint",
    "localCheckedModel",
    "exportDir",
    "modelDir",
    "pipeName",
    "denyProcesses",
    "denyPathPrefixes",
    "denyTitlePatterns",
    "allowClients",
    "apiKey",
    "proxy",
];

// PRIVACY: Hide secrets, API keys, paths, endpoints, and deny-list contents from diagnostic log output.
fn hidden(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    HIDDEN_KEYS.iter().any(|h| h.eq_ignore_ascii_case(key))
        || k.contains("password")
        || k.contains("secret")
        || k.contains("token")
        || k.ends_with("path")
        || k.ends_with("dir")
        || k.ends_with("url")
}

fn render(key: &str, v: &Value) -> String {
    match v {
        Value::Array(a) => format!("{} items", a.len()),
        Value::Object(o) => format!("{} entries", o.len()),
        Value::String(s) if hidden(key) || s.contains("://") => {
            if s.is_empty() { "empty".into() } else { "set".into() }
        }
        Value::String(s) => {
            let s: String = s.chars().take(64).collect();
            if s.contains(' ') || s.is_empty() { format!("\"{s}\"") } else { s }
        }
        Value::Null => "null".into(),
        other => other.to_string(),
    }
}

pub fn flatten(s: &Settings) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Ok(Value::Object(top)) = serde_json::to_value(s) else {
        return out;
    };
    for (section, v) in top {
        match v {
            Value::Object(fields) => {
                for (k, fv) in fields {
                    let shown = if hidden(&k) && !matches!(fv, Value::String(_)) {
                        match &fv {
                            Value::Array(a) => format!("{} items", a.len()),
                            Value::Null => "null".into(),
                            _ => "set".into(),
                        }
                    } else {
                        render(&k, &fv)
                    };
                    out.insert(format!("{section}.{k}"), shown);
                }
            }
            other => {
                out.insert(section.clone(), render(&section, &other));
            }
        }
    }
    out
}

pub fn performance_lines(
    stored: &Settings,
    effective: &Settings,
    ctx: &br_contracts::PerfContext,
) -> Vec<String> {
    br_contracts::performance::sources(stored, effective, ctx)
        .into_iter()
        .map(|(k, v, src)| format!("  {k}={v} ({})", src.diag_label()))
        .collect()
}

pub fn config_lines(s: &Settings) -> Vec<String> {
    config_lines_with(
        s,
        br_integrity::is_release_build(),
        br_contracts::developer::active(s),
    )
}

pub fn config_lines_with(s: &Settings, release_build: bool, dev_active: bool) -> Vec<String> {
    let eff_fake = if release_build {
        dev_active && s.inference.fake
    } else {
        s.inference.fake
    };
    let dev_mode = dev_active;
    let mut by_section: BTreeMap<String, String> = BTreeMap::new();
    for (key, value) in flatten(s) {
        let (section, field) = key.split_once('.').unwrap_or(("settings", key.as_str()));
        let line = by_section.entry(section.to_string()).or_default();
        if !line.is_empty() {
            line.push(' ');
        }
        if key == "inference.fake" {
            let dev_label = if dev_mode {
                "developer mode on"
            } else {
                "developer mode off"
            };
            let _ = write!(line, "{field}={eff_fake} ({dev_label})");
        } else if key == "security.requireUnlock" && dev_active && s.security.require_unlock {
            let _ = write!(line, "{field}={value} (off: Developer Mode)");
        } else {
            let _ = write!(line, "{field}={value}");
        }
    }
    by_section
        .into_iter()
        .map(|(section, fields)| format!("diag config {section}: {fields}"))
        .collect()
}

pub fn config_changes(old: &Settings, new: &Settings) -> Vec<String> {
    let a = flatten(old);
    let b = flatten(new);
    let mut out = Vec::new();
    for (k, nv) in &b {
        match a.get(k) {
            Some(ov) if ov == nv => {}
            Some(ov) => out.push(format!("diag config changed: {k} {ov} -> {nv}")),
            None => out.push(format!("diag config changed: {k} (new) -> {nv}")),
        }
    }
    for k in a.keys() {
        if !b.contains_key(k) {
            out.push(format!("diag config changed: {k} removed"));
        }
    }
    out
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ResourceSample {
    pub agent_private_mb: u64,
    pub agent_cpu_pct: f64,
    pub memory_load_pct: u32,
    pub data_free_gb: Option<f64>,
    pub worker_ws_mb: Option<u64>,
    pub worker_private_mb: Option<u64>,
    pub worker_device_mb: Option<u64>,
    pub ui_private_mb: Option<u64>,
}

impl ResourceSample {
    pub fn worker_gate_mb(&self) -> Option<u64> {
        self.worker_private_mb
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResourceLimits {
    pub agent_private_mb: u64,
    pub agent_cpu_pct: f64,
    pub memory_load_pct: u32,
    pub data_free_gb: f64,
    pub worker_mb: u64,
}

impl ResourceLimits {
    pub fn from_settings(s: &Settings) -> Self {
        Self {
            agent_private_mb: 1024,
            agent_cpu_pct: 25.0,
            memory_load_pct: 90,
            data_free_gb: f64::from(s.storage.min_free_gb.max(1)),
            worker_mb: Self::worker_mb_for(&s.inference.edition),
        }
    }

    pub fn worker_mb_for(edition: &str) -> u64 {
        Self::worker_mb_on(edition, br_contracts::hw_balance::total_ram_mb())
    }

    pub fn worker_mb_on(edition: &str, total_ram_mb: f64) -> u64 {
        if edition.eq_ignore_ascii_case("lite") {
            1280
        } else {
            (br_contracts::hw_balance::ram_budget_mb(total_ram_mb) + 512.0).round() as u64
        }
    }
}

#[derive(Default)]
pub struct ResourceMonitor {
    over: BTreeMap<&'static str, Instant>,
    last_memory_line: Option<Instant>,
    worker_over_samples: u32,
}

impl ResourceMonitor {
    pub const REPEAT: Duration = Duration::from_secs(15 * 60);
    pub const MEMORY_LINE_EVERY: Duration = Duration::from_secs(10 * 60);
    pub const WORKER_OVER_SAMPLES: u32 = 2;

    pub fn memory_line(&mut self, m: &MemoryReport, now: Instant) -> Option<String> {
        if self
            .last_memory_line
            .is_some_and(|t| now.duration_since(t) < Self::MEMORY_LINE_EVERY)
        {
            return None;
        }
        self.last_memory_line = Some(now);
        Some(memory_line(m))
    }

    pub fn check(&mut self, r: ResourceSample, l: ResourceLimits, now: Instant) -> Vec<String> {
        let worker = r.worker_gate_mb();
        let worker_over = worker.is_some_and(|w| w > l.worker_mb);
        self.worker_over_samples = if worker_over {
            self.worker_over_samples.saturating_add(1)
        } else {
            0
        };
        let worker_reported = self.over.contains_key("worker memory");
        let worker_over = worker_over
            && (worker_reported || self.worker_over_samples >= Self::WORKER_OVER_SAMPLES);
        let checks: [(&'static str, bool, String); 5] = [
            (
                "agent memory",
                r.agent_private_mb > l.agent_private_mb,
                format!("{} MB private (limit {} MB)", r.agent_private_mb, l.agent_private_mb),
            ),
            (
                "worker memory",
                worker_over,
                format!(
                    "{} MB private (ws {} MB, device {} MB; limit {} MB)",
                    worker.unwrap_or(0),
                    r.worker_ws_mb.unwrap_or(0),
                    r.worker_device_mb.unwrap_or(0),
                    l.worker_mb
                ),
            ),
            (
                "agent CPU",
                r.agent_cpu_pct > l.agent_cpu_pct,
                format!("{:.1}% of one core over 60 s (limit {:.0}%)", r.agent_cpu_pct, l.agent_cpu_pct),
            ),
            (
                "system memory",
                r.memory_load_pct > l.memory_load_pct,
                format!("{}% in use (limit {}%)", r.memory_load_pct, l.memory_load_pct),
            ),
            (
                "free space",
                r.data_free_gb.is_some_and(|f| f < l.data_free_gb),
                format!(
                    "{:.1} GB free on the data drive (limit {:.0} GB)",
                    r.data_free_gb.unwrap_or(0.0),
                    l.data_free_gb
                ),
            ),
        ];
        let mut out = Vec::new();
        for (name, is_over, detail) in checks {
            match (is_over, self.over.get(name).copied()) {
                (true, None) => {
                    self.over.insert(name, now);
                    out.push(format!("diag over limit: {name}: {detail}"));
                }
                (true, Some(last)) if now.duration_since(last) >= Self::REPEAT => {
                    self.over.insert(name, now);
                    out.push(format!("diag still over limit: {name}: {detail}"));
                }
                (false, Some(_)) => {
                    self.over.remove(name);
                    out.push(format!("diag back under limit: {name}: {detail}"));
                }
                _ => {}
            }
        }
        out
    }
}

pub fn memory_report(worker_pid: Option<u32>, ui_pids: &[u32]) -> MemoryReport {
    let ui = ui_pids
        .iter()
        .filter(|&&p| p != 0)
        .map(|&p| ProcMem::sample(p))
        .reduce(ProcMem::add);
    MemoryReport {
        agent: ProcMem::sample(std::process::id()),
        worker: worker_pid.filter(|&p| p != 0).map(ProcMem::sample),
        ui,
        sampled_utc: Some(chrono::Utc::now()),
    }
}

pub fn memory_line(m: &MemoryReport) -> String {
    let opt = |p: &Option<ProcMem>| p.as_ref().map_or_else(|| "not running".to_string(), ProcMem::short);
    format!(
        "diag memory: agent {}; worker {}; ui {}",
        m.agent.short(),
        opt(&m.worker),
        opt(&m.ui)
    )
}

const SHORTEST_CPU_SAMPLE: std::time::Duration = std::time::Duration::from_secs(10);

pub fn sample(
    home: &Path,
    last_cpu: &mut Option<(u64, Instant)>,
    mem: &MemoryReport,
) -> ResourceSample {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let (_, private_mb) = crate::host::diagnostics::process_memory_mb();
    let cpu_now = crate::host::diagnostics::process_cpu_100ns();
    let now = Instant::now();
    let too_short = last_cpu.is_some_and(|(_, t0)| now.duration_since(t0) < SHORTEST_CPU_SAMPLE);
    let cpu_pct = match if too_short { None } else { last_cpu.replace((cpu_now, now)) } {
        Some((cpu0, t0)) => {
            let wall_ms = now.duration_since(t0).as_secs_f64() * 1000.0;
            let cpu_ms = cpu_now.saturating_sub(cpu0) as f64 / 10_000.0;
            if wall_ms > 0.0 { cpu_ms / wall_ms * 100.0 } else { 0.0 }
        }
        None => 0.0,
    };
    let mut sys_mem = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: sys_mem is a valid writable MEMORYSTATUSEX with dwLength initialized to size_of::<MEMORYSTATUSEX>().
    let load = if unsafe { GlobalMemoryStatusEx(&mut sys_mem) }.is_ok() {
        sys_mem.dwMemoryLoad
    } else {
        0
    };
    let free = crate::host::storage_guard::StorageGuard::free_bytes_of(home)
        .map(|b| b as f64 / 1_000_000_000.0);
    let mb = |v: i64| v.max(0) as u64;
    ResourceSample {
        agent_private_mb: private_mb as u64,
        agent_cpu_pct: cpu_pct,
        memory_load_pct: load,
        data_free_gb: free,
        worker_ws_mb: mem.worker.map(|w| mb(w.ws_mb)),
        worker_private_mb: mem.worker.map(|w| mb(w.private_mb)),
        worker_device_mb: mem.worker.map(|w| mb(w.gpu_shared_mb) + mb(w.npu_mb)),
        ui_private_mb: mem.ui.map(|u| mb(u.private_mb)),
    }
}

pub fn system_line(home: &Path, version: &str) -> String {
    let hw = crate::host::hardware_probe::HardwareProbe::collect(&[]);
    let gpus: Vec<String> = hw
        .gpus
        .iter()
        .map(|g| serde_json::to_string(g).unwrap_or_default())
        .collect();
    let npu = hw
        .npu
        .as_ref()
        .map(|n| serde_json::to_string(n).unwrap_or_default())
        .unwrap_or_else(|| "none".into());
    let free = crate::host::storage_guard::StorageGuard::free_bytes_of(home)
        .map(|b| format!("{:.1} GB free", b as f64 / 1_000_000_000.0))
        .unwrap_or_else(|| "free space unknown".into());
    format!(
        "diag system: BetterRecall {version}; {}; build {}; CPU {} ({} cores, {} threads); RAM {} MB; battery {}; GPUs [{}]; NPU {}; data drive {free}",
        hw.os,
        br_core::win32::windows_build(),
        hw.cpu,
        hw.cores,
        hw.threads,
        hw.ram_mb,
        if hw.has_battery { "yes" } else { "no" },
        gpus.join(", "),
        npu,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_lines_cover_every_section_and_hide_lists_and_paths() {
        let _why = br_testwhy::why!("PRIVACY: diag config lines must cover every section while hiding deny-list contents and export paths as counts or set/empty (agents.md 3.2)");
        let mut s = Settings::default();
        s.privacy.deny_processes = vec!["secret-app.exe".into(), "b.exe".into()];
        s.replay.export_dir = r"C:\Users\someone\Videos".into();
        let lines = config_lines(&s);
        let all = lines.join("\n");
        assert!(all.contains("diag config capture: "));
        assert!(all.contains("diag config security: "));
        assert!(all.contains("denyProcesses=2 items"), "{all}");
        assert!(all.contains("exportDir=set"), "{all}");
        assert!(!all.contains("secret-app"));
        assert!(!all.contains("someone"));
        s.ai.local_checked_model = "some-model http://192.168.1.20:1234".into();
        s.integrations.home_assistant_url = "http://192.168.1.21:8123".into();
        let all = config_lines(&s).join("\n");
        assert!(!all.contains("192.168"), "sweep 26 B3: the exported logs had the address of the Local AI and of Home Assistant: {all}");
        let sections = serde_json::to_value(&s).unwrap().as_object().unwrap().len();
        assert_eq!(sections, lines.len());
    }

    #[test]
    fn config_lines_log_effective_fake_inference_and_developer_mode() {
        let _why = br_testwhy::why!("documented: release builds ignore inference.fake without active Developer Mode + HKLM flag and log the effective state (f810c62, e5dd349, agents.md 3.2)");
        let mut s = Settings::default();
        let inf_line = |s: &Settings, release: bool| {
            config_lines_with(s, release, s.developer.mode)
                .into_iter()
                .find(|l| l.starts_with("diag config inference: "))
                .expect("inference line")
        };

        assert!(inf_line(&s, true).contains("fake=false (developer mode off)"));
        assert!(inf_line(&s, false).contains("fake=false (developer mode off)"));

        s.inference.fake = true;
        assert!(inf_line(&s, true).contains("fake=false (developer mode off)"));
        assert!(inf_line(&s, false).contains("fake=true (developer mode off)"));

        s.developer.mode = true;
        assert!(inf_line(&s, true).contains("fake=true (developer mode on)"));
        assert!(inf_line(&s, false).contains("fake=true (developer mode on)"));

        let no_flag = |s: &Settings, release: bool| {
            config_lines_with(s, release, false)
                .into_iter()
                .find(|l| l.starts_with("diag config inference: "))
                .expect("inference line")
        };
        assert!(no_flag(&s, true).contains("fake=false (developer mode off)"));
        assert!(no_flag(&s, false).contains("fake=true (developer mode off)"));

        s.inference.fake = false;
        assert!(inf_line(&s, true).contains("fake=false (developer mode on)"));
        assert!(inf_line(&s, false).contains("fake=false (developer mode on)"));
    }

    #[test]
    fn config_lines_mark_require_unlock_off_in_developer_mode() {
        let _why = br_testwhy::why!("0.4.6 S1 (e5dd349): diagnostics must mark security.requireUnlock as effectively off while Developer Mode is active");
        let mut s = Settings::default();
        s.security.require_unlock = true;
        let sec_line = |s: &Settings, active: bool| {
            config_lines_with(s, true, active)
                .into_iter()
                .find(|l| l.starts_with("diag config security: "))
                .expect("security line")
        };
        let on = sec_line(&s, true);
        assert!(on.contains("requireUnlock=true (off: Developer Mode)"), "{on}");
        let off = sec_line(&s, false);
        assert!(off.contains("requireUnlock=true"), "{off}");
        assert!(!off.contains("(off: Developer Mode)"), "{off}");
        s.security.require_unlock = false;
        let stored_off = sec_line(&s, true);
        assert!(stored_off.contains("requireUnlock=false"), "{stored_off}");
        assert!(!stored_off.contains("(off: Developer Mode)"), "{stored_off}");
    }

    #[test]
    fn config_changes_name_each_changed_key() {
        let _why = br_testwhy::why!("PRIVACY: diag config changed lines must name changed keys without leaking deny-list entries (agents.md 3.2)");
        let old = Settings::default();
        let mut new = old.clone();
        new.replay.enabled = !old.replay.enabled;
        new.privacy.deny_processes.push("x.exe".into());
        let ch = config_changes(&old, &new);
        assert_eq!(2, ch.len(), "{ch:?}");
        assert!(ch.iter().any(|l| l.starts_with("diag config changed: replay.enabled ")));
        assert!(ch.iter().any(|l| l.contains("privacy.denyProcesses") && !l.contains("x.exe")));
        assert!(config_changes(&old, &old).is_empty());
    }

    #[test]
    fn resource_monitor_logs_crossings_once_and_repeats_after_15_minutes() {
        let _why = br_testwhy::why!("documented: ResourceMonitor logs over-limit crossings once, repeats every 15 min, and logs recovery under limit (agents.md 3.2)");
        let l = ResourceLimits {
            agent_private_mb: 1024,
            agent_cpu_pct: 25.0,
            memory_load_pct: 90,
            data_free_gb: 5.0,
            worker_mb: 3072,
        };
        let ok = ResourceSample {
            agent_private_mb: 300,
            agent_cpu_pct: 2.0,
            memory_load_pct: 50,
            data_free_gb: Some(100.0),
            ..Default::default()
        };
        let mut m = ResourceMonitor::default();
        let t0 = Instant::now();
        assert!(m.check(ok, l, t0).is_empty());
        let hot = ResourceSample {
            agent_private_mb: 2000,
            data_free_gb: Some(1.0),
            ..ok
        };
        let first = m.check(hot, l, t0 + Duration::from_secs(60));
        assert_eq!(2, first.len(), "{first:?}");
        assert!(first[0].starts_with("diag over limit: agent memory: 2000 MB"));
        assert!(first[1].starts_with("diag over limit: free space: 1.0 GB"));
        assert!(m.check(hot, l, t0 + Duration::from_secs(120)).is_empty());
        let again = m.check(hot, l, t0 + Duration::from_secs(60) + ResourceMonitor::REPEAT);
        assert_eq!(2, again.len());
        assert!(again[0].starts_with("diag still over limit: agent memory"));
        let back = m.check(ok, l, t0 + Duration::from_secs(2000));
        assert_eq!(2, back.len());
        assert!(back.iter().all(|b| b.starts_with("diag back under limit: ")));
        let unknown = ResourceSample { data_free_gb: None, ..ok };
        assert!(m.check(unknown, l, t0 + Duration::from_secs(3000)).is_empty());
    }

    #[test]
    fn resource_monitor_warns_on_worker_memory() {
        let _why = br_testwhy::why!("29ea0a0 / 7cde3b5 / 97e89a6: single job peaks and shared GPU memory caused false worker over-limit warnings; check private memory for 2 consecutive samples");
        let mut s = Settings::default();
        s.inference.edition = "lite".into();
        assert_eq!(1280, ResourceLimits::from_settings(&s).worker_mb);
        s.inference.edition = "full".into();
        assert_eq!(3072, ResourceLimits::worker_mb_on("full", 16384.0));
        assert_eq!(6656, ResourceLimits::worker_mb_on("full", 65536.0));
        assert_eq!(1280, ResourceLimits::worker_mb_on("lite", 65536.0));

        let l = ResourceLimits {
            agent_private_mb: 1024,
            agent_cpu_pct: 25.0,
            memory_load_pct: 90,
            data_free_gb: 5.0,
            worker_mb: 1024,
        };
        let ok = ResourceSample {
            agent_private_mb: 300,
            memory_load_pct: 50,
            data_free_gb: Some(100.0),
            worker_ws_mb: Some(600),
            worker_private_mb: Some(900),
            worker_device_mb: Some(100),
            ..Default::default()
        };
        let mut m = ResourceMonitor::default();
        let t0 = Instant::now();
        assert!(m.check(ok, l, t0).is_empty());
        let shared_spike = ResourceSample {
            worker_ws_mb: Some(2000),
            worker_device_mb: Some(2000),
            ..ok
        };
        assert!(m.check(shared_spike, l, t0).is_empty(), "working set and GPU-shared memory alone do not count");
        let hot = ResourceSample {
            worker_private_mb: Some(1100),
            worker_device_mb: Some(500),
            ..ok
        };
        assert!(m.check(hot, l, t0 + Duration::from_secs(30)).is_empty(), "one sample over is a job peak");
        assert!(m.check(ok, l, t0 + Duration::from_secs(45)).is_empty(), "a peak that ends logs nothing");
        assert!(m.check(hot, l, t0 + Duration::from_secs(50)).is_empty());
        let first = m.check(hot, l, t0 + Duration::from_secs(60));
        assert_eq!(1, first.len(), "{first:?}");
        assert!(
            first[0].starts_with("diag over limit: worker memory: 1100 MB"),
            "{first:?}"
        );
        assert!(first[0].contains("1100 MB private"), "{first:?}");
        assert!(m.check(hot, l, t0 + Duration::from_secs(120)).is_empty());
        let again = m.check(hot, l, t0 + Duration::from_secs(60) + ResourceMonitor::REPEAT);
        assert_eq!(1, again.len());
        assert!(again[0].starts_with("diag still over limit: worker memory"));
        let back = m.check(ok, l, t0 + Duration::from_secs(2000));
        assert_eq!(1, back.len());
        assert!(back[0].starts_with("diag back under limit: worker memory"));
        let stopped = ResourceSample {
            worker_ws_mb: None,
            worker_private_mb: None,
            worker_device_mb: None,
            ..ok
        };
        assert!(m.check(stopped, l, t0 + Duration::from_secs(3000)).is_empty());
    }

    #[test]
    fn memory_line_lists_three_processes_every_ten_minutes() {
        let _why = br_testwhy::why!("documented: diag memory line logs agent, worker, and UI ws/private/gpu/npu memory every 10 minutes (agents.md 3.2)");
        let w = ProcMem {
            ws_mb: 500,
            private_mb: 800,
            gpu_dedicated_mb: 1,
            gpu_shared_mb: 2,
            npu_mb: 3000,
        };
        let r = MemoryReport {
            agent: ProcMem {
                ws_mb: 100,
                private_mb: 150,
                ..Default::default()
            },
            worker: Some(w),
            ui: None,
            sampled_utc: None,
        };
        assert_eq!(
            "diag memory: agent ws=100 private=150 gpu=0/0 npu=0; worker ws=500 private=800 gpu=1/2 npu=3000; ui not running",
            memory_line(&r)
        );
        let mut m = ResourceMonitor::default();
        let t0 = Instant::now();
        assert!(m.memory_line(&r, t0).is_some());
        assert!(m.memory_line(&r, t0 + Duration::from_secs(60)).is_none());
        assert!(
            m.memory_line(&r, t0 + ResourceMonitor::MEMORY_LINE_EVERY)
                .is_some()
        );
    }
}
