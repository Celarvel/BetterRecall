// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! MCP `capture_app_now` refusal rules: deny lists, display affinity, private browser windows,
//! BetterRecall's own windows.

use br_agent::guardrails::BadgeResult;
use br_agent::host::capture_app::{ERR_NSFW_BLOCKED, ERR_NSFW_UNCHECKED, nsfw_gate, refusal};
use br_contracts::PrivacySettings;

fn ok_badge() -> BadgeResult {
    BadgeResult::NoBadge
}

#[test]
fn refusal_rules() {
    let p = PrivacySettings::default();
    let me = std::process::id();
    let code = "C:/Apps/Code.exe";
    assert_eq!(None, refusal(code, "main.rs", 4, 0, &p, ok_badge));
    assert!(refusal("C:/Apps/KeePass.exe", "db", 4, 0, &p, ok_badge).is_some());
    assert!(refusal(code, "Something - InPrivate", 4, 0, &p, ok_badge).is_some());
    assert!(
        refusal(code, "main.rs", 4, 0x11, &p, ok_badge).is_some(),
        "affinity"
    );
    assert!(
        refusal(code, "main.rs", me, 0, &p, ok_badge).is_some(),
        "own process"
    );
    let chrome = "C:/Apps/chrome.exe";
    assert_eq!(None, refusal(chrome, "Docs", 4, 0, &p, ok_badge));
    assert!(refusal(chrome, "Docs", 4, 0, &p, || BadgeResult::Private).is_some());
    assert!(refusal(chrome, "Docs", 4, 0, &p, || BadgeResult::CheckFailed).is_some());
    let mut off = p.clone();
    off.browser_badge_detection = false;
    assert!(
        refusal(chrome, "Docs", 4, 0, &off, ok_badge).is_some(),
        "no check, no capture"
    );
}

#[test]
fn own_windows_by_file_name_not_folder() {
    let p = PrivacySettings::default();
    assert!(
        refusal(
            "C:/P/BetterRecall/ui/BetterRecall.UI.exe",
            "Home",
            4,
            0,
            &p,
            ok_badge
        )
        .is_some()
    );
    assert_eq!(
        None,
        refusal("E:/BetterRecall/tools/notepad.exe", "x", 4, 0, &p, ok_badge)
    );
}

// Sweep 12 Fc6: with the explicit-image filter on, a fresh capture leaves only after the NSFW
// check passes it; a failed check refuses (fail closed). With the filter off nothing is checked.
#[test]
fn capture_now_goes_through_the_nsfw_gate() {
    assert_eq!(Ok(()), nsfw_gate(true, || Ok(false)));
    assert_eq!(Err(ERR_NSFW_BLOCKED), nsfw_gate(true, || Ok(true)));
    assert_eq!(
        Err(ERR_NSFW_UNCHECKED),
        nsfw_gate(true, || Err("worker down".to_string()))
    );
    let mut asked = false;
    assert_eq!(
        Ok(()),
        nsfw_gate(false, || {
            asked = true;
            Ok(true)
        })
    );
    assert!(!asked);
}
