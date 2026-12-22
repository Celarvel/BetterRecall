// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! MCP `capture_app_now` refusal rules: deny lists, display affinity, private browser windows,
//! BetterRecall's own windows.

mod common;

use std::path::PathBuf;

use br_agent::guardrails::{BadgeResult, WindowInfo};
use br_agent::host::capture_app::{ERR_NSFW_BLOCKED, ERR_NSFW_UNCHECKED, nsfw_gate, refusal, refusal_for};
use br_agent::worker::{WorkerClient, WorkerSupervisor};
use br_contracts::PrivacySettings;
use br_core::CancelToken;
use common::FakeWorker;

fn ok_badge() -> BadgeResult {
    BadgeResult::NoBadge
}

#[test]
fn refusal_rules() {
    let _why = br_testwhy::why!("documented: MCP capture_app_now refuses deny-listed apps, private titles, display affinity, own PID, and private/unchecked Chromium windows (agents.md 3.2)");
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
fn private_firefox_window_is_refused() {
    let _why = br_testwhy::why!("s20 G3: capture_app_now returned a private window of a German Firefox because only Chromium browsers were checked; the localized title must refuse it even with badge detection off");
    let mut p = PrivacySettings::default();
    for detection in [true, false] {
        p.browser_badge_detection = detection;
        let exe = "C:/Apps/firefox.exe";
        let title = "Seite \u{2014} Mozilla Firefox Privater Modus";
        assert!(refusal(exe, title, 4, 0, &p, ok_badge).is_some());
        assert_eq!(None, refusal(exe, "Seite \u{2014} Mozilla Firefox", 4, 0, &p, ok_badge));
    }
}

#[test]
fn store_app_is_refused_by_an_old_frame_host_exclusion() {
    let _why = br_testwhy::why!("s20 G5: capture_app_now lost the window class, so an exclusion of ApplicationFrameHost.exe stopped working once Store apps were resolved to their own program; the whole window info is checked");
    let calc = WindowInfo {
        hwnd: 0,
        pid: 4,
        exe_path: r"C:\Program Files\WindowsApps\Calc_1\CalculatorApp.exe".to_string(),
        title: "Calculator".to_string(),
        class_name: "ApplicationFrameWindow".to_string(),
    };
    let mut p = PrivacySettings::default();
    assert_eq!(None, refusal_for(&calc, 0, &p, ok_badge));
    p.deny_processes.push("ApplicationFrameHost.exe".to_string());
    assert!(refusal_for(&calc, 0, &p, ok_badge).is_some());
}

#[test]
fn own_windows_by_file_name_not_folder() {
    let _why = br_testwhy::why!("documented: capture_app_now refuses BetterRecall own windows by executable name without blocking unrelated apps in a BetterRecall folder (agents.md 3.2)");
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

#[test]
fn capture_now_goes_through_the_nsfw_gate() {
    let _why = br_testwhy::why!("Fc6 (5c7ab5e): MCP capture_app_now skipped the explicit-image filter; nsfw_gate must fail closed on block or worker failure when privacy.nsfwFilter is on");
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

#[test]
fn capture_app_uses_nsfw_check() {
    let _why = br_testwhy::why!("documented: capture_app_now invokes worker nsfw_check rather than embed_image so NSFW gating works without embedding (98b7146, agents.md 2.3, 3.2)");
    let launcher = FakeWorker::new();
    let sup = WorkerSupervisor::new(launcher.clone(), PathBuf::from("x"), || 120);
    let client = WorkerClient::new(sup.clone());

    let ok = nsfw_gate(true, || {
        client
            .nsfw_check(&[1, 2, 3], "image/webp", 0.8, &CancelToken::none())
            .map(|v| v.dropped)
            .map_err(|e| e.to_string())
    });
    assert_eq!(Ok(()), ok);

    let blocked = nsfw_gate(true, || {
        client
            .nsfw_check(&[0xEE, 2, 3], "image/webp", 0.8, &CancelToken::none())
            .map(|v| v.dropped)
            .map_err(|e| e.to_string())
    });
    assert_eq!(Err(ERR_NSFW_BLOCKED), blocked);
    assert_eq!(2, launcher.seen_count("nsfw_check", None));
    assert_eq!(0, launcher.seen_count("embed_image", None));
    sup.dispose();
}
