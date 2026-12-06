// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! 0.4.4 item 7: diagnostic lines in the agent log.
//!
//! - At start: the system (Windows, CPU, RAM, GPUs, NPU, free space) and the whole configuration,
//!   one line per settings section, so every feature's on/off state is in the log.
//! - On every settings change: one line per changed key.
//! - Every minute: the agent's memory and CPU, the system's memory load and the free space of the
//!   data drive; a value over its limit is logged when it goes over, every 15 minutes while it
//!   stays over, and when it is back under.
//!
//! Like every log line, nothing here carries captured content. Lists (excluded apps, paths,
//! allowed clients) are logged as a count; paths, endpoints and pipe names only as set or empty.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;
use std::time::{Duration, Instant};

use br_contracts::Settings;
use serde_json::Value;

/// Keys whose value is logged only as "set" / "empty" (strings) or a count (lists).
const HIDDEN_KEYS: [&str; 10] = [
    "endpoint",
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

fn hidden(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    HIDDEN_KEYS.iter().any(|h| h.eq_ignore_ascii_case(key))
        || k.contains("password")
        || k.contains("secret")
        || k.contains("token")
        || k.ends_with("path")
        || k.ends_with("dir")
}

fn render(key: &str, v: &Value) -> String {
    match v {
        Value::Array(a) => format!("{} items", a.len()),
        Value::Object(o) => format!("{} entries", o.len()),
        Value::String(s) if hidden(key) => {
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

/// `section.key` -> logged value, for every setting. Pure.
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

/// One `diag config <section>: k=v ...` line per settings section. Pure apart from the build
/// profile check (see [`config_lines_with`]).
pub fn config_lines(s: &Settings) -> Vec<String> {
    config_lines_with(s, br_integrity::is_release_build())
}

/// Pure form of [`config_lines`] with an explicit `release_build` flag.
///
/// Logs `inference.fake` using its effective value plus Developer Mode state
/// (e.g. `fake=true (developer mode on)`).
pub fn config_lines_with(s: &Settings, release_build: bool) -> Vec<String> {
    let eff_fake = br_contracts::developer::effective_fake_inference(s, release_build);
    let dev_mode = br_contracts::developer::mode_on(s);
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
        } else {
            let _ = write!(line, "{field}={value}");
        }
    }
    by_section
        .into_iter()
        .map(|(section, fields)| format!("diag config {section}: {fields}"))
        .collect()
}

/// `diag config changed: section.key old -> new`, one per changed key. Pure.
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

/// One resource reading.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ResourceSample {
    pub agent_private_mb: u64,
    /// Agent CPU over the last interval, percent of one core.
    pub agent_cpu_pct: f64,
    /// Whole-system memory load, percent.
    pub memory_load_pct: u32,
    /// Free space of the drive holding the data folder, GB (`None` when unknown).
    pub data_free_gb: Option<f64>,
}

/// Limits a reading is checked against.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResourceLimits {
    pub agent_private_mb: u64,
    pub agent_cpu_pct: f64,
    pub memory_load_pct: u32,
    pub data_free_gb: f64,
}

impl ResourceLimits {
    pub fn from_settings(s: &Settings) -> Self {
        Self {
            agent_private_mb: 1024,
            agent_cpu_pct: 25.0,
            memory_load_pct: 90,
            data_free_gb: f64::from(s.storage.min_free_gb.max(1)),
        }
    }
}

/// Over-limit state per value, so each crossing is logged once (and repeated every 15 minutes).
#[derive(Default)]
pub struct ResourceMonitor {
    over: BTreeMap<&'static str, Instant>,
}

impl ResourceMonitor {
    pub const REPEAT: Duration = Duration::from_secs(15 * 60);

    /// Lines to log for this reading. Pure apart from `now`.
    pub fn check(&mut self, r: ResourceSample, l: ResourceLimits, now: Instant) -> Vec<String> {
        let checks: [(&'static str, bool, String); 4] = [
            (
                "agent memory",
                r.agent_private_mb > l.agent_private_mb,
                format!("{} MB private (limit {} MB)", r.agent_private_mb, l.agent_private_mb),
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

/// Live reading of the agent process and the system. `last_cpu` carries the previous CPU time.
pub fn sample(home: &Path, last_cpu: &mut Option<(u64, Instant)>) -> ResourceSample {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let (_, private_mb) = crate::host::diagnostics::process_memory_mb();
    let cpu_now = crate::host::diagnostics::process_cpu_100ns();
    let now = Instant::now();
    let cpu_pct = match last_cpu.replace((cpu_now, now)) {
        Some((cpu0, t0)) => {
            let wall_ms = now.duration_since(t0).as_secs_f64() * 1000.0;
            let cpu_ms = cpu_now.saturating_sub(cpu0) as f64 / 10_000.0;
            if wall_ms > 0.0 { cpu_ms / wall_ms * 100.0 } else { 0.0 }
        }
        None => 0.0,
    };
    let mut mem = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    let load = if unsafe { GlobalMemoryStatusEx(&mut mem) }.is_ok() {
        mem.dwMemoryLoad
    } else {
        0
    };
    let free = crate::host::storage_guard::StorageGuard::free_bytes_of(home)
        .map(|b| b as f64 / 1_000_000_000.0);
    ResourceSample {
        agent_private_mb: private_mb as u64,
        agent_cpu_pct: cpu_pct,
        memory_load_pct: load,
        data_free_gb: free,
    }
}

/// `diag system: ...`: app version, Windows, CPU, RAM, GPUs, NPU, battery, data drive.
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
        // Every section of the JSON form has its own line.
        let sections = serde_json::to_value(&s).unwrap().as_object().unwrap().len();
        assert_eq!(sections, lines.len());
    }

    #[test]
    fn config_lines_log_effective_fake_inference_and_developer_mode() {
        let mut s = Settings::default();
        let inf_line = |s: &Settings, release: bool| {
            config_lines_with(s, release)
                .into_iter()
                .find(|l| l.starts_with("diag config inference: "))
                .expect("inference line")
        };

        assert!(inf_line(&s, true).contains("fake=false (developer mode off)"));
        assert!(inf_line(&s, false).contains("fake=false (developer mode off)"));

        // Stored inference.fake=true with Developer Mode off: false in release, true in dev.
        s.inference.fake = true;
        assert!(inf_line(&s, true).contains("fake=false (developer mode off)"));
        assert!(inf_line(&s, false).contains("fake=true (developer mode off)"));

        // Both on: true in both builds.
        s.developer.mode = true;
        assert!(inf_line(&s, true).contains("fake=true (developer mode on)"));
        assert!(inf_line(&s, false).contains("fake=true (developer mode on)"));

        // Developer Mode on alone: fake stays false.
        s.inference.fake = false;
        assert!(inf_line(&s, true).contains("fake=false (developer mode on)"));
        assert!(inf_line(&s, false).contains("fake=false (developer mode on)"));
    }

    #[test]
    fn config_changes_name_each_changed_key() {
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
        let l = ResourceLimits {
            agent_private_mb: 1024,
            agent_cpu_pct: 25.0,
            memory_load_pct: 90,
            data_free_gb: 5.0,
        };
        let ok = ResourceSample {
            agent_private_mb: 300,
            agent_cpu_pct: 2.0,
            memory_load_pct: 50,
            data_free_gb: Some(100.0),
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
        // Unknown free space is not "over".
        let unknown = ResourceSample { data_free_gb: None, ..ok };
        assert!(m.check(unknown, l, t0 + Duration::from_secs(3000)).is_empty());
    }
}
