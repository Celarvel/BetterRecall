// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use std::collections::HashMap;
use std::path::Path;
use std::thread;

use br_contracts::{PrivacySettings, Settings};

use br_agent::guardrails::{
    AudioGate, AudioVerdict, BadgeResult, BrowserBadgeDetector, DeniedTrail, GrabApproval,
    GuardDecision, GuardReason, GuardSnapshot, GuardrailPolicy, GuardrailService, MonitorTop,
    PasswordBoxes, PasswordFieldProbe, ShellSurfaces, UnshownWindow, WindowInfo, WindowInspector, WindowState,
};
use br_agent::native::Rect;
use br_agent::native::{session_locked, session_locked_now};

fn win(exe: &str, title: &str) -> WindowInfo {
    WindowInfo {
        hwnd: 1,
        pid: 42,
        exe_path: exe.to_string(),
        title: title.to_string(),
        class_name: "Chrome_WidgetWin_1".to_string(),
    }
}

fn browser_win(exe: &str, title: &str) -> WindowInfo {
    WindowInfo {
        hwnd: 42,
        pid: 1,
        exe_path: format!(r"C:\Apps\{exe}"),
        title: title.to_string(),
        class_name: "Chrome_WidgetWin_1".to_string(),
    }
}

fn freshness_snap(fg: isize, epoch: i64) -> GuardSnapshot {
    GuardSnapshot {
        taken_at_ms: br_agent::native::tick_count64(),
        foreground: Some(WindowInfo {
            hwnd: fg,
            pid: 1,
            exe_path: r"C:\Tools\notepad.exe".to_string(),
            title: "Doc".to_string(),
            class_name: "Notepad".to_string(),
        }),
        decision: GuardDecision::ALLOWED,
        badge: BadgeResult::NotBrowser,
        any_affinity: false,
        mask_rects: Vec::new(),
        per_monitor: HashMap::new(),
        site: String::new(),
        secrets: None,
        fg_epoch: epoch,
        is_closed_sentinel: false,
        probes_off: false,
    }
}

#[test]
fn process_deny_list() {
    let _why = br_testwhy::why!("PRIVACY: default privacy.denyProcesses list must block password managers and remote desktop while allowing normal apps (agents.md 3.2)");
    let cases = [
        (r"C:\Program Files\KeePassXC\KeePassXC.exe", GuardReason::DenyProcess),
        (r"C:\Windows\System32\mstsc.exe", GuardReason::DenyProcess),
        (r"C:\Tools\notepad.exe", GuardReason::None),
    ];
    let p = PrivacySettings {
        browser_badge_detection: false,
        ..Default::default()
    };
    for (exe, expected) in cases {
        let d = GuardrailPolicy::evaluate(
            Some(&win(exe, "Doc")),
            &p,
            false,
            false,
            BadgeResult::NotChecked,
        );
        assert_eq!(expected == GuardReason::None, d.allow, "exe={exe}");
        assert_eq!(expected, d.reason, "exe={exe}");
    }
}

#[test]
fn path_prefix_matches_on_boundary_only() {
    let _why = br_testwhy::why!("PRIVACY: privacy.denyPathPrefixes must match case-insensitively on directory boundaries so C:\\Secret does not match C:\\SecretStuff (agents.md 3.2)");
    let prefixes = vec![r"C:\Secret".to_string()];
    assert!(GuardrailPolicy::is_denied_path(r"C:\Secret\app.exe", &prefixes));
    assert!(GuardrailPolicy::is_denied_path(r"c:\secret\sub\APP.exe", &prefixes));
    assert!(!GuardrailPolicy::is_denied_path(r"C:\SecretStuff\app.exe", &prefixes));
    assert!(!GuardrailPolicy::is_denied_path("", &prefixes));
}

#[test]
fn denied_exe_checks_both_process_names_and_path_prefixes() {
    let _why = br_testwhy::why!("PRIVACY / bcd1132: is_denied_exe must check both privacy.denyProcesses names and privacy.denyPathPrefixes so background audio deny-checks honor both");
    let p = PrivacySettings {
        deny_processes: vec!["signal".to_string()],
        deny_path_prefixes: vec![r"C:\Private".to_string()],
        ..PrivacySettings::default()
    };
    assert!(GuardrailPolicy::is_denied_exe(r"C:\Apps\Signal.exe", &p));
    assert!(GuardrailPolicy::is_denied_exe(r"C:\Private\voip\call.exe", &p));
    assert!(!GuardrailPolicy::is_denied_exe(r"C:\Apps\notepad.exe", &p));
    assert!(!GuardrailPolicy::is_denied_exe("", &p));
}

#[test]
fn sound_of_a_program_windows_hides_counts_as_excluded() {
    let _why = br_testwhy::why!("0.7.1 R1: with a folder exclusion set, background sound of a program whose path Windows refuses stayed in replays; it now counts as excluded (user decision 2026-12-22)");
    let denied = GuardrailPolicy::is_denied_sound;
    let none = PrivacySettings {
        deny_processes: Vec::new(),
        deny_path_prefixes: Vec::new(),
        ..Default::default()
    };
    let folder = PrivacySettings {
        deny_path_prefixes: vec![r"C:\Private\".to_string()],
        ..none.clone()
    };
    let app = PrivacySettings {
        deny_processes: vec!["signal.exe".to_string()],
        ..none.clone()
    };
    let known = r"C:\Apps\player.exe";
    assert!(!denied("", "", None, &none));
    assert!(!denied("player.exe", "player", None, &none));
    assert!(denied("player.exe", "player", None, &folder), "name only, folder hidden");
    assert!(denied("", "", None, &folder));
    assert!(denied("", "", None, &app));
    assert!(!denied("player.exe", "player", None, &app), "the name is enough for an app exclusion");
    assert!(!denied(known, "player", None, &folder));
    let webview = r"C:\Edge\msedgewebview2.exe";
    assert!(denied(webview, "msedgewebview2", Some(""), &folder), "host app hidden");
    assert!(denied(webview, "chat", Some("chat.exe"), &folder));
    assert!(!denied(webview, "player", Some(known), &folder));
}

#[test]
fn title_patterns_are_case_insensitive_with_globs() {
    let _why = br_testwhy::why!("PRIVACY: privacy.denyTitlePatterns must match case-insensitively with * globs and blank out matched window titles (agents.md 3.2)");
    let pats = vec!["InPrivate".to_string(), "bank*statement".to_string()];
    assert!(GuardrailPolicy::title_matches(
        "New tab - [InPrivate] - Microsoft Edge",
        &pats
    ));
    assert!(GuardrailPolicy::title_matches(
        "My BANK - March Statement.pdf",
        &pats
    ));
    assert!(!GuardrailPolicy::title_matches("Statement of bank", &pats));
    let p_inpriv = PrivacySettings {
        deny_title_patterns: vec!["InPrivate".to_string()],
        ..Default::default()
    };
    assert_eq!("", GuardrailPolicy::filter_title("x - inprivate", &p_inpriv));
    assert_eq!(
        "Inbox",
        GuardrailPolicy::filter_title("Inbox", &PrivacySettings::default())
    );
}

#[test]
fn session_lock_affinity_badge_and_deny_priority() {
    let _why = br_testwhy::why!("PRIVACY: guardrail policy precedence is session lock > no foreground > deny process > display affinity > private/failed badge, honoring per-rule toggles (agents.md 3.2)");
    let p = PrivacySettings::default();
    let chrome = win(r"C:\Program Files\Google\Chrome\Application\chrome.exe", "Google");
    let onepass = win(r"C:\x\1Password.exe", "Doc");

    type Case<'a> = (Option<&'a WindowInfo>, bool, bool, BadgeResult, bool, GuardReason);
    let cases: &[Case] = &[
        (Some(&chrome), true, false, BadgeResult::NoBadge, false, GuardReason::SessionLocked),
        (None, false, false, BadgeResult::NoBadge, false, GuardReason::NoForeground),
        (Some(&onepass), false, true, BadgeResult::Private, false, GuardReason::DenyProcess),
        (Some(&chrome), false, true, BadgeResult::NoBadge, false, GuardReason::DisplayAffinity),
        (Some(&chrome), false, false, BadgeResult::Private, false, GuardReason::PrivateBadge),
        (Some(&chrome), false, false, BadgeResult::CheckFailed, false, GuardReason::BadgeCheckFailed),
        (Some(&chrome), false, false, BadgeResult::NotChecked, false, GuardReason::BadgeCheckFailed),
        (Some(&chrome), false, false, BadgeResult::NoBadge, true, GuardReason::None),
    ];
    for &(w, locked, affinity, badge, allow, reason) in cases {
        let d = GuardrailPolicy::evaluate(w, &p, locked, affinity, badge);
        assert_eq!(allow, d.allow, "reason={reason:?}");
        assert_eq!(reason, d.reason);
    }

    let off = PrivacySettings {
        pause_on_lock: false,
        honor_display_affinity: false,
        browser_badge_detection: false,
        ..Default::default()
    };
    assert!(
        GuardrailPolicy::evaluate(Some(&chrome), &off, true, true, BadgeResult::CheckFailed).allow
    );
}

#[test]
fn site_from_address_bar_keeps_the_host_only() {
    let _why = br_testwhy::why!("PRIVACY / S2-5 (a9a7222): scheme-less URLs with colons in path or query were dropped; site_from_address must keep host only and strip paths, queries, and internal URLs");
    let cases = [
        ("github.com/Celarvel/BetterRecall", "github.com"),
        ("https://www.Example.org/a?b=c#d", "example.org"),
        ("http://localhost:5173/app", "localhost"),
        ("localhost:8080", "localhost"),
        ("mail.google.com", "mail.google.com"),
        ("acme invoice 4471", ""),
        ("chrome://settings", ""),
        ("edge://newtab", ""),
        ("file:///C:/x.pdf", ""),
        ("about:blank", ""),
        ("invoice", ""),
        ("github.com/org/repo/issues?q=is:open", "github.com"),
        ("en.wikipedia.org/wiki/Category:Rust", "en.wikipedia.org"),
        ("accounts.google.com/signin?continue=https://mail.google.com", "accounts.google.com"),
        ("localhost:8080/a?x=y:z", "localhost"),
        ("mailto:bob@example.com", ""),
        ("", ""),
    ];
    for (text, site) in cases {
        assert_eq!(
            site,
            GuardrailPolicy::site_from_address(Some(text)),
            "text={text}"
        );
    }
}

#[test]
fn guard_tolerates_events_after_dispose_and_double_dispose() {
    let _why = br_testwhy::why!("77a1eb7: late foreground events or a second stop after GuardrailService::stop must be ignored without panicking or deadlocking");
    let g = GuardrailService::new(
        Settings::default,
        || false,
        Vec::new,
        Path::new(r"C:\nowhere"),
    );
    g.stop();
    g.refresh();
    g.on_foreground_event();
    g.stop();
}

#[test]
fn root_name_private_tag() {
    let _why = br_testwhy::why!("PRIVACY: BrowserBadgeDetector must flag Chromium, Edge, Brave, and localized private browsing root window names without false positives (agents.md 3.2)");
    let cases = [
        (Some("New Tab - Google Chrome (Incognito)"), true),
        (Some("Bing and 2 more pages - Personal - Microsoft Edge (InPrivate)"), true),
        (Some("Start - Brave [Private]"), true),
        (Some("Neuer Tab - Google Chrome (Inkognito)"), true),
        (Some("Docs - Google Chrome"), false),
        (Some("Budget (draft) - Google Chrome"), false),
        (Some(""), false),
        (None, false),
    ];
    for (name, expected) in cases {
        assert_eq!(
            expected,
            BrowserBadgeDetector::root_name_is_private(name),
            "name={name:?}"
        );
    }
}

#[test]
fn no_toolbar_result() {
    let _why = br_testwhy::why!("PRIVACY: toolbar-less browser windows (PWA, DevTools, PiP) allow only when root name is non-empty and non-private; empty or missing root fails closed (agents.md 3.2)");
    let cases = [
        (Some("Mail - Outlook"), BadgeResult::NoBadge),
        (Some("DevTools - example.com/"), BadgeResult::NoBadge),
        (Some("Picture in picture"), BadgeResult::NoBadge),
        (Some("YouTube - Google Chrome (Incognito)"), BadgeResult::Private),
        (Some(""), BadgeResult::CheckFailed),
        (None, BadgeResult::CheckFailed),
    ];
    for (root, expected) in cases {
        assert_eq!(
            expected,
            BrowserBadgeDetector::no_toolbar_result(root),
            "root={root:?}"
        );
    }
}

#[test]
fn failed_uia_search_fails_closed() {
    let _why = br_testwhy::why!("PRIVACY: UI Automation badge search errors must fail closed as CheckFailed instead of allowing capture (agents.md 3.2)");
    assert_eq!(
        BadgeResult::NoBadge,
        BrowserBadgeDetector::search_error_result(true, BadgeResult::NoBadge)
    );
    assert_eq!(
        BadgeResult::CheckFailed,
        BrowserBadgeDetector::search_error_result(false, BadgeResult::NoBadge)
    );
    assert!(windows::core::Error::empty().code().is_ok());
    assert!(
        !windows::core::Error::from_hresult(windows::core::HRESULT(0x80131505u32 as i32))
            .code()
            .is_ok()
    );
}

#[test]
fn edge_badge_name_is_matched() {
    let _why = br_testwhy::why!("PRIVACY: Edge's UIA badge label 'InPrivate browsing' must remain in BADGE_NAMES so InPrivate windows are blocked (agents.md 3.2)");
    assert!(BrowserBadgeDetector::BADGE_NAMES.contains(&"InPrivate browsing"));
}

#[test]
fn session_lock_state() {
    let _why = br_testwhy::why!("PRIVACY: WTS session lock decoding must treat locked flags or non-active session states as locked and unknown flags as None (agents.md 3.2)");
    assert_eq!(Some(true), session_locked(0, 0));
    assert_eq!(Some(false), session_locked(0, 1));
    assert_eq!(Some(true), session_locked(4, 1));
    assert_eq!(None, session_locked(0, -1));
}

#[test]
fn query_answers_on_this_session() {
    let _why = br_testwhy::why!("SAFETY: sole test exercising unsafe WTSQuerySessionInformationW WTSINFOEXW byte-offset parsing in session_locked_now (agents.md 3.2)");
    assert!(session_locked_now().is_some());
}

#[test]
fn failed_password_search_returns_null() {
    let _why = br_testwhy::why!("SAFETY: PasswordFieldProbe::find_for on a nonexistent HWND must return None cleanly without COM failure or panic");
    let handle = thread::spawn(|| {
        // SAFETY: initializes COM as MTA on this spawned test thread for UI Automation.
        let com = unsafe {
            windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_MULTITHREADED,
            )
        }
        .is_ok();
        let mut p = PasswordFieldProbe::new().expect("PasswordFieldProbe::new");
        let res = p.find_for(0x7FFF_0F01, "");
        drop(p);
        if com {
            // SAFETY: paired with CoInitializeEx on this thread after `p` is dropped.
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
        res
    });
    let res = handle.join().expect("probe thread");
    assert!(res.is_none());
}

#[test]
fn password_warning_is_rate_limited_and_fires_first() {
    let _why = br_testwhy::why!("documented: password-field detection warning fires immediately on first hit and is rate-limited to once per 10 minutes (agents.md 3.2)");
    assert!(GuardrailService::warn_due(i64::MIN, 5));
    assert!(GuardrailService::warn_due(i64::MIN, i64::MIN + 1));
    assert!(!GuardrailService::warn_due(1_000, 1_000 + 599_999));
    assert!(GuardrailService::warn_due(1_000, 1_000 + 600_000));
}

#[test]
fn audio_verdict_follows_the_guard_snapshot() {
    let _why = br_testwhy::why!("PRIVACY: audio_now_pure must block denied or closed guard snapshots, allow NoForeground, and return Unknown when fg_epoch advances (agents.md 3.2)");
    let fg = WindowInfo {
        hwnd: 42,
        pid: 1,
        exe_path: r"C:\Windows\System32\mstsc.exe".to_string(),
        title: "Remote Desktop".to_string(),
        class_name: "Cls".to_string(),
    };
    let snap = |d: GuardDecision, epoch: i64| GuardSnapshot {
        taken_at_ms: br_agent::native::tick_count64(),
        foreground: Some(fg.clone()),
        decision: d,
        badge: BadgeResult::NotBrowser,
        any_affinity: false,
        mask_rects: Vec::new(),
        per_monitor: HashMap::new(),
        site: String::new(),
        secrets: None,
        fg_epoch: epoch,
        is_closed_sentinel: false,
        probes_off: false,
    };

    assert_eq!(
        AudioVerdict {
            gate: AudioGate::Blocked,
            app: "mstsc".to_string(),
            epoch: 3,
            hwnd: 42,
        },
        GuardrailService::audio_now_pure(
            &snap(GuardDecision::deny(GuardReason::DenyProcess), 3),
            3
        )
    );
    assert_eq!(
        AudioGate::Blocked,
        GuardrailService::audio_now_pure(
            &snap(GuardDecision::deny(GuardReason::PrivateBadge), 3),
            3
        )
        .gate
    );
    assert_eq!(
        AudioGate::Blocked,
        GuardrailService::audio_now_pure(
            &snap(GuardDecision::deny(GuardReason::DisplayAffinity), 3),
            3
        )
        .gate
    );
    assert_eq!(
        AudioGate::Blocked,
        GuardrailService::audio_now_pure(&GuardSnapshot::closed(), 3).gate
    );
    assert_eq!(
        AudioVerdict {
            gate: AudioGate::Allowed,
            app: "mstsc".to_string(),
            epoch: 3,
            hwnd: 42,
        },
        GuardrailService::audio_now_pure(&snap(GuardDecision::ALLOWED, 3), 3)
    );
    assert_eq!(
        AudioGate::Allowed,
        GuardrailService::audio_now_pure(
            &snap(GuardDecision::deny(GuardReason::NoForeground), 3),
            3
        )
        .gate
    );
    assert_eq!(
        AudioVerdict {
            gate: AudioGate::Unknown,
            app: "mstsc".to_string(),
            epoch: 4,
            hwnd: 0,
        },
        GuardrailService::audio_now_pure(&snap(GuardDecision::ALLOWED, 3), 4)
    );
    assert_eq!(
        AudioVerdict {
            gate: AudioGate::Unknown,
            app: "mstsc".to_string(),
            epoch: 5,
            hwnd: 0,
        },
        GuardrailService::audio_now_pure(&snap(GuardDecision::ALLOWED, 3), 5)
    );
}

#[test]
fn snapshot_of_the_current_foreground_is_used() {
    let _why = br_testwhy::why!("PRIVACY: fresh_for_grab must accept a live GuardSnapshot whose foreground HWND and fg_epoch match the capture grab (agents.md 3.2)");
    let s = freshness_snap(100, 7);
    let r = GuardrailService::fresh_for_grab(&s, 7, 100);
    assert_eq!(s.taken_at_ms, r.taken_at_ms);
    assert_eq!(s.decision, r.decision);
    assert_eq!(s.fg_epoch, r.fg_epoch);
    assert!(!r.is_closed_sentinel);
}

#[test]
fn foreground_change_after_the_scan_started_denies() {
    let _why = br_testwhy::why!("PRIVACY: fresh_for_grab must deny with ForegroundChanged if foreground HWND or fg_epoch changed after the guardrail scan started (agents.md 3.2)");
    let s = freshness_snap(100, 7);
    let r = GuardrailService::fresh_for_grab(&s, 8, 100);
    assert!(!r.decision.allow);
    assert_eq!(GuardReason::ForegroundChanged, r.decision.reason);
    let r = GuardrailService::fresh_for_grab(&s, 7, 200);
    assert!(!r.decision.allow);
    assert_eq!(GuardReason::ForegroundChanged, r.decision.reason);
}

#[test]
fn closed_snapshot_stays_closed() {
    let _why = br_testwhy::why!("PRIVACY: GuardSnapshot::closed fail-closed sentinel must stay denied through fresh_for_grab (agents.md 3.2)");
    let closed = GuardSnapshot::closed();
    let r = GuardrailService::fresh_for_grab(&closed, 0, 0);
    assert!(r.is_closed_sentinel);
    assert!(!r.decision.allow);
    assert_eq!(GuardReason::NoForeground, r.decision.reason);
}

#[test]
fn queued_grab_is_refused_when_the_guard_state_changed_or_it_is_old() {
    let _why = br_testwhy::why!("s20 A1: a screenshot approved for an allowed window was taken after an excluded window came to front or after a display outage; approval_holds must refuse it on any foreground, guard, layout or age change");
    let mut s = freshness_snap(100, 7);
    s.per_monitor.insert(
        3,
        MonitorTop {
            monitor: 3,
            window: None,
            denied_visible: false,
        },
    );
    let a = GrabApproval {
        at_ms: 1_000,
        fg_epoch: 7,
        hwnd: 100,
        monitor: 3,
        bounds: Rect::new(0, 0, 1920, 1080),
        mask_only: false,
    };
    let max = GuardrailService::GRAB_MAX_AGE_MS;
    let holds = GuardrailService::approval_holds;
    assert!(holds(&a, &s, &[], 7, 100, 1_000));
    assert!(holds(&a, &s, &[], 7, 100, 1_000 + max));
    assert!(!holds(&a, &s, &[], 7, 100, 1_001 + max), "too old");
    assert!(!holds(&a, &s, &[], 8, 100, 1_000), "foreground event");
    assert!(!holds(&a, &s, &[], 7, 200, 1_000), "other window in front");
    assert!(!holds(&a, &GuardSnapshot::closed(), &[], 7, 100, 1_000), "no guard scan");
    assert!(!holds(&GrabApproval { monitor: 4, ..a }, &s, &[], 7, 100, 1_000), "layout changed");

    let mut denied = s.clone();
    denied.decision = GuardDecision::deny(GuardReason::DenyTitle);
    assert!(!holds(&a, &denied, &[], 7, 100, 1_000), "denied since");
    let mask_only = GrabApproval { mask_only: true, ..a };
    assert!(holds(&mask_only, &denied, &[], 7, 100, 1_000), "mask refresh runs while denied");
    denied.per_monitor.get_mut(&3).expect("entry").denied_visible = true;
    assert!(!holds(&mask_only, &denied, &[], 7, 100, 1_000), "denied window on this screen");

    let trail = [Rect::new(1900, 0, 2000, 100)];
    assert!(!holds(&a, &s, &trail, 7, 100, 1_000), "s20 G11: denied window was just here");
    let right = GrabApproval { bounds: Rect::new(2000, 0, 3920, 1080), ..a };
    assert!(holds(&right, &s, &trail, 7, 100, 1_000), "other screen");
}

#[test]
fn denied_window_stays_masked_where_it_was_for_half_a_second() {
    let _why = br_testwhy::why!("s20 A9/G11: a denied window that was dragged, closed or minimized showed up beside its mask because masks came from a scan up to 500 ms old; DeniedTrail masks every place it was seen in the last KEEP_MS");
    let a = Rect::new(0, 0, 100, 100);
    let b = Rect::new(50, 50, 150, 150);
    let mut t = DeniedTrail::default();
    t.scanned(&[(7, a)], 1_000);
    assert_eq!(vec![a], t.refresh(1_000, |_| Some(a)), "not moved");
    assert_eq!(
        vec![Rect::new(0, 0, 150, 150)],
        t.refresh(1_100, |_| Some(b)),
        "old and new place while it moves"
    );
    assert_eq!(vec![b], t.refresh(1_700, |_| Some(b)), "old place expired");

    assert_eq!(vec![b], t.refresh(1_800, |_| None), "closing animation");
    t.scanned(&[], 1_900);
    t.scanned(&[], 2_100);
    assert_eq!(
        vec![b],
        t.refresh(2_400, |_| Some(b)),
        "kept from the scan that missed it, however old the last look was"
    );
    assert!(t.refresh(2_401, |_| Some(b)).is_empty(), "gone for KEEP_MS");
}

fn unshown(hwnd: isize, state: WindowState, certain: bool) -> [UnshownWindow; 1] {
    [UnshownWindow { hwnd, state, certain }]
}

#[test]
fn denied_window_is_hidden_on_its_way_from_and_to_the_taskbar() {
    let _why = br_testwhy::why!("hand check r2 replay-box: an excluded window that was minimized, restored or brought back by Win+D showed beside or without its black box for up to 0.3 s, because Windows draws it outside its bounds on the way and unshown windows were not watched; every change between shown and minimized, cloaked or hidden masks everything for KEEP_MS from the first look");
    let everything = br_agent::native::MASK_EVERYTHING;
    let place = Rect::new(100, 100, 900, 700);
    for away in [WindowState::Minimized, WindowState::Cloaked, WindowState::Hidden] {
        let mut t = DeniedTrail::default();
        t.scanned(&[(7, place)], 1_000);
        t.scanned_unshown(&[], &[], 1_000);
        let look = |t: &mut DeniedTrail, state, at| {
            t.note_states(at, |_| state, |_| true);
            t.refresh(at, |_| Some(place))
        };
        assert_eq!(vec![place], look(&mut t, WindowState::Shown, 1_010));
        assert_eq!(vec![everything], look(&mut t, away, 1_020), "{away:?}: on its way out");
        t.scanned(&[], 1_100);
        t.scanned_unshown(&unshown(7, away, true), &[], 1_100);
        assert_eq!(vec![everything], look(&mut t, away, 1_520), "{away:?}");
        for at in [1_600, 2_100, 2_600] {
            t.scanned(&[], at);
            t.scanned_unshown(&unshown(7, away, true), &[], at);
            assert!(look(&mut t, away, at).is_empty(), "{away:?}: nothing is black while it is away");
        }
        assert_eq!(vec![everything], look(&mut t, WindowState::Shown, 2_616), "{away:?}: first look, before any scan");
        t.scanned(&[(7, place)], 2_650);
        t.scanned_unshown(&[], &[], 2_650);
        assert_eq!(vec![everything], look(&mut t, WindowState::Shown, 3_116));
        assert_eq!(vec![place], look(&mut t, WindowState::Shown, 3_117), "only its box after KEEP_MS");
    }

    let mut t = DeniedTrail::default();
    t.scanned_unshown(&unshown(7, WindowState::Minimized, true), &[], 900);
    t.scanned(&[(7, place)], 1_000);
    assert_eq!(vec![everything], t.refresh(1_000, |_| Some(place)), "the scan saw it first");

    let mut t = DeniedTrail::default();
    t.scanned(&[(7, place)], 1_000);
    t.note_states(1_010, |_| WindowState::Hidden, |_| false);
    assert_eq!(vec![place], t.refresh(1_010, |_| None), "a menu or tooltip keeps only its box");
}

#[test]
fn minimized_browser_window_known_to_be_normal_is_left_alone() {
    let _why = br_testwhy::why!("hand check r2 replay-box: browser windows cannot be probed while minimized, so an unknown one counts as private, but one that was seen open and normal must not turn the replay black");
    let place = Rect::new(100, 100, 900, 700);
    let everything = br_agent::native::MASK_EVERYTHING;
    let mut t = DeniedTrail::default();
    t.scanned_unshown(&[], &[8], 500);
    for at in [1_000, 1_500] {
        t.scanned(&[], at);
        t.scanned_unshown(&unshown(8, WindowState::Minimized, false), &[], at);
    }
    t.note_states(1_600, |_| WindowState::Shown, |_| true);
    assert!(t.refresh(1_600, |_| Some(place)).is_empty(), "known to be normal");
    assert!(!t.has_thumbnails());
    t.scanned_unshown(&unshown(9, WindowState::Minimized, false), &[], 1_650);
    assert!(t.has_thumbnails());
    t.note_states(1_700, |_| WindowState::Shown, |_| true);
    assert_eq!(vec![everything], t.refresh(1_700, |_| Some(place)), "never checked while shown");

    let mut t = DeniedTrail::default();
    t.scanned_unshown(&[], &[8], 0);
    t.forget_allowed();
    t.scanned_unshown(&unshown(8, WindowState::Minimized, false), &[], 10);
    assert!(t.has_thumbnails(), "allowed before private window detection was turned on");
}

#[test]
fn window_pictures_of_the_shell_are_hidden_while_a_denied_window_exists() {
    let _why = br_testwhy::why!("hand check r2 replay-box: Alt+Tab showed a readable thumbnail of an excluded window for as long as it was open; the switcher, Task View and taskbar previews are masked while a denied window is shown, minimized or cloaked, and KEEP_MS after they close");
    let r = Rect::new(0, 0, 500, 300);
    let mut t = DeniedTrail::default();
    assert!(!t.has_thumbnails());
    for (state, on_a_desktop) in [
        (WindowState::Minimized, true),
        (WindowState::Cloaked, true),
        (WindowState::Shown, true),
        (WindowState::Hidden, false),
    ] {
        t.scanned_unshown(&unshown(7, state, true), &[], 0);
        assert_eq!(on_a_desktop, t.has_thumbnails(), "{state:?}");
    }
    let mut t = DeniedTrail::default();
    t.scanned_unshown(&unshown(7, WindowState::Hidden, false), &[], 0);
    t.note_states(10, |_| WindowState::Shown, |_| true);
    assert!(t.refresh(10, |_| Some(r)).is_empty(), "a hidden window nobody watched");
    t.note_surfaces(&[r], 1_000);
    t.note_surfaces(&[r], 5_000);
    t.scanned(&[], 5_100);
    assert_eq!(vec![r], t.refresh(5_500, |_| None), "closing animation");
    assert!(t.refresh(5_501, |_| None).is_empty());
}

#[test]
fn unshown_windows_are_judged_without_a_probe() {
    let _why = br_testwhy::why!("hand check r2 replay-box: minimized windows were skipped by the guard scan, so nothing knew that a restored window was excluded; excluded ones are certain, browser and unresolved Store windows stay unchecked, others are left alone");
    let p = PrivacySettings {
        deny_processes: vec!["signal.exe".to_string()],
        ..Default::default()
    };
    let judge = |exe: &str, title: &str| {
        WindowInspector::judge_unshown(&browser_win(exe, title), &p, false, true)
    };
    assert_eq!(Some(true), judge("Signal.exe", "Signal"));
    assert_eq!(Some(true), judge("firefox.exe", "Mozilla Firefox Private Browsing"));
    assert_eq!(Some(false), judge("chrome.exe", "News - Google Chrome"));
    assert_eq!(None, judge("notepad.exe", "notes"));
    let mut store = browser_win("ApplicationFrameHost.exe", "Mail");
    store.class_name = WindowInspector::STORE_FRAME_CLASS.to_string();
    assert_eq!(Some(false), WindowInspector::judge_unshown(&store, &p, false, true));

    let frame = WindowInspector::STORE_FRAME_CLASS;
    assert!(WindowInspector::counts_unchecked(WindowState::Minimized, frame));
    assert!(!WindowInspector::counts_unchecked(WindowState::Cloaked, frame), "suspended apps are always there");
    assert!(WindowInspector::counts_unchecked(WindowState::Cloaked, "Chrome_WidgetWin_1"), "another desktop");
}

struct OffScreen(windows::Win32::Foundation::HWND);

impl OffScreen {
    fn new(class: windows::core::PCWSTR, title: windows::core::PCWSTR, size: i32) -> Self {
        use windows::Win32::Graphics::Dwm::{DWMWA_TRANSITIONS_FORCEDISABLED, DwmSetWindowAttribute};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, RegisterClassW, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
        };
        unsafe extern "system" fn proc(
            h: windows::Win32::Foundation::HWND,
            m: u32,
            a: windows::Win32::Foundation::WPARAM,
            b: windows::Win32::Foundation::LPARAM,
        ) -> windows::Win32::Foundation::LRESULT {
            // SAFETY: forwards the message parameters verbatim.
            unsafe { DefWindowProcW(h, m, a, b) }
        }
        // SAFETY: the names are static, the window stays on this thread and Drop destroys it.
        unsafe {
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(proc), lpszClassName: class, ..Default::default() });
            let h = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, class, title, WS_POPUP, -30_000, -30_000, size, size, None, None, None, None,
            )
            .expect("window");
            let off = windows::core::BOOL(1);
            let _ = DwmSetWindowAttribute(h, DWMWA_TRANSITIONS_FORCEDISABLED, (&raw const off).cast(), 4);
            Self(h)
        }
    }

    fn show(&self, how: windows::Win32::UI::WindowsAndMessaging::SHOW_WINDOW_CMD) {
        // SAFETY: the window belongs to this thread.
        let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::ShowWindow(self.0, how) };
    }

    fn id(&self) -> isize {
        self.0.0 as isize
    }
}

impl Drop for OffScreen {
    fn drop(&mut self) {
        // SAFETY: the window belongs to this thread.
        let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::DestroyWindow(self.0) };
    }
}

static SHELL_WINDOWS: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn quiet_guard(settings: Settings) -> std::sync::Arc<GuardrailService> {
    GuardrailService::new(move || settings.clone(), || false, Vec::new, Path::new("K:/none"))
}

#[test]
fn switcher_window_is_found_by_the_look_of_a_frame() {
    let _why = br_testwhy::why!("hand check r2 replay-box: EnumWindows does not list the window of Task View, so the guard could not see it; ShellSurfaces must find a shown one, ignore a leftover that cannot show a picture (off screen, a few pixels, transparent), and must not count the taskbar, the desktop or File Explorer");
    use windows::Win32::Foundation::COLORREF;
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongPtrW, LWA_ALPHA, SW_HIDE, SW_SHOWNOACTIVATE, SetLayeredWindowAttributes, SetWindowLongPtrW,
        WS_EX_LAYERED,
    };
    use windows::core::w;
    let _one = SHELL_WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
    let everything = vec![br_agent::native::MASK_EVERYTHING];
    let any = ShellSurfaces::counting_off_screen();
    let h = OffScreen::new(w!("MultitaskingViewFrame"), w!(""), 50);
    assert_eq!(WindowState::Hidden, WindowInspector::state(h.id()));
    assert!(!WindowInspector::is_main_window(h.id()));
    h.show(SW_SHOWNOACTIVATE);
    assert_eq!(WindowState::Shown, WindowInspector::state(h.id()));
    assert_eq!(everything, any.visible());
    assert_ne!(everything, ShellSurfaces::default().visible(), "off every monitor");
    // SAFETY: the window belongs to this thread.
    unsafe {
        SetWindowLongPtrW(h.0, GWL_EXSTYLE, GetWindowLongPtrW(h.0, GWL_EXSTYLE) | WS_EX_LAYERED.0 as isize);
        SetLayeredWindowAttributes(h.0, COLORREF(0), 0, LWA_ALPHA).expect("alpha");
    }
    assert_ne!(everything, any.visible(), "transparent");
    h.show(SW_HIDE);
    let id = h.id();
    drop(h);
    assert_eq!(WindowState::Gone, WindowInspector::state(id));
    let small = OffScreen::new(w!("MultitaskingViewFrame"), w!(""), 8);
    small.show(SW_SHOWNOACTIVATE);
    assert_ne!(everything, any.visible(), "a few pixels");
    for plain in ["Shell_TrayWnd", "Progman", "WorkerW", "CabinetWClass", "#32768"] {
        assert!(ShellSurfaces::is_plain(plain), "{plain}");
    }
    assert!(!ShellSurfaces::is_plain("XamlExplorerHostIslandWindow"));
}

#[test]
fn denied_rects_looks_at_the_real_windows_each_time() {
    let _why = br_testwhy::why!("hand check r2 replay-box: the rules for minimized windows and for Alt+Tab only help if denied_rects() asks Windows at every frame; without note_states a minimized window, and without note_surfaces an open switcher, was in the replay");
    use windows::Win32::UI::WindowsAndMessaging::{SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE};
    use windows::core::w;
    let _one = SHELL_WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
    let everything = br_agent::native::MASK_EVERYTHING;
    let place = Rect::new(-30_000, -30_000, -29_950, -29_950);

    let g = quiet_guard(Settings::default());
    let h = OffScreen::new(w!("BrTestDenied"), w!("denied"), 50);
    h.show(SW_SHOWNOACTIVATE);
    g.set_denied_for_test(&[(h.id(), place)]);
    assert_eq!(vec![place], g.denied_rects(), "control: only its box");
    h.show(SW_SHOWMINNOACTIVE);
    assert_eq!(WindowState::Minimized, WindowInspector::state(h.id()));
    assert_eq!(vec![everything], g.denied_rects(), "minimized");

    let g = quiet_guard(Settings::default());
    g.set_shell_for_test(ShellSurfaces::counting_off_screen());
    let shown = OffScreen::new(w!("BrTestDenied"), w!("denied"), 50);
    shown.show(SW_SHOWNOACTIVATE);
    g.set_denied_for_test(&[(shown.id(), place)]);
    assert_eq!(vec![place], g.denied_rects(), "control: no switcher");
    let switcher = OffScreen::new(w!("MultitaskingViewFrame"), w!(""), 50);
    switcher.show(SW_SHOWNOACTIVATE);
    assert!(g.denied_rects().contains(&everything), "switcher open");
}

#[test]
fn window_that_opens_without_focus_gets_its_box_at_once() {
    let _why = br_testwhy::why!("hand check r2 replay-box: only a change of the window in front woke the guard, so the popup of an excluded program had no box until the next scan, up to 500 ms; the show event judges it at once");
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNOACTIVATE;
    use windows::core::w;
    let h = OffScreen::new(w!("BrTestPopup"), w!("zebra popup"), 50);
    h.show(SW_SHOWNOACTIVATE);
    let mut s = Settings::default();
    let allowed = quiet_guard(s.clone());
    allowed.on_window_shown(h.id());
    assert!(allowed.denied_rects().is_empty(), "a normal window gets no box");
    s.privacy.deny_title_patterns = vec!["zebra".to_string()];
    let g = quiet_guard(s);
    g.on_window_shown(h.id());
    assert_eq!(vec![Rect::new(-30_000, -30_000, -29_950, -29_950)], g.denied_rects());
}

#[test]
fn excluded_page_in_a_background_tab_counts_for_alt_tab() {
    let _why = br_testwhy::why!("hand check r2 replay-box: Alt+Tab can show a picture of an Edge tab that is not in front, and nothing compared the titles of the tab windows with the excluded titles");
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNOACTIVATE;
    use windows::core::w;
    let tab = OffScreen::new(w!("Windows.Internal.Shell.TabProxyWindow"), w!("My quokkabank page 7731"), 50);
    tab.show(SW_SHOWNOACTIVATE);
    let with = |t: &str| PrivacySettings { deny_title_patterns: vec![t.to_string()], ..Default::default() };
    assert!(ShellSurfaces::denied_tab(&with("quokkabank page 7731")));
    assert!(!ShellSurfaces::denied_tab(&with("quokkabank page 9999")));
    assert!(!ShellSurfaces::denied_tab(&with(" ")));
    let mut t = DeniedTrail::default();
    t.note_denied_tab(true);
    assert!(t.has_thumbnails());
}

#[test]
fn surface_that_stays_open_is_reported_after_half_a_minute() {
    let _why = br_testwhy::why!("hand check r2 replay-box review: a switcher window that Explorer never closed kept the replay black and stopped saving without a trace; one unbroken surface is reported after SURFACE_STUCK_MS, a new one starts again");
    let since = GuardrailService::surface_since(0, true, 1_000);
    assert_eq!(1_000, since);
    assert_eq!(1_000, GuardrailService::surface_since(since, true, 40_000));
    assert_eq!(0, GuardrailService::surface_since(since, false, 40_500));
    assert!(!quiet_guard(Settings::default()).surface_stuck());
}

#[test]
fn scans_of_the_guard_thread_do_not_break_an_open_surface() {
    let _why = br_testwhy::why!("hand check r2 replay-box: the alert for a switcher window that stays open never came; besides the pause, the time must start at the first scan that sees it, stay over later scans and end when it closes");
    use std::time::Duration;
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, SW_HIDE, SW_SHOWNOACTIVATE,
    };
    use windows::core::w;
    let _one = SHELL_WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
    let mut s = Settings::default();
    s.privacy.browser_badge_detection = false;
    s.privacy.record_site = false;
    s.privacy.redact_passwords = false;
    s.privacy.deny_processes = Vec::new();
    s.privacy.deny_path_prefixes = Vec::new();
    s.privacy.deny_title_patterns = vec!["okapi thread window".to_string()];
    let denied = OffScreen::new(w!("BrTestDenied"), w!("okapi thread window"), 50);
    denied.show(SW_SHOWNOACTIVATE);
    let switcher = OffScreen::new(w!("MultitaskingViewFrame"), w!(""), 50);
    switcher.show(SW_SHOWNOACTIVATE);
    let g = quiet_guard(s);
    g.set_shell_for_test(ShellSurfaces::counting_off_screen());
    g.start();
    // LOCK: the guard thread reads the titles of windows of this thread, which only answers while it takes messages.
    let wait = |ms: u64| {
        let end = std::time::Instant::now() + Duration::from_millis(ms);
        while std::time::Instant::now() < end {
            let mut m = MSG::default();
            // SAFETY: `m` is a valid out-pointer and only messages of this thread are taken.
            while unsafe { PeekMessageW(&mut m, None, 0, 0, PM_REMOVE) }.as_bool() {
                // SAFETY: `m` was filled by PeekMessageW.
                unsafe { DispatchMessageW(&m) };
            }
            thread::sleep(Duration::from_millis(2));
        }
    };
    let until = |want: bool| {
        (0..100).any(|_| {
            wait(50);
            g.surface_open_since().is_some() == want
        })
    };
    assert!(until(true), "seen by a scan");
    let first = g.surface_open_since();
    wait(1_300);
    assert_eq!(first, g.surface_open_since(), "later scans keep the start");
    switcher.show(SW_HIDE);
    assert!(until(false), "closed");
    g.stop();
}

#[test]
fn background_browser_window_is_hidden_unless_its_probe_says_normal() {
    let _why = br_testwhy::why!("PRIVACY: visible background browser windows must be black-masked unless badge probe returns NoBadge or NotBrowser; failures fail closed (agents.md 3.2)");
    let cases = [
        (BadgeResult::Private, true),
        (BadgeResult::CheckFailed, true),
        (BadgeResult::NotChecked, true),
        (BadgeResult::NoBadge, false),
        (BadgeResult::NotBrowser, false),
    ];
    for (result, hidden) in cases {
        assert_eq!(
            hidden,
            GuardrailPolicy::hides_browser_window(
                &browser_win("chrome.exe", "Some page"),
                Some(|_| result),
            )
        );
        assert_eq!(hidden, GuardrailPolicy::badge_hides(result));
    }
}

#[test]
fn no_ui_automation_hides_every_titled_browser_window_only() {
    let _why = br_testwhy::why!("PRIVACY: when UI Automation is unavailable, every titled browser window must be masked while non-browser or untitled windows stay visible (agents.md 3.2)");
    assert!(GuardrailPolicy::hides_browser_window::<fn(isize) -> BadgeResult>(
        &browser_win("msedge.exe", "Some page"),
        None,
    ));
    assert!(!GuardrailPolicy::hides_browser_window::<fn(isize) -> BadgeResult>(
        &browser_win("notepad.exe", "Some page"),
        None,
    ));
    assert!(!GuardrailPolicy::hides_browser_window::<fn(isize) -> BadgeResult>(
        &browser_win("chrome.exe", ""),
        None,
    ));
    assert!(!GuardrailPolicy::hides_browser_window(
        &browser_win("notepad.exe", "Some page"),
        Some(|_| BadgeResult::CheckFailed),
    ));
}

#[test]
fn store_app_windows_are_judged_by_the_app_inside_the_frame() {
    let _why = br_testwhy::why!("s20 G5: Store app windows were seen as ApplicationFrameHost.exe, so excluding the real program did nothing; the core window's process is used, the frame host when there is none, and old exclusions of the frame host still work");
    use br_agent::guardrails::WindowInspector;
    let frame = WindowInspector::STORE_FRAME_CLASS;
    assert_eq!(20, WindowInspector::app_pid_with(frame, 10, || 20));
    assert_eq!(10, WindowInspector::app_pid_with(frame, 10, || 0));
    assert_eq!(10, WindowInspector::app_pid_with("Notepad", 10, || 20));

    let calc = WindowInfo {
        class_name: frame.to_string(),
        ..win(r"C:\Program Files\WindowsApps\Calc_1\CalculatorApp.exe", "Calculator")
    };
    let deny = |names: &[&str], folders: &[&str]| {
        let p = PrivacySettings {
            deny_processes: names.iter().map(|s| s.to_string()).collect(),
            deny_path_prefixes: folders.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        };
        GuardrailPolicy::match_deny_lists(&calc, &p)
    };
    assert_eq!(GuardReason::None, deny(&[], &[]));
    assert_eq!(GuardReason::DenyProcess, deny(&["CalculatorApp.exe"], &[]));
    assert_eq!(GuardReason::DenyPath, deny(&[], &[r"C:\Program Files\WindowsApps\Calc_1"]));
    assert_eq!(GuardReason::DenyProcess, deny(&["ApplicationFrameHost.exe"], &[]));
}

#[test]
fn unreadable_program_path_fails_closed_only_when_a_rule_needs_it() {
    let _why = br_testwhy::why!("s20 G17: a window whose program path Windows refuses to give was captured although it was excluded; the listed file name is matched, and a rule that cannot be checked denies an open window");
    let rules = |names: &[&str], folders: &[&str]| PrivacySettings {
        deny_processes: names.iter().map(|s| s.to_string()).collect(),
        deny_path_prefixes: folders.iter().map(|s| s.to_string()).collect(),
        ..Default::default()
    };
    let hit = |exe: &str, p: &PrivacySettings| GuardrailPolicy::match_deny_lists(&win(exe, "Doc"), p);
    let by_name = rules(&["KeePass.exe", r"C:\Tools\vault.exe"], &[]);
    assert_eq!(GuardReason::DenyProcess, hit("KeePass.exe", &by_name));
    assert_eq!(GuardReason::DenyProcess, hit("vault.exe", &by_name), "folder unknown");
    assert_eq!(GuardReason::None, hit("regedit.exe", &by_name), "elevated tools stay captured");
    assert_eq!(GuardReason::DenyProcess, hit("", &by_name), "no name at all");
    let by_folder = rules(&[], &[r"C:\Private"]);
    assert_eq!(GuardReason::DenyPath, hit("regedit.exe", &by_folder), "folder unknown");
    assert_eq!(GuardReason::None, hit(r"C:\Windows\regedit.exe", &by_folder));
    assert_eq!(GuardReason::None, hit("", &rules(&[], &[])));

    let stored = WindowInfo { pid: 0, ..win("notepad", "Doc") };
    assert_eq!(
        GuardReason::None,
        GuardrailPolicy::match_deny_lists(&stored, &by_folder),
        "a stored capture only has the app name"
    );
    let me = std::process::id();
    assert!(br_agent::native::list_processes().iter().any(|(pid, name)| *pid == me && !name.is_empty()));
}

#[test]
fn d1_path_cache_keyed_by_pid_and_creation_time() {
    let _why = br_testwhy::why!("PRIVACY / D1 (8bfca25): Windows PID reuse let a denied app inherit a cached allowed path; cache must key on (pid, creation_time) and skip failed lookups (agents.md 5)");
    use br_agent::guardrails::WindowInspector;
    use std::sync::atomic::{AtomicUsize, Ordering as O};
    WindowInspector::clear_path_cache();
    let pid = 99_999;
    let path_calls = AtomicUsize::new(0);
    let path_of = |p: &'static str| {
        let calls = &path_calls;
        move |_| {
            calls.fetch_add(1, O::SeqCst);
            Some(p.to_string())
        }
    };

    let p1 = WindowInspector::process_path_with(pid, |_| Some(1000), path_of(r"C:\App\allowed.exe"));
    assert_eq!(r"C:\App\allowed.exe", p1);
    assert_eq!(1, path_calls.load(O::SeqCst));

    let p2 = WindowInspector::process_path_with(pid, |_| Some(1000), path_of(r"C:\App\wrong.exe"));
    assert_eq!(r"C:\App\allowed.exe", p2);
    assert_eq!(1, path_calls.load(O::SeqCst));

    let p3 = WindowInspector::process_path_with(pid, |_| Some(2000), path_of(r"C:\App\denied.exe"));
    assert_eq!(r"C:\App\denied.exe", p3);
    assert_eq!(2, path_calls.load(O::SeqCst));

    let failed = WindowInspector::process_path_with(pid + 1, |_| Some(3000), |_| None);
    assert_eq!("", failed);
    let later = WindowInspector::process_path_with(pid + 1, |_| Some(3000), path_of(r"C:\App\x.exe"));
    assert_eq!(r"C:\App\x.exe", later);
}

#[test]
fn root_name_private_tag_in_the_middle_and_firefox() {
    let _why = br_testwhy::why!("PRIVACY / 1b63af3: Edge, Firefox, and localized private tags mid-title or with zero-width spaces were missed; root_name_is_private must detect them without false positives");
    let cases = [
        ("Bing - [InPrivate] - Microsoft\u{200B} Edge", true),
        ("Bing - InPrivate - Microsoft Edge", true),
        ("New Tab - Google Chrome (Incognito\u{200B})", true),
        ("Example \u{2014} Mozilla Firefox Private Browsing", true),
        ("Example - Mozilla Firefox (Private Browsing)", true),
        ("Tab mới - Google Chrome (Ẩn danh)", true),
        ("New Private Tab - Brave", false),
        ("Private equity news - Google Chrome", false),
        ("Example \u{2014} Mozilla Firefox", false),
    ];
    for (name, expected) in cases {
        assert_eq!(
            expected,
            BrowserBadgeDetector::root_name_is_private(Some(name)),
            "name={name:?}"
        );
    }
}

#[test]
fn avatar_button_name_marks_a_private_window() {
    let _why = br_testwhy::why!("PRIVACY / 1b63af3: Brave private windows (BraveAvatarToolbarButton / You're Private) and localized private avatars bypassed badge detection (agents.md 5)");
    for name in [
        "You're Private",
        "You\u{2019}re Private",
        "Incognito",
        "Incognito (2)",
        "InPrivate browsing",
        "Ẩn danh (2)",
        "Navigation privée",
    ] {
        assert!(BrowserBadgeDetector::avatar_name_is_private(name), "{name:?}");
    }
    for name in ["Minh", "Person 1", "Work (Sync is paused)", ""] {
        assert!(!BrowserBadgeDetector::avatar_name_is_private(name), "{name:?}");
    }
    assert!(BrowserBadgeDetector::AVATAR_CLASSES.contains(&"BraveAvatarToolbarButton"));
}

#[test]
fn badge_cache_rechecks_on_title_change() {
    let _why = br_testwhy::why!("PRIVACY / 1b63af3: NoBadge cache must expire at NO_BADGE_TTL_MS or on title change while Private stays cached permanently for that window (agents.md 3.2)");
    let ttl = BrowserBadgeDetector::NO_BADGE_TTL_MS;
    assert!(BrowserBadgeDetector::cached_still_good(BadgeResult::NoBadge, ttl - 1, true));
    assert!(!BrowserBadgeDetector::cached_still_good(BadgeResult::NoBadge, ttl, true));
    assert!(!BrowserBadgeDetector::cached_still_good(BadgeResult::NoBadge, 0, false));
    assert!(!BrowserBadgeDetector::cached_still_good(BadgeResult::CheckFailed, 0, false));
    assert!(
        BrowserBadgeDetector::cached_still_good(BadgeResult::Private, 0, false),
        "private stays private"
    );
}

#[test]
fn badge_title_change_settles_before_recheck() {
    let _why = br_testwhy::why!("32f5002: rapid tab title updates triggered constant UIA badge walks; NoBadge title changes settle for 1000 ms while CheckFailed rechecks immediately (agents.md 5)");
    assert!(BrowserBadgeDetector::title_settling(BadgeResult::NoBadge, 0));
    assert!(BrowserBadgeDetector::title_settling(BadgeResult::NoBadge, 999));
    assert!(!BrowserBadgeDetector::title_settling(BadgeResult::NoBadge, 1_000));
    assert!(!BrowserBadgeDetector::title_settling(BadgeResult::CheckFailed, 0));
    assert!(!BrowserBadgeDetector::title_settling(BadgeResult::NotBrowser, 0));
}

#[test]
fn badge_walk_skips_web_content() {
    let _why = br_testwhy::why!("32f5002: UIA badge walk descended into web DOM (Document, Chrome_RenderWidgetHostHWND, BraveTab) spiking CPU; prune_subtree must skip web content (agents.md 5)");
    let document = windows::Win32::UI::Accessibility::UIA_DocumentControlTypeId.0;
    let pane = windows::Win32::UI::Accessibility::UIA_PaneControlTypeId.0;
    assert!(BrowserBadgeDetector::prune_subtree(document, ""));
    assert!(BrowserBadgeDetector::prune_subtree(pane, "Chrome_RenderWidgetHostHWND"));
    assert!(!BrowserBadgeDetector::prune_subtree(pane, "BrowserView"));
    assert!(BrowserBadgeDetector::prune_subtree(50019, "BraveTab"));
}

#[test]
fn badge_walk_marks_private_elements() {
    let _why = br_testwhy::why!("PRIVACY / 32f5002: UIA badge element check must flag private avatar and toolbar views while ignoring benign text like 'Privacy settings' (agents.md 3.2)");
    assert!(BrowserBadgeDetector::element_marks_private(
        "AvatarToolbarButton",
        "Incognito (2)"
    ));
    assert!(BrowserBadgeDetector::element_marks_private(
        "BraveAvatarToolbarButton",
        "You\u{2019}re Private"
    ));
    assert!(!BrowserBadgeDetector::element_marks_private(
        "AvatarToolbarButton",
        "Work"
    ));
    assert!(BrowserBadgeDetector::element_marks_private("View", "InPrivate"));
    assert!(!BrowserBadgeDetector::element_marks_private(
        "View",
        "Privacy settings"
    ));
}

#[test]
fn password_fields_are_searched_while_a_protected_window_is_visible() {
    let _why = br_testwhy::why!("D-15 C5: while a window that forbids screenshots was visible, the password fields of the window in front were not searched, so the replay showed them without a box; the search goes on");
    assert!(GuardrailService::password_fields_wanted(&GuardDecision::ALLOWED));
    assert!(GuardrailService::password_fields_wanted(&GuardDecision::deny(GuardReason::DisplayAffinity)));
    assert!(!GuardrailService::password_fields_wanted(&GuardDecision::deny(GuardReason::DenyProcess)));
    assert!(!GuardrailService::password_fields_wanted(&GuardDecision::deny(GuardReason::SessionLocked)));
}

#[test]
fn a_failed_password_search_keeps_the_boxes_of_the_same_window_for_a_while() {
    let _why = br_testwhy::why!("Optiplex hibernate 2026-12-24: one failed search dropped the password boxes already known and looked again only 5 s later, so the fields were saved and recorded without a box; the boxes stay for the same window, title and place for up to a minute, and three quick tries follow before the 5 s pace returns");
    let field = Rect::new(10, 10, 90, 30);
    let place = Some(Rect::new(0, 0, 800, 600));
    let known = Some(vec![field]);
    let clock = std::cell::Cell::new(0i64);
    let tried = std::cell::Cell::new(0);
    let now = || (clock.get(), clock.get());
    let look = |b: &mut PasswordBoxes, at: i64, hwnd: isize, title: &str, bounds: Option<Rect>, answer: Option<Vec<Rect>>| {
        clock.set(at);
        b.find(&now, hwnd, title, bounds, || {
            tried.set(tried.get() + 1);
            answer
        })
    };
    let found = || {
        let mut b = PasswordBoxes::default();
        assert_eq!(known, look(&mut b, 0, 1, "Sign in", place, known.clone()));
        assert!(!b.failed());
        assert_eq!(known, look(&mut b, 5_000, 1, "Sign in", place, None));
        assert!(b.failed());
        b
    };

    let mut b = found();
    tried.set(0);
    for at in (5_500..60_000).step_by(500) {
        assert_eq!(known, look(&mut b, at, 1, "Sign in", place, None), "{at}");
    }
    assert_eq!(3 + 10, tried.get(), "three quick tries, then every 5 s");
    assert_eq!(None, look(&mut b, 60_000, 1, "Sign in", place, None), "not for ever");
    assert_eq!(known, look(&mut b, 65_000, 1, "Sign in", place, known.clone()));
    assert!(!b.failed());

    assert_eq!(None, look(&mut found(), 5_500, 1, "Sign in", Some(Rect::new(50, 0, 850, 600)), None), "moved");
    assert_eq!(None, look(&mut found(), 5_500, 1, "Sign in", None, None), "closed");
    assert_eq!(None, look(&mut found(), 5_500, 2, "Sign in", place, None), "another window");
    let mut b = found();
    look(&mut b, 6_000, 1, "Inbox", place, None);
    assert_eq!(None, look(&mut b, 7_000, 1, "Inbox", place, None), "another page");
}

#[test]
fn time_asleep_does_not_age_the_kept_password_boxes() {
    let _why = br_testwhy::why!("review of the failed password search: the minute for which known boxes stay counted time asleep, so the first failed search after a hibernate dropped them, the case the boxes are kept for; it counts time awake, and a search still runs right after waking");
    let place = Some(Rect::new(0, 0, 800, 600));
    let known = Some(vec![Rect::new(10, 10, 90, 30)]);
    let clock = std::cell::Cell::new((0i64, 0i64));
    let tried = std::cell::Cell::new(0);
    let look = |b: &mut PasswordBoxes, at: (i64, i64), bounds: Option<Rect>, asleep: i64, answer: Option<Vec<Rect>>| {
        clock.set(at);
        b.find(&|| clock.get(), 1, "Sign in", bounds, || {
            tried.set(tried.get() + 1);
            let (ticks, awake) = clock.get();
            clock.set((ticks + asleep, awake));
            answer
        })
    };

    let mut b = PasswordBoxes::default();
    look(&mut b, (0, 0), place, 0, known.clone());
    assert_eq!(known, look(&mut b, (300_000, 1_000), place, 0, None), "asleep between two searches");
    assert_eq!(2, tried.get(), "a search right after waking");
    assert_eq!(known, look(&mut b, (358_999, 59_999), place, 0, None));
    assert_eq!(None, look(&mut b, (359_000, 60_000), place, 0, None), "60 s awake");

    let mut b = PasswordBoxes::default();
    look(&mut b, (0, 0), place, 0, known.clone());
    assert_eq!(known, look(&mut b, (5_000, 5_000), place, 300_000, None), "asleep during the search");
    assert_eq!(known, look(&mut b, (305_500, 5_500), place, 0, None));
    assert_eq!(None, look(&mut b, (360_000, 60_000), place, 0, None), "60 s awake");

    let mut b = PasswordBoxes::default();
    look(&mut b, (0, 0), None, 0, known.clone());
    assert_eq!(None, look(&mut b, (5_000, 5_000), None, 0, None), "a window without a known place");
}

#[test]
fn password_search_due_rules() {
    let _why = br_testwhy::why!("documented: PasswordFieldProbe re-runs every 5 s while a password is visible and after 1 s idle when none is visible (32f5002, agents.md 3.2)");
    assert!(PasswordFieldProbe::due(false, false, 0, 0));
    assert!(!PasswordFieldProbe::due(true, true, 4_999, 0));
    assert!(PasswordFieldProbe::due(true, true, 5_000, 0));
    assert!(!PasswordFieldProbe::due(true, false, 10_000, 500));
    assert!(PasswordFieldProbe::due(true, false, 10_000, 1_000));
    assert!(!PasswordFieldProbe::due(true, false, 200, 1_000));
}

#[test]
fn brave_window_without_profile_button_counts_as_unchecked() {
    let _why = br_testwhy::why!("PRIVACY / f505945: Brave private windows slipped through the 0.4.5 badge walk when no profile button was seen; missing avatar on Brave must count as unchecked (agents.md 5)");
    assert!(BrowserBadgeDetector::brave_avatar_missing(true, false, false));
    assert!(!BrowserBadgeDetector::brave_avatar_missing(true, true, false));
    assert!(!BrowserBadgeDetector::brave_avatar_missing(true, false, true));
    assert!(!BrowserBadgeDetector::brave_avatar_missing(false, false, false));
}

#[test]
fn paused_checks_mask_every_browser_window() {
    let _why = br_testwhy::why!("PRIVACY / f505945: while browser badge checks are paused (NotChecked), every browser window must be masked while non-browsers stay unmasked");
    let brave = browser_win("brave.exe", "Some page - Brave");
    assert!(GuardrailPolicy::hides_browser_window(&brave, Some(|_| BadgeResult::NotChecked)));
    let notepad = win("notepad.exe", "notes.txt - Notepad");
    assert!(!GuardrailPolicy::hides_browser_window(&notepad, Some(|_| BadgeResult::NotChecked)));
}

#[test]
fn paused_probe_snapshot_is_rejected_by_fresh_for_grab() {
    let _why = br_testwhy::why!("PRIVACY / 37076dd: a snapshot taken with probes_off was accepted when capture resumed; fresh_for_grab must return closed sentinel when probes_off is set (agents.md 5)");
    let mut snap = freshness_snap(100, 1);
    snap.probes_off = true;
    let out = GuardrailService::fresh_for_grab(&snap, 1, 100);
    assert!(out.is_closed_sentinel);
    assert!(!out.decision.allow);
}

#[test]
fn localized_firefox_private_windows_and_more_chromium_browsers_are_recognised() {
    let _why = br_testwhy::why!("s20 G3: private windows of non-English Firefox and of Yandex, Coc Coc, Whale and Comet were captured; Firefox titles are matched in the browser's language and those browsers get the badge check");
    let p = PrivacySettings::default();
    let private = [
        "Seite \u{2014} Mozilla Firefox Privater Modus",
        "Page \u{2014} Mozilla Firefox \u{2014} Navigation privée",
        "Trang \u{2014} Mozilla Firefox Duyệt web riêng tư",
        "Página \u{2014} Mozilla Firefox Navegação privativa",
        "Página \u{2014} Mozilla Firefox (Navegación privada)",
        "Страница \u{2014} Mozilla Firefox \u{2014} Приватный просмотр",
        "ページ \u{2014} Mozilla Firefox プライベートブラウジング",
        "페이지 \u{2014} Mozilla Firefox 사생활 보호 모드",
        "页面 \u{2014} Mozilla Firefox 隐私浏览",
        "Mozilla Firefox Privater Modus",
        "Check \u{2014} Tor Browser",
    ];
    for title in private {
        let w = win(r"C:\Apps\firefox.exe", title);
        assert!(GuardrailPolicy::is_private_firefox(&w), "{title}");
        let d = GuardrailPolicy::evaluate(Some(&w), &p, false, false, BadgeResult::NotBrowser);
        assert_eq!(GuardReason::PrivateBadge, d.reason, "{title}");
        assert!(GuardrailPolicy::hides_browser_window::<fn(isize) -> BadgeResult>(&w, None));
        assert_eq!(
            AudioGate::Blocked,
            GuardrailService::static_audio_gate(Some(&w), &p, false, false)
        );
    }
    for title in [
        "Private equity news \u{2014} Mozilla Firefox",
        "Navigation privée - Wikipédia \u{2014} Mozilla Firefox",
        "Mozilla Firefox",
        "Seite \u{2014} LibreWolf",
        "",
    ] {
        let w = win(r"C:\Apps\firefox.exe", title);
        assert!(
            GuardrailPolicy::evaluate(Some(&w), &p, false, false, BadgeResult::NotBrowser).allow,
            "{title}"
        );
        assert!(!GuardrailPolicy::hides_browser_window(&w, Some(|_| BadgeResult::NoBadge)));
    }
    assert!(!GuardrailPolicy::is_private_firefox(&win(
        r"C:\Apps\notepad.exe",
        "Notes \u{2014} Privat"
    )));
    for exe in ["browser.exe", "Whale.exe", "comet.exe", "chrome.exe"] {
        assert!(GuardrailPolicy::is_chromium_browser(exe), "{exe}");
        let w = win(&format!(r"C:\Apps\{exe}"), "News");
        assert!(GuardrailPolicy::evaluate(Some(&w), &p, false, false, BadgeResult::NoBadge).allow);
    }
    for name in [
        "Новая вкладка - Yandex (Инкогнито)",
        "Nova guia - Google Chrome (Navegação anônima)",
        "新标签页 - Google Chrome (无痕模式)",
    ] {
        assert!(BrowserBadgeDetector::root_name_is_private(Some(name)), "{name}");
    }
    assert!(!BrowserBadgeDetector::avatar_name_is_private("Anonymous"));
}

#[test]
fn places_of_denied_windows_are_forgotten_without_a_reader() {
    let _why = br_testwhy::why!("s20 A9: with capture paused nobody read the trail, so every place of every denied window was kept until the agent stopped; each scan must drop old places");
    let mut t = DeniedTrail::default();
    for i in 0..100 {
        let r = Rect::new(i, 0, i + 100, 100);
        t.scanned(&[(i as isize, r), (1_000, r)], i64::from(i) * 1_000);
    }
    assert!(t.tracked() <= 4, "{}", t.tracked());
}

#[test]
fn untitled_browser_popups_follow_the_window_that_owns_them() {
    let _why = br_testwhy::why!("s20 G4: context menus and address bar lists of a private window have no title and were treated as not private, so they stayed unmasked; hides_popup_or_window must ask the owner window");
    let menu = browser_win("chrome.exe", "");
    let owned = || Some((77, "News - Google Chrome".to_string()));
    for (res, hidden) in [(BadgeResult::Private, true), (BadgeResult::NoBadge, false)] {
        let mut asked = 0;
        let got = GuardrailPolicy::hides_popup_or_window(
            &menu,
            owned,
            Some(|h| {
                asked = h;
                res
            }),
        );
        assert_eq!(hidden, got);
        assert_eq!(77, asked, "the owner is checked, not the popup");
    }
    assert!(!GuardrailPolicy::hides_popup_or_window(
        &menu,
        || None,
        Some(|_| BadgeResult::Private)
    ));

    let popup = browser_win("firefox.exe", "");
    let own = |t: &'static str| move || Some((77, t.to_string()));
    let none = None::<fn(isize) -> BadgeResult>;
    assert!(GuardrailPolicy::hides_popup_or_window(
        &popup,
        own("Seite \u{2014} Mozilla Firefox Privater Modus"),
        none
    ));
    assert!(!GuardrailPolicy::hides_popup_or_window(
        &popup,
        own("Seite \u{2014} Mozilla Firefox"),
        none
    ));
}

#[test]
fn only_windows_without_the_browser_name_count_as_private_extras() {
    let _why = br_testwhy::why!("s20 G4: picture-in-picture and undocked DevTools of an Incognito window were captured; they count as private while a private window is open, but a normal full-screen window of that browser must not");
    let private = "New tab - Google Chrome";
    for extra in ["Picture in picture", "DevTools - example.com/", ""] {
        assert!(!BrowserBadgeDetector::same_browser_name(extra, private), "{extra}");
    }
    assert!(BrowserBadgeDetector::same_browser_name("Video - YouTube - Google Chrome", private));
    assert!(BrowserBadgeDetector::same_browser_name(
        "Film - Personal - Microsoft\u{200B} Edge",
        "Bing - [InPrivate] - Microsoft Edge"
    ));
}

#[test]
fn popup_inherits_check_failed_and_not_checked_from_owner() {
    let _why = br_testwhy::why!("PRIVACY / 37076dd: browser popups inherited only Private from owner window; owner_hides_popup must also inherit CheckFailed and NotChecked (agents.md 5)");
    assert_eq!(
        Some(BadgeResult::Private),
        BrowserBadgeDetector::owner_hides_popup(BadgeResult::Private)
    );
    assert_eq!(
        Some(BadgeResult::CheckFailed),
        BrowserBadgeDetector::owner_hides_popup(BadgeResult::CheckFailed)
    );
    assert_eq!(
        Some(BadgeResult::NotChecked),
        BrowserBadgeDetector::owner_hides_popup(BadgeResult::NotChecked)
    );
    assert_eq!(None, BrowserBadgeDetector::owner_hides_popup(BadgeResult::NoBadge));
    assert_eq!(None, BrowserBadgeDetector::owner_hides_popup(BadgeResult::NotBrowser));
}

#[test]
fn static_gate_blocks_a_denied_process_without_a_scan() {
    let _why = br_testwhy::why!("PRIVACY / A6 (d014279): static_audio_gate must immediately block denied processes before the async UIA scan finishes (agents.md 3.2)");
    let p = Settings::default().privacy;
    let keepass = win(r"C:\Apps\KeePass.exe", "Database");
    assert_eq!(
        AudioGate::Blocked,
        GuardrailService::static_audio_gate(Some(&keepass), &p, false, false)
    );
    let notepad = win(r"C:\Windows\notepad.exe", "notes.txt");
    assert_eq!(
        AudioGate::Allowed,
        GuardrailService::static_audio_gate(Some(&notepad), &p, false, false)
    );
}

#[test]
fn static_gate_is_unknown_for_chromium_with_badge_detection() {
    let _why = br_testwhy::why!("PRIVACY / A6 (d014279): static_audio_gate must return Unknown for Chromium browsers when browser_badge_detection is on until UIA scan resolves (agents.md 3.2)");
    let mut p = Settings::default().privacy;
    p.browser_badge_detection = true;
    let chrome = browser_win("chrome.exe", "News - Google Chrome");
    assert_eq!(
        AudioGate::Unknown,
        GuardrailService::static_audio_gate(Some(&chrome), &p, false, false)
    );
    p.browser_badge_detection = false;
    assert_eq!(
        AudioGate::Allowed,
        GuardrailService::static_audio_gate(Some(&chrome), &p, false, false)
    );
}

#[test]
fn audio_now_uses_the_event_window_label_not_the_old_snapshot() {
    let _why = br_testwhy::why!("PRIVACY / A6 (d014279): audio_now_with_event must use the matching FgEvent gate and app label immediately on foreground change instead of the stale snapshot (agents.md 3.2)");
    let old = GuardSnapshot {
        foreground: Some(win(r"C:\Apps\teams.exe", "Call")),
        fg_epoch: 3,
        decision: GuardDecision::ALLOWED,
        ..freshness_snap(1, 3)
    };
    let ev = br_agent::guardrails::FgEvent {
        epoch: 4,
        hwnd: 77,
        app: "KeePass".to_string(),
        gate: AudioGate::Blocked,
    };
    let v = GuardrailService::audio_now_with_event(&old, 4, Some(&ev));
    assert_eq!(AudioGate::Blocked, v.gate);
    assert_eq!("KeePass", v.app);
    assert_eq!(77, v.hwnd);
    let v = GuardrailService::audio_now_with_event(&old, 5, Some(&ev));
    assert_eq!(AudioGate::Unknown, v.gate);
    let v = GuardrailService::audio_now_with_event(&old, 3, Some(&ev));
    assert_eq!(AudioGate::Allowed, v.gate);
    assert_eq!("teams", v.app);
}

#[test]
fn guard_reason_index_is_unique_and_below_count() {
    let _why = br_testwhy::why!("documented: C6 (3a0a9e3) per-reason guardrail skip counters index a fixed array of GuardReason::COUNT; every variant index must be unique and in bounds");
    use std::collections::HashSet;
    let mut seen = HashSet::new();
    for r in GuardReason::ALL {
        let idx = r.index();
        assert!(idx < GuardReason::COUNT, "{r:?} index {idx} >= {}", GuardReason::COUNT);
        assert!(seen.insert(idx), "duplicate index {idx} for {r:?}");
    }
    assert_eq!(seen.len(), GuardReason::COUNT);
}

#[test]
fn guard_reason_names_are_kebab_and_unique() {
    let _why = br_testwhy::why!("documented: C6 (3a0a9e3) GuardReason::as_str names are exported in diag and status telemetry and must stay unique kebab-case keys (agents.md 3.2)");
    use std::collections::HashSet;
    let mut seen = HashSet::new();
    for r in GuardReason::ALL {
        let name = r.as_str();
        assert!(!name.is_empty());
        assert!(
            name.bytes()
                .all(|b| b.is_ascii_lowercase() || b == b'-')
                && !name.starts_with('-')
                && !name.ends_with('-')
                && !name.contains("--"),
            "not kebab-case: {name}"
        );
        assert!(seen.insert(name), "duplicate name {name}");
    }
    assert_eq!(seen.len(), GuardReason::COUNT);
}

struct HiddenDesktop {
    desktop: isize,
    page: isize,
    popup: isize,
    pump: u32,
}

fn popup_over_password_page(tx: std::sync::mpsc::Sender<HiddenDesktop>) {
    use windows::Win32::System::StationsAndDesktops::{
        CreateDesktopW, DESKTOP_CONTROL_FLAGS, SetThreadDesktop,
    };
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DispatchMessageW, ES_PASSWORD, GetMessageW, MSG, WINDOW_EX_STYLE,
        WINDOW_STYLE, WS_CHILD, WS_POPUP, WS_VISIBLE,
    };
    use windows::core::{PCWSTR, w};

    let name: Vec<u16> = format!("br-test-{}\0", std::process::id()).encode_utf16().collect();
    // SAFETY: the desktop name is NUL-terminated and outlives the call; the thread owns no windows yet when it moves there.
    let desktop = unsafe {
        let d = CreateDesktopW(
            PCWSTR(name.as_ptr()),
            PCWSTR::null(),
            None,
            DESKTOP_CONTROL_FLAGS(0),
            0x1000_0000,
            None,
        )
        .expect("CreateDesktopW");
        SetThreadDesktop(d).expect("SetThreadDesktop");
        d
    };
    let make = |class, title, style, r: (i32, i32, i32, i32), parent| {
        // SAFETY: predefined window classes, static strings and a parent created on this thread.
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                title,
                style | WS_VISIBLE,
                r.0,
                r.1,
                r.2,
                r.3,
                parent,
                None,
                None,
                None,
            )
        }
        .expect("CreateWindowExW")
    };
    let page = make(w!("STATIC"), w!("Sign in"), WS_POPUP, (100, 100, 600, 400), None);
    let password = WS_CHILD | WINDOW_STYLE(ES_PASSWORD as u32);
    make(w!("EDIT"), w!(""), password, (40, 200, 200, 30), Some(page));
    let popup = make(w!("STATIC"), w!("Restore pages?"), WS_POPUP, (500, 120, 180, 90), Some(page));
    tx.send(HiddenDesktop {
        desktop: desktop.0 as isize,
        page: page.0 as isize,
        popup: popup.0 as isize,
        // SAFETY: GetCurrentThreadId has no preconditions.
        pump: unsafe { GetCurrentThreadId() },
    })
    .ok();
    let mut msg = MSG::default();
    // SAFETY: `msg` is a valid stack out-pointer; the loop ends with WM_QUIT.
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        // SAFETY: `msg` was filled by GetMessageW.
        unsafe { DispatchMessageW(&msg) };
    }
}

#[test]
fn a_password_box_behind_a_popup_is_found() {
    let _why = br_testwhy::why!("R5 capture 1: the password box in a browser window was not covered while a bubble such as Restore pages? was in front; the window that owns the popup is searched too");
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
    use windows::Win32::System::StationsAndDesktops::{CloseDesktop, HDESK, SetThreadDesktop};
    use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_QUIT};

    let (tx, rx) = std::sync::mpsc::channel();
    let pump = thread::spawn(move || popup_over_password_page(tx));
    let HiddenDesktop { desktop, page, popup, pump: pump_id } =
        rx.recv().expect("windows on the hidden desktop");
    let found = thread::spawn(move || {
        // SAFETY: this new thread owns no windows; `desktop` stays open until both threads have ended.
        unsafe { SetThreadDesktop(HDESK(desktop as *mut _)) }.expect("SetThreadDesktop");
        // SAFETY: initializes COM as MTA on this spawned test thread for UI Automation.
        let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
        let mut p = PasswordFieldProbe::new().expect("PasswordFieldProbe::new");
        let direct = p.find_for(page, "Sign in");
        let behind = p.find_for(popup, "Restore pages?");
        drop(p);
        if com {
            // SAFETY: paired with CoInitializeEx on this thread after `p` is dropped.
            unsafe { CoUninitialize() };
        }
        (direct, behind)
    })
    .join();
    // SAFETY: the pump thread has a message queue, because it created windows.
    unsafe { PostThreadMessageW(pump_id, WM_QUIT, Default::default(), Default::default()) }.ok();
    pump.join().expect("pump thread");
    // SAFETY: both threads that used the desktop have ended.
    unsafe { CloseDesktop(HDESK(desktop as *mut _)) }.ok();
    let (direct, behind) = found.expect("probe thread");
    let direct = direct.expect("search of the page itself");
    assert_eq!(direct.len(), 1);
    assert_eq!(behind, Some(direct));
}

#[test]
fn excluded_programs_and_folders_ignore_the_case_of_every_letter() {
    let _why = br_testwhy::why!("sweep 26 A4: an excluded folder or program typed with an accented letter in the other case was not excluded, only A to Z were compared without case");
    let list = |s: &str| vec![s.to_string()];
    assert!(GuardrailPolicy::is_denied_path("D:\\\u{1EA2}nh\\app.exe", &list("d:\\\u{1EA3}nh")));
    assert!(!GuardrailPolicy::is_denied_path("D:\\\u{1EA2}nh2\\app.exe", &list("d:\\\u{1EA3}nh")));
    assert!(GuardrailPolicy::is_denied_process("C:\\\u{00DC}ber.exe", &list("\u{00FC}ber")));
}
