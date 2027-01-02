// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! A window that does not answer must neither hold up the guardrail checks for long nor be saved.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use br_agent::guardrails::policy::{GuardReason, GuardrailPolicy};
use br_agent::guardrails::ui_automation::{ANSWER_MS, CONNECT_MS, is_hung, no_answer};
use br_agent::guardrails::{PasswordFieldProbe, WindowInfo};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE,
};
use windows::core::w;

fn silent_window(alive: Duration) -> (isize, std::thread::JoinHandle<()>) {
    let (tx, rx) = mpsc::channel();
    let t = std::thread::spawn(move || {
        // SAFETY: the names are static and the window is created and destroyed on this thread.
        let h = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("STATIC"),
                w!("silent"),
                WS_POPUP | WS_VISIBLE,
                -30_000,
                -30_000,
                200,
                100,
                None,
                None,
                None,
                None,
            )
        }
        .expect("window");
        tx.send(h.0 as isize).expect("send");
        std::thread::sleep(alive);
        // SAFETY: `h` was created on this thread and is destroyed once.
        let _ = unsafe { DestroyWindow(h) };
    });
    (rx.recv().expect("hwnd"), t)
}

#[test]
fn a_window_that_does_not_answer_is_given_up_quickly() {
    let _why = br_testwhy::why!("2027-01-02: a browser stopped responding and the password search waited for it, so nothing was saved for about 90 s; searches have time limits, hung windows are skipped and count as unanswered");
    std::thread::spawn(|| {
        // SAFETY: first COM call of this thread.
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let mut p = PasswordFieldProbe::new().expect("PasswordFieldProbe::new");
        let (hwnd, t) = silent_window(Duration::from_secs(14));
        let t0 = Instant::now();
        let first = p.find_for(hwnd, "silent");
        let took = t0.elapsed();
        println!("first search {took:?}, found {first:?}, unanswered {}", p.unanswered());
        assert!(p.unanswered(), "the silent window counts as unanswered");
        assert!(took < Duration::from_millis(u64::from(CONNECT_MS + ANSWER_MS) + 1_500), "gave up after {took:?}");
        while !is_hung(hwnd) && t0.elapsed() < Duration::from_secs(12) {
            std::thread::sleep(Duration::from_millis(100));
        }
        println!("hung after {:?}", t0.elapsed());
        if is_hung(hwnd) {
            let mut p = PasswordFieldProbe::new().expect("PasswordFieldProbe::new");
            let t1 = Instant::now();
            assert!(p.find_for(hwnd, "silent").is_none());
            println!("hung search {:?}", t1.elapsed());
            assert!(p.unanswered() && t1.elapsed() < Duration::from_millis(500));
        }
        t.join().expect("window thread");
    })
    .join()
    .expect("probe thread");
}

#[test]
fn only_late_or_timed_out_answers_count_as_silent() {
    let _why = br_testwhy::why!("2027-01-02: a search that fails at once must not stop capture, a search that ran into its limit must");
    assert!(!no_answer(5, Some(0x8004_0201)));
    assert!(no_answer(5, Some(0x8013_1505)));
    assert!(no_answer(u128::from(CONNECT_MS), Some(0x8004_0201)));
    assert!(!no_answer(u128::from(CONNECT_MS), None));
    assert!(no_answer(u128::from(ANSWER_MS), None));
}

#[test]
fn the_frozen_copy_of_a_window_is_hidden() {
    let _why = br_testwhy::why!("2027-01-02: Windows' own copy of a window that does not respond cannot be judged by program, so it is hidden");
    let win = |class: &str, exe: &str| WindowInfo {
        hwnd: 1,
        pid: 2,
        exe_path: exe.into(),
        title: "Page (Not Responding)".into(),
        class_name: class.into(),
    };
    let p = br_contracts::PrivacySettings::default();
    for exe in ["", r"C:\Windows\System32\dwm.exe"] {
        assert_eq!(GuardrailPolicy::match_deny_lists(&win("Ghost", exe), &p), GuardReason::NotResponding);
    }
    assert_eq!(GuardrailPolicy::match_deny_lists(&win("Ghost", r"C:\Apps\ghost.exe"), &p), GuardReason::None);
}
