// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Integration tests for privacy-weakening presence checks, `confirm-presence`, `consent`
//! presence enforcement, `privacy.log` trail, and MCP `change_settings` direction safety.

mod common;

use std::sync::atomic::Ordering;

use br_contracts::{DataPaths, weakened_keys};
use br_core::{CommandProcessor, HelloVerifyResult, ipc::mcp_gate::McpApprovalAnswer, privacy_log};
use chrono::Duration as ChronoDuration;
use common::ports::{PortFixture, PortFixtureOpts};
use serde_json::json;

#[test]
fn settings_verb_presence_window_and_direction() {
    let f = PortFixture::new();
    let mut ui = PortFixture::ui();
    f.agent.unlocked.store(true, Ordering::Release);

    // Weakening without presence -> ERR_PRESENCE_REQUIRED naming the weakened keys.
    let (ok, _, err) = f.call(
        &mut ui,
        r#"settings set {"security":{"excludeOwnWindows":false},"log":{"level":"debug"}}"#,
    );
    assert!(!ok);
    let msg = err.unwrap();
    assert!(msg.starts_with(CommandProcessor::ERR_PRESENCE_REQUIRED), "{msg}");
    assert!(msg.contains("security.excludeOwnWindows"), "{msg}");
    assert!(msg.contains("log.level"), "{msg}");

    // Strengthening without presence -> ok and no privacy toast.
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

    // confirm-presence grants a 60 s window.
    let (ok, _, err) = f.call(&mut ui, "confirm-presence");
    assert!(ok, "{err:?}");

    // At +60 s still allowed.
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

    // At +61 s from confirm-presence -> refused again.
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
    let f = PortFixture::with_opts(PortFixtureOpts {
        hello_available: false,
        ..Default::default()
    });
    f.password.set("correct-pass").unwrap();
    let mut ui = PortFixture::ui();
    let mut pub_s = PortFixture::pub_sess();
    let mut mcp_s = PortFixture::mcp();

    // Refused on public and MCP pipes.
    for (name, sess) in [("public", &mut pub_s), ("mcp", &mut mcp_s)] {
        let (ok, _, err) = f.call(sess, "confirm-presence");
        assert!(!ok, "{name}");
        assert!(err.unwrap().contains("Unknown command"), "{name}");
    }

    // Wrong password fails; right password grants presence.
    let (ok, _, err) = f.call(&mut ui, "confirm-presence wrong-pass");
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_WRONG_PASSWORD, err.unwrap());

    let (ok, _, err) = f.call(&mut ui, "confirm-presence correct-pass");
    assert!(ok, "{err:?}");

    let (ok, _, err) = f.call(&mut ui, r#"settings set {"audio":{"mic":true}}"#);
    assert!(ok, "{err:?}");
}

#[test]
fn consent_requires_presence_when_hello_or_password_exists_and_allows_when_neither() {
    // Case 1: Hello available -> consent refused without presence, allowed after confirm-presence.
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

    // Case 2: No Hello, password set -> consent refused without presence, allowed with password.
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

    // Case 3: Neither Hello nor password -> consent allowed without presence.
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
    let f = PortFixture::new();
    let mut ui = PortFixture::ui();
    let mut mcp = PortFixture::mcp();
    f.agent.unlocked.store(true, Ordering::Release);
    assert!(f.call(&mut ui, "confirm-presence").0);
    // Enable change_settings tool and turn on audio so MCP can test turning audio off.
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
    let f = PortFixture::new();
    let mut ui = PortFixture::ui();
    f.agent.unlocked.store(true, Ordering::Release);

    // Turning developer.mode on requires fresh presence.
    let (ok, _, err) = f.call(&mut ui, r#"settings set {"developer":{"mode":true}}"#);
    assert!(!ok);
    let msg = err.unwrap();
    assert!(msg.starts_with(CommandProcessor::ERR_PRESENCE_REQUIRED), "{msg}");
    assert!(msg.contains("developer.mode"), "{msg}");

    // Confirm presence, save developer.mode=true while machine flag is ABSENT.
    assert!(f.call(&mut ui, "confirm-presence").0);
    br_contracts::developer::with_machine_flag_override(false, || {
        let (ok, _, err) = f.call(&mut ui, r#"settings set {"developer":{"mode":true}}"#);
        assert!(ok, "{err:?}");
    });

    // Advance clock past the 60 s presence window.
    *f.now.lock().unwrap() += ChronoDuration::seconds(61);

    // Setting is true, but machine flag is ABSENT -> NOT active -> normal presence enforcement!
    br_contracts::developer::with_machine_flag_override(false, || {
        let (ok, _, err) = f.call(&mut ui, r#"settings set {"security":{"excludeOwnWindows":false}}"#);
        assert!(!ok, "expected ERR_PRESENCE_REQUIRED when flag is absent");
        assert!(
            err.unwrap().starts_with(CommandProcessor::ERR_PRESENCE_REQUIRED)
        );
    });

    // With machine flag PRESENT -> ACTIVE -> fresh_presence() is always true (even after 61 s).
    br_contracts::developer::with_machine_flag_override(true, || {
        let (ok, _, err) = f.call(&mut ui, r#"settings set {"security":{"excludeOwnWindows":false}}"#);
        assert!(ok, "expected active dev mode to bypass presence: {err:?}");

        // Turning developer.mode off while flag is present appends "developer mode off" to privacy.log.
        let (ok, _, err) = f.call(&mut ui, r#"settings set {"developer":{"mode":false}}"#);
        assert!(ok, "{err:?}");

        // Turning developer.mode back on with flag present (requires presence first since dev mode is off)
        // appends "developer mode on" to privacy.log.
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
