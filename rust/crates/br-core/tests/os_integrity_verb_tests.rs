// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! `os-integrity` UI verb: grammar, UI-only, ignore changes need the UI unlocked.

mod common;

use std::sync::atomic::Ordering;

use br_core::CommandProcessor;
use common::ports::PortFixture;

#[test]
fn os_integrity_verb_grammar_and_lock_gate() {
    let f = PortFixture::new();
    let mut ui = PortFixture::ui();

    for bad in [
        "os-integrity bogus",
        "os-integrity run now",
        "os-integrity ignore winlogon",
    ] {
        let (ok, _, err) = f.call(&mut ui, bad);
        assert!(!ok, "{bad}");
        assert_eq!(CommandProcessor::USAGE_OS_INTEGRITY, err.unwrap(), "{bad}");
    }

    // The fake agent has no OS Integrity service: reads reach it and say so.
    f.agent.unlocked.store(false, Ordering::Release);
    let (ok, _, err) = f.call(&mut ui, "os-integrity");
    assert!(!ok);
    assert_eq!("Not supported.", err.unwrap());

    // Locked UI: changing the ignore list is refused before the agent is asked.
    let fp = "a".repeat(64);
    for line in [
        format!("os-integrity ignore winlogon {fp}"),
        format!("os-integrity unignore winlogon {fp}"),
        "os-integrity ignore-all".to_string(),
    ] {
        let (ok, _, err) = f.call(&mut ui, &line);
        assert!(!ok, "{line}");
        assert_eq!(CommandProcessor::ERR_LOCKED, err.unwrap(), "{line}");
    }
    f.agent.unlocked.store(true, Ordering::Release);
    let (ok, _, err) = f.call(&mut ui, "os-integrity ignore-all");
    assert!(!ok);
    assert_eq!("Not supported.", err.unwrap());

    // plan: check:fingerprint list, validated before the agent sees it.
    for bad in [
        "os-integrity plan".to_string(),
        "os-integrity plan winlogon".to_string(),
        "os-integrity plan winlogon:abc".to_string(),
        format!("os-integrity plan win/logon:{fp}"),
        format!("os-integrity plan winlogon:{fp} extra"),
    ] {
        let (ok, _, err) = f.call(&mut ui, &bad);
        assert!(!ok, "{bad}");
        assert_eq!(CommandProcessor::USAGE_OS_INTEGRITY, err.unwrap(), "{bad}");
    }
    let (ok, _, err) = f.call(
        &mut ui,
        &format!("os-integrity plan winlogon:{fp},uac-off:{fp}"),
    );
    assert!(!ok);
    assert_eq!("Not supported.", err.unwrap());

    // Not on the MCP pipe.
    let mut mcp = PortFixture::mcp();
    let (ok, _, _) = f.call(&mut mcp, "os-integrity");
    assert!(!ok);
}
