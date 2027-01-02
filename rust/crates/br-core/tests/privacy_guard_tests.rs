// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Integration tests for privacy-weakening presence checks, `confirm-presence`, `consent`
//! presence enforcement, `privacy.log` trail, and MCP `change_settings` direction safety.

mod common;

use std::sync::atomic::Ordering;

use br_contracts::{CoreHostOptions, DataPaths, weakened_keys};
use br_core::{
    CancelToken, CommandProcessor, CoreHost, GuardCheckOutcome, HelloVerifyResult, SettingsGuard,
    ipc::mcp_gate::McpApprovalAnswer, privacy_log,
};
use chrono::Duration as ChronoDuration;
use common::TempHome;
use common::ports::{PortFixture, PortFixtureOpts};
use serde_json::json;

#[test]
fn settings_verb_presence_window_and_direction() {
    let _why = br_testwhy::why!("PRIVACY tag (privacy_guard.rs): weakening guarded settings via settings set requires fresh confirm-presence within 60 s while strengthening does not (agents.md 2.2, 3.4)");
    let f = PortFixture::new();
    let mut ui = PortFixture::ui();
    f.agent.unlocked.store(true, Ordering::Release);

    let (ok, _, err) = f.call(
        &mut ui,
        r#"settings set {"security":{"excludeOwnWindows":false},"log":{"level":"debug"}}"#,
    );
    assert!(!ok);
    let msg = err.unwrap();
    assert!(msg.starts_with(CommandProcessor::ERR_PRESENCE_REQUIRED), "{msg}");
    assert!(msg.contains("security.excludeOwnWindows"), "{msg}");
    assert!(msg.contains("log.level"), "{msg}");

    f.agent.calls.lock().unwrap().clear();
    let (ok, _, err) = f.call(&mut ui, r#"settings set {"privacy":{"redactEmails":true}}"#);
    assert!(ok, "{err:?}");
    assert!(
        !f.agent
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| c.starts_with("notify_privacy"))
    );

    let (ok, _, err) = f.call(&mut ui, "confirm-presence");
    assert!(ok, "{err:?}");

    *f.now.lock().unwrap() += ChronoDuration::seconds(60);
    let (ok, _, err) = f.call(
        &mut ui,
        r#"settings set {"security":{"excludeOwnWindows":false}}"#,
    );
    assert!(ok, "{err:?}");
    assert!(!f.current_settings().security.exclude_own_windows);
    assert!(
        f.agent
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| c.starts_with("notify_privacy"))
    );
    assert!(DataPaths::settings_guard_file(f.home.path()).exists());
    assert_eq!(
        privacy_log::verify_file(&DataPaths::privacy_log_file(f.home.path())),
        Ok(1)
    );

    *f.now.lock().unwrap() += ChronoDuration::seconds(1);
    let (ok, _, err) = f.call(&mut ui, r#"settings set {"log":{"level":"debug"}}"#);
    assert!(!ok);
    assert!(
        err.unwrap()
            .starts_with(CommandProcessor::ERR_PRESENCE_REQUIRED)
    );
}

#[test]
fn confirm_presence_is_ui_only_and_supports_password() {
    let _why = br_testwhy::why!("documented: confirm-presence is UI-only (rejected on public/MCP) and supports unlock password verification when Windows Hello is absent (agents.md 2.2)");
    let f = PortFixture::with_opts(PortFixtureOpts {
        hello_available: false,
        ..Default::default()
    });
    f.password.set("correct-pass").unwrap();
    let mut ui = PortFixture::ui();
    let mut pub_s = PortFixture::pub_sess();
    let mut mcp_s = PortFixture::mcp();

    for (name, sess) in [("public", &mut pub_s), ("mcp", &mut mcp_s)] {
        let (ok, _, err) = f.call(sess, "confirm-presence");
        assert!(!ok, "{name}");
        assert!(err.unwrap().contains("Unknown command"), "{name}");
    }

    let (ok, _, err) = f.call(&mut ui, "confirm-presence wrong-pass");
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_WRONG_PASSWORD, err.unwrap());

    let (ok, _, err) = f.call(&mut ui, "confirm-presence correct-pass");
    assert!(ok, "{err:?}");

    let (ok, _, err) = f.call(&mut ui, r#"settings set {"audio":{"mic":true}}"#);
    assert!(ok, "{err:?}");
}

#[test]
fn a_presence_check_whose_dialog_was_closed_counts_as_none_ui_5() {
    let _why = br_testwhy::why!("UI-5: confirming the Windows prompt of a cancelled change recorded a fresh presence check, so the next protected change did not ask; a check whose connection ended records nothing");
    let weaken = r#"settings set {"audio":{"mic":true}}"#;
    let gone = br_core::CancelSource::cancelled().token();
    for line in ["confirm-presence", "confirm-presence correct-pass"] {
        assert!(CommandProcessor::is_long_running(br_core::PipeKind::Ui, line), "the end of the connection is seen");
        let f = PortFixture::new();
        f.password.set("correct-pass").unwrap();
        let mut ui = PortFixture::ui();
        let r = f.p.handle(&mut ui, line, &gone);
        assert!(r.line.contains(CommandProcessor::ERR_UNLOCK_CANCELLED), "{}", r.line);
        let (ok, _, err) = f.call(&mut ui, weaken);
        assert!(!ok, "{line}");
        assert!(err.unwrap().starts_with(CommandProcessor::ERR_PRESENCE_REQUIRED));
        assert!(f.call(&mut ui, line).0);
        let (ok, _, err) = f.call(&mut ui, weaken);
        assert!(ok, "{err:?}");
    }
}

#[test]
fn consent_requires_presence_when_hello_or_password_exists_and_allows_when_neither() {
    let _why = br_testwhy::why!("documented: consent verb requires fresh confirm-presence when Hello or unlock password exists, and allows direct consent when neither exists (agents.md 2.2, 3.4)");
    let f_hello = PortFixture::new();
    let mut ui = PortFixture::ui();
    let (ok, _, err) = f_hello.call(&mut ui, "consent");
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_PRESENCE_REQUIRED, err.unwrap());

    assert!(f_hello.call(&mut ui, "confirm-presence").0);
    let (ok, _, err) = f_hello.call(&mut ui, "consent");
    assert!(ok, "{err:?}");
    assert_eq!(
        privacy_log::verify_file(&DataPaths::privacy_log_file(f_hello.home.path())),
        Ok(1)
    );

    let f_pw = PortFixture::with_opts(PortFixtureOpts {
        hello_available: false,
        ..Default::default()
    });
    f_pw.password.set("secret-123").unwrap();
    let mut ui_pw = PortFixture::ui();
    let (ok, _, err) = f_pw.call(&mut ui_pw, "consent");
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_PRESENCE_REQUIRED, err.unwrap());
    assert!(f_pw.call(&mut ui_pw, "confirm-presence secret-123").0);
    assert!(f_pw.call(&mut ui_pw, "consent").0);

    let f_none = PortFixture::with_opts(PortFixtureOpts {
        hello_available: false,
        ..Default::default()
    });
    *f_none.agent.unlock_detailed_result.lock().unwrap() = Some(HelloVerifyResult::DeviceNotPresent);
    let mut ui_none = PortFixture::ui();
    let (ok, _, err) = f_none.call(&mut ui_none, "consent");
    assert!(ok, "{err:?}");
    assert!(
        f_none
            .agent
            .calls
            .lock()
            .unwrap()
            .contains(&"consent".to_string())
    );
    assert_eq!(
        privacy_log::verify_file(&DataPaths::privacy_log_file(f_none.home.path())),
        Ok(1)
    );
}

#[test]
fn mcp_change_settings_never_weakens_privacy() {
    let _why = br_testwhy::why!("documented: MCP change_settings allowlist enforces strengthening-only direction so MCP callers can never weaken privacy settings (agents.md 3.4)");
    let f = PortFixture::new();
    let mut ui = PortFixture::ui();
    let mut mcp = PortFixture::mcp();
    f.agent.unlocked.store(true, Ordering::Release);
    assert!(f.call(&mut ui, "confirm-presence").0);
    let (ok, _, err) = f.call(
        &mut ui,
        r#"settings set {"mcp":{"tools":{"change_settings":true}},"audio":{"system":true,"mic":true}}"#,
    );
    assert!(ok, "{err:?}");
    *f.agent.mcp_answer.lock().unwrap() = Some(McpApprovalAnswer::Once);

    let patches = [
        json!({"capture": {"intervalMs": 3000}}),
        json!({"capture": {"maxWidth": 1920}}),
        json!({"capture": {"eventTriggers": false}}),
        json!({"replay": {"seconds": 180, "fps": 60, "notify": false}}),
        json!({"audio": {"system": false, "mic": false, "language": "en", "maxSegmentS": 20}}),
        json!({"ui": {"theme": "dark", "catppuccinAccent": "blue"}}),
        json!({"retention": {"days": 60, "progressiveAfterDays": 14, "progressiveOverDays": 45}}),
        json!({"privacy": {"redactEmails": true, "redactPhones": true, "redactNames": true, "redactAddresses": true}}),
    ];

    for patch in patches {
        let before = f.current_settings();
        let req = json!({ "name": "change_settings", "args": { "settings": patch } });
        let (ok, _, err) = f.call(&mut mcp, &format!("tool {req}"));
        assert!(ok, "patch {patch} failed: {err:?}");
        let after = f.current_settings();
        assert!(
            weakened_keys(&before, &after).is_empty(),
            "MCP change_settings patch {patch} weakened privacy: {:?}",
            weakened_keys(&before, &after)
        );
    }
}

#[test]
fn fresh_presence_bypass_and_privacy_log_require_active_developer_mode() {
    let _why = br_testwhy::why!("documented: bypassing presence checks requires active Developer Mode (setting plus HKLM flag) and toggling developer.mode requires presence (agents.md 2.2, 3.10)");
    let f = PortFixture::new();
    let mut ui = PortFixture::ui();
    f.agent.unlocked.store(true, Ordering::Release);

    let (ok, _, err) = f.call(&mut ui, r#"settings set {"developer":{"mode":true}}"#);
    assert!(!ok);
    let msg = err.unwrap();
    assert!(msg.starts_with(CommandProcessor::ERR_PRESENCE_REQUIRED), "{msg}");
    assert!(msg.contains("developer.mode"), "{msg}");

    assert!(f.call(&mut ui, "confirm-presence").0);
    br_contracts::developer::with_machine_flag_override(false, || {
        let (ok, _, err) = f.call(&mut ui, r#"settings set {"developer":{"mode":true}}"#);
        assert!(ok, "{err:?}");
    });

    *f.now.lock().unwrap() += ChronoDuration::seconds(61);

    br_contracts::developer::with_machine_flag_override(false, || {
        let (ok, _, err) = f.call(&mut ui, r#"settings set {"security":{"excludeOwnWindows":false}}"#);
        assert!(!ok, "expected ERR_PRESENCE_REQUIRED when flag is absent");
        assert!(
            err.unwrap().starts_with(CommandProcessor::ERR_PRESENCE_REQUIRED)
        );
    });

    br_contracts::developer::with_machine_flag_override(true, || {
        let (ok, _, err) = f.call(&mut ui, r#"settings set {"security":{"excludeOwnWindows":false}}"#);
        assert!(ok, "expected active dev mode to bypass presence: {err:?}");

        let (ok, _, err) = f.call(&mut ui, r#"settings set {"developer":{"mode":false}}"#);
        assert!(ok, "{err:?}");

        assert!(f.call(&mut ui, "confirm-presence").0);
        let (ok, _, err) = f.call(&mut ui, r#"settings set {"developer":{"mode":true}}"#);
        assert!(ok, "{err:?}");
    });

    let log_path = DataPaths::privacy_log_file(f.home.path());
    let log_text = std::fs::read_to_string(&log_path).unwrap();
    assert!(
        log_text.contains("event=developer_mode_off"),
        "expected developer_mode_off in privacy.log, got:\n{log_text}"
    );
    assert!(
        log_text.contains("event=developer_mode_on"),
        "expected developer_mode_on in privacy.log, got:\n{log_text}"
    );
    assert!(privacy_log::verify_file(&log_path).is_ok());
}

#[test]
fn purge_all_removes_the_settings_guard_so_the_new_key_writes_a_fresh_one() {
    let _why = br_testwhy::why!("C-1 (df0591f): purge all left settings-guard.json signed with the destroyed key causing BadMac; purge all must delete the guard file (agents.md 3.4, 5)");
    let h = TempHome::new(Some("dpapi"));
    let host = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: h.path().to_path_buf(),
            install_dir: h.path().to_path_buf(),
        },
        false,
    );
    host.open_store(&CancelToken::none()).expect("open store");
    let reconcile = |host: &CoreHost| {
        let store = host.store();
        SettingsGuard::check_and_reconcile(
            host.home(),
            host.keys(),
            host.settings(),
            store.as_deref(),
        )
    };
    assert_eq!(GuardCheckOutcome::FirstUseWritten, reconcile(&host));
    assert!(DataPaths::settings_guard_file(h.path()).exists());

    let _ = host.purge_all(&CancelToken::none());
    assert!(host.store().is_some(), "store reopened under the new key");
    assert_eq!(GuardCheckOutcome::FirstUseWritten, reconcile(&host));
    assert_eq!(GuardCheckOutcome::Unchanged, reconcile(&host));
    host.shutdown();
}

#[test]
fn every_settings_write_refreshes_the_guard_baseline() {
    let _why = br_testwhy::why!("s20 E9: settings changed by MCP or panic left the old, weaker value in the guard, so an edit back to it was not found; the settings store listener refreshes the baseline for every write");
    let h = TempHome::new(Some("dpapi"));
    let open = || {
        let host = CoreHost::create_with_hello_probe(
            CoreHostOptions {
                home: h.path().to_path_buf(),
                install_dir: h.path().to_path_buf(),
            },
            false,
        );
        host.open_store(&CancelToken::none()).expect("open store");
        host
    };
    let reconcile = |host: &CoreHost| {
        SettingsGuard::check_and_reconcile(
            host.home(),
            host.keys(),
            host.settings(),
            host.store().as_deref(),
        )
    };
    let host = open();
    assert_eq!(GuardCheckOutcome::FirstUseWritten, reconcile(&host));
    assert_eq!(None, host.settings().try_update(&json!({"privacy": {"redactEmails": true}})));
    let mut edited = host.settings().current();
    host.shutdown();
    drop(host);

    edited.privacy.redact_emails = false;
    std::fs::write(
        DataPaths::settings_file(h.path()),
        serde_json::to_string_pretty(&edited).unwrap(),
    )
    .unwrap();
    let host = open();
    match reconcile(&host) {
        GuardCheckOutcome::Restored { keys, .. } => assert_eq!(keys, vec!["privacy.redactEmails"]),
        other => panic!("expected Restored, got {other:?}"),
    }
    assert!(host.settings().current().privacy.redact_emails);
    host.shutdown();
}

#[test]
fn background_relock_and_ai_endpoint_need_presence() {
    let _why = br_testwhy::why!("F-3 (e37291d): security.backgroundRelockMin and ai.endpoint were unguarded; weakening either via settings set must require fresh confirm-presence (agents.md 5)");
    let f = PortFixture::new();
    let mut ui = PortFixture::ui();
    f.agent.unlocked.store(true, Ordering::Release);

    let (ok, _, err) = f.call(&mut ui, r#"settings set {"security":{"backgroundRelockMin":60}}"#);
    assert!(!ok);
    let msg = err.unwrap();
    assert!(msg.starts_with(CommandProcessor::ERR_PRESENCE_REQUIRED), "{msg}");
    assert!(msg.contains("security.backgroundRelockMin"), "{msg}");

    assert!(f.call(&mut ui, "confirm-presence").0);
    let (ok, _, err) = f.call(&mut ui, r#"settings set {"ai":{"enabled":true}}"#);
    assert!(ok, "{err:?}");
    *f.now.lock().unwrap() += ChronoDuration::seconds(61);
    let (ok, _, err) = f.call(
        &mut ui,
        r#"settings set {"ai":{"endpoint":"https://elsewhere.example/v1"}}"#,
    );
    assert!(!ok);
    let msg = err.unwrap();
    assert!(msg.contains("ai.endpoint"), "{msg}");
}

#[test]
fn ui_relock_with_pipes_open_voids_presence_stamp() {
    let _why = br_testwhy::why!("S17-4-01 (bcd1132): unlock and presence stamps stayed valid after UI relock while pipes remained open; UI unlocked->locked transition must bump epoch (agents.md 5)");
    let f = PortFixture::new();
    let mut ui = PortFixture::ui();
    f.agent.unlocked.store(true, Ordering::Release);
    *f.agent.pipes_unlocked.lock().unwrap() = Some(true);

    assert!(f.call(&mut ui, "confirm-presence").0);
    f.agent.status.lock().unwrap().locked = true;
    f.agent.raise_status();
    f.agent.status.lock().unwrap().locked = false;
    f.agent.raise_status();

    let (ok, _, err) = f.call(&mut ui, r#"settings set {"log":{"level":"debug"}}"#);
    assert!(!ok);
    assert!(
        err.unwrap()
            .starts_with(CommandProcessor::ERR_PRESENCE_REQUIRED)
    );

    assert!(f.call(&mut ui, "confirm-presence").0);
    f.agent.status.lock().unwrap().locked = false;
    f.agent.raise_status();
    let (ok, _, err) = f.call(&mut ui, r#"settings set {"log":{"level":"debug"}}"#);
    assert!(ok, "{err:?}");
}

#[test]
fn the_lowered_protection_notice_names_settings_as_the_window_does() {
    let _why = br_testwhy::why!("0.7.1 Optiplex: the notification said Privacy protection was lowered: ocr.enabled; it shows the name from Settings, the audit log keeps the key");
    let f = PortFixture::new();
    let mut ui = PortFixture::ui();
    f.agent.unlocked.store(true, Ordering::Release);
    let (ok, _, err) = f.call(&mut ui, "confirm-presence");
    assert!(ok, "{err:?}");
    let (ok, _, err) = f.call(&mut ui, r#"settings set {"ocr":{"enabled":false}}"#);
    assert!(ok, "{err:?}");
    let calls = f.agent.calls.lock().unwrap();
    assert!(
        calls.iter().any(|c| c.ends_with("Privacy protection was lowered: Read text in screenshots")),
        "{calls:?}"
    );
    let log = std::fs::read_to_string(DataPaths::privacy_log_file(f.home.path())).expect("privacy.log");
    assert!(log.contains("ocr.enabled"));
}

#[test]
fn the_recovery_code_is_made_and_removed_only_after_the_identity_check() {
    let _why = br_testwhy::why!("sweep 26 B2: at an unlocked PC anybody could make a new recovery code or remove it without Windows Hello or the password; both ask now");
    let f = PortFixture::new();
    let mut ui = PortFixture::ui();
    f.agent.unlocked.store(true, Ordering::Release);
    *f.now.lock().unwrap() += ChronoDuration::seconds(61);
    for verb in ["recovery create", "recovery remove"] {
        let (ok, _, err) = f.call(&mut ui, verb);
        assert!(!ok && err.unwrap().starts_with(CommandProcessor::ERR_PRESENCE_REQUIRED), "{verb}");
    }
    f.password.set("Str0ng-Passw0rd!").unwrap();
    let (ok, _, err) = f.call(&mut ui, "confirm-presence Str0ng-Passw0rd!");
    assert!(ok, "{err:?}");
    for verb in ["recovery create", "recovery remove"] {
        let (ok, _, err) = f.call(&mut ui, verb);
        assert!(ok, "{verb}: {err:?}");
    }
}
