// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Black-box checks that outside edits to guarded settings are restored from settings-guard.json at start and reported.

use std::path::Path;
use std::time::{Duration, Instant};

use br_conformance::agent::{Agent, AgentHarness};
use br_conformance::agent_harness;
use br_contracts::{AgentStatus, DataPaths, Settings};
use serde_json::Value;

fn wait_for_file(path: &Path, limit: Duration) {
    let start = Instant::now();
    while !path.is_file() {
        assert!(start.elapsed() < limit, "{} not written within {limit:?}", path.display());
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn weaken_on_disk(home: &Path) {
    let path = DataPaths::settings_file(home);
    let mut s: Value = serde_json::from_slice(&std::fs::read(&path).expect("read settings.json"))
        .expect("settings.json is JSON");
    s["ipc"]["enabled"] = Value::Bool(true);
    s["mcp"]["enabled"] = Value::Bool(true);
    std::fs::write(&path, serde_json::to_vec_pretty(&s).expect("serialize")).expect("write settings.json");
}

fn guard_warning(h: &AgentHarness, conn: &str, prefix: &str) -> String {
    let start = Instant::now();
    loop {
        let st: AgentStatus = h.ui().request(conn, "status").expect_ok("status");
        if let Some(w) = st.warnings.unwrap_or_default().into_iter().find(|w| w.starts_with(prefix)) {
            return w;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "no '{prefix}' warning in status");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn restart_and_unlock(h: &AgentHarness, first: &Agent, edit: impl FnOnce()) {
    h.ui().close("ui1");
    h.quit_agent(first, None);
    assert!(first.has_exited());
    edit();
    h.start_and_connect_ui("ui2", None);
    h.setup_passphrase_and_wait_store("ui2", None);
}

fn assert_restored(h: &AgentHarness) {
    let s: Settings = h.ui().request("ui2", "settings get").expect_ok("settings get");
    assert!(!s.ipc.enabled);
    assert!(!s.mcp.enabled);
    let disk: Settings = serde_json::from_slice(
        &std::fs::read(DataPaths::settings_file(&h.home)).expect("read settings.json"),
    )
    .expect("settings.json parses");
    assert!(!disk.ipc.enabled);
    assert!(!disk.mcp.enabled);
}

fn privacy_log(h: &AgentHarness) -> String {
    let start = Instant::now();
    loop {
        let log = std::fs::read_to_string(DataPaths::privacy_log_file(&h.home)).unwrap_or_default();
        if log.contains("event=settings_restored") || start.elapsed() > Duration::from_secs(10) {
            return log;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn outside_edit_to_guarded_settings_is_restored_at_start_and_reported() {
    let _why = br_testwhy::why!("F-9 (3cce723): out-of-app weakening edits to guarded settings must be restored at start, raise privacy-restored warning, and log to privacy.log (agents.md 2.1)");
    let Some(h) = agent_harness!() else { return };
    let (first, _) = h.start_and_connect_ui("ui1", None);
    h.setup_passphrase_and_wait_store("ui1", None);
    let guard = DataPaths::settings_guard_file(&h.home);
    wait_for_file(&guard, Duration::from_secs(10));
    let guard_before = std::fs::read(&guard).expect("read settings-guard.json");

    restart_and_unlock(&h, &first, || weaken_on_disk(&h.home));

    let w = guard_warning(&h, "ui2", "privacy-restored:");
    assert!(w.contains("ipc.enabled") && w.contains("mcp.enabled"), "{w}");
    assert_restored(&h);
    assert_ne!(std::fs::read(&guard).expect("read settings-guard.json"), guard_before);

    let log = privacy_log(&h);
    let line = log
        .lines()
        .find(|l| l.contains("event=settings_restored"))
        .unwrap_or_else(|| panic!("no settings_restored event in privacy.log:\n{log}"));
    assert!(line.contains("ipc.enabled") && line.contains("mcp.enabled"), "{line}");
    assert!(!log.contains("event=settings_guard_tampered"), "{log}");
}

#[test]
fn replaced_guard_file_is_reported_as_tampered_and_settings_still_restored() {
    let _why = br_testwhy::why!("F-9 (3cce723): replacing settings-guard.json must raise privacy-tampered warning, log settings_guard_tampered, and still restore weakened settings (agents.md 2.1)");
    let Some(h) = agent_harness!() else { return };
    let (first, _) = h.start_and_connect_ui("ui1", None);
    h.setup_passphrase_and_wait_store("ui1", None);
    let guard = DataPaths::settings_guard_file(&h.home);
    wait_for_file(&guard, Duration::from_secs(10));

    restart_and_unlock(&h, &first, || {
        weaken_on_disk(&h.home);
        std::fs::write(&guard, br#"{"v":1,"seq":99,"values":{},"mac":"00"}"#).expect("overwrite guard");
    });

    let w = guard_warning(&h, "ui2", "privacy-tampered:");
    assert!(w.contains("ipc.enabled") && w.contains("mcp.enabled"), "{w}");
    assert_restored(&h);

    let log = privacy_log(&h);
    assert!(log.contains("event=settings_guard_tampered"), "{log}");
    assert!(log.contains("event=settings_restored"), "{log}");
}
