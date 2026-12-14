// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Port of SettingsTests.cs.

use br_conformance::agent_harness;
use br_contracts::{DataPaths, Settings};

#[test]
fn settings_get_locked_guards_and_reset_when_valid() {
    let _why = br_testwhy::why!("documented: locked gate blocks guarded settings edits and reset while allowing ui.theme, and settings reset refuses when settings.json loaded (agents.md 2.2, 3.10)");
    let Some(h) = agent_harness!() else { return };
    h.start_and_connect_ui("ui", None);
    let ui = h.ui();

    let s: Settings = ui.request("ui", "settings get").expect_ok("settings get");
    assert!(!s.capture.enabled);
    assert!(!s.keyframes.enabled);
    assert!(!s.replay.enabled);
    assert!(!s.ocr.enabled);
    assert_eq!(s.security.key_protection, "passphrase");
    assert_eq!(s.security.unlock_method, "password");
    assert!(!s.ipc.enabled);
    assert!(!s.mcp.enabled);

    let guarded = ui.request("ui", r#"settings set {"retention":{"days":45}}"#);
    assert!(!guarded.ok);
    assert_eq!(guarded.error.as_deref(), Some("Store is locked."));

    let themed: Settings = ui
        .request("ui", r#"settings set {"ui":{"theme":"dark"}}"#)
        .expect_ok("settings set ui.theme");
    assert_eq!(themed.ui.theme, "dark");

    let locked = ui.request("ui", "settings reset");
    assert!(!locked.ok);
    assert_eq!(locked.error.as_deref(), Some("Store is locked."));

    h.setup_passphrase_and_wait_store("ui", None);

    let reset = ui.request("ui", "settings reset");
    assert!(!reset.ok);
    assert_eq!(
        reset.error.as_deref(),
        Some("settings.json loaded; there is nothing to reset.")
    );
}

#[test]
fn settings_set_updates_valid_key_persists_to_disk_and_survives_restart() {
    let _why = br_testwhy::why!("documented: valid settings set persists to settings.json on disk and reloads across agent restart (agents.md 2.2, 3.10)");
    let Some(h) = agent_harness!() else { return };
    let (first, _) = h.start_and_connect_ui("ui1", None);
    h.setup_passphrase_and_wait_store("ui1", None);

    let s: Settings = h
        .ui()
        .request("ui1", r#"settings set {"retention":{"days":90}}"#)
        .expect_ok("settings set retention.days");
    assert_eq!(s.retention.days, 90);

    let on_disk: Settings = serde_json::from_slice(
        &std::fs::read(DataPaths::settings_file(&h.home)).expect("read settings.json"),
    )
    .expect("parse settings.json");
    assert_eq!(on_disk.retention.days, 90);

    h.ui().close("ui1");
    h.quit_agent(&first, None);

    h.start_and_connect_ui("ui2", None);
    let s2: Settings = h.ui().request("ui2", "settings get").expect_ok("settings get");
    assert_eq!(s2.retention.days, 90);
}

#[test]
fn settings_set_rejects_out_of_range_unknown_keys_and_bad_json() {
    let _why = br_testwhy::why!("documented: settings set rejects out-of-range values, reserved pipe names, unknown keys/sections, and invalid JSON without mutating stored settings (agents.md 2.2, 3.10)");
    let Some(h) = agent_harness!() else { return };
    h.start_and_connect_ui("ui", None);
    h.setup_passphrase_and_wait_store("ui", None);
    let ui = h.ui();
    let err = |line: &str| {
        let r = ui.request("ui", line);
        assert!(!r.ok, "{line} succeeded");
        r.error
    };

    assert_eq!(
        err(r#"settings set {"retention":{"days":0}}"#).as_deref(),
        Some("Invalid retention.days.")
    );
    assert_eq!(
        err(r#"settings set {"capture":{"intervalMs":100}}"#).as_deref(),
        Some("Invalid capture.intervalMs.")
    );
    assert_eq!(
        err(r#"settings set {"ipc":{"pipeName":"BetterRecall.ui"}}"#).as_deref(),
        Some("Invalid ipc.pipeName.")
    );

    let current: Settings = ui.request("ui", "settings get").expect_ok("settings get");
    assert_eq!(current.retention.days, 30);
    assert_eq!(current.capture.interval_ms, 2000);
    assert_eq!(current.ipc.pipe_name, "BetterRecall");

    assert_eq!(
        err(r#"settings set {"retention":{"noSuchKey":1}}"#).as_deref(),
        Some("Invalid retention.noSuchKey.")
    );
    assert_eq!(
        err(r#"settings set {"noSuchSection":{"x":1}}"#).as_deref(),
        Some("Invalid noSuchSection.")
    );
    assert_eq!(err("settings set {not json").as_deref(), Some("Invalid JSON."));
    assert_eq!(
        err("settings").as_deref(),
        Some("Usage: settings get | settings effective | settings set <json> | settings reset")
    );
}
