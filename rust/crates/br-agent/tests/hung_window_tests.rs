// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! A window that does not answer must neither hold up the guardrail checks for long nor be saved.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use br_agent::guardrails::policy::{GuardReason, GuardrailPolicy};
use br_agent::guardrails::ui_automation::{ANSWER_MS, CONNECT_MS, is_hung, no_answer};
use br_agent::guardrails::{PasswordFieldProbe, WindowInfo};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Controls::{
    LVCF_TEXT, LVCF_WIDTH, LVCOLUMNW, LVIF_TEXT, LVITEMW, LVM_GETITEMCOUNT, LVM_INSERTCOLUMNW,
    LVM_INSERTITEMW, LVS_REPORT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, ES_PASSWORD, MSG, PM_REMOVE, PeekMessageW,
    SendMessageW, WINDOW_STYLE, WS_CHILD, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE,
};
use windows::core::{PCWSTR, PWSTR, w};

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

fn child(class: PCWSTR, style: u32, parent: HWND, at: (i32, i32, i32, i32)) -> HWND {
    // SAFETY: `class` is a static name of a system control and `parent` is a live window of this thread.
    unsafe {
        CreateWindowExW(
            Default::default(),
            class,
            PCWSTR::null(),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style),
            at.0,
            at.1,
            at.2,
            at.3,
            Some(parent),
            None,
            None,
            None,
        )
    }
    .expect("child window")
}

#[test]
fn long_lists_are_skipped_and_password_boxes_in_them_still_found() {
    let _why = br_testwhy::why!("2027-01-03: the password search read every row of a program's lists (604 and 512 rows, 7 to 17 s) and froze that program; lists are skipped, and password boxes are found by their window style");
    const ROWS: i32 = 600;
    let (tx, rx) = mpsc::channel();
    let (stop, stopped) = mpsc::channel::<()>();
    let t = std::thread::spawn(move || {
        // SAFETY: all windows are created, filled, pumped and destroyed on this thread; the texts outlive each call.
        unsafe {
            let top = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, w!("STATIC"), w!("lists"), WS_POPUP | WS_VISIBLE,
                -30_000, -30_000, 600, 400, None, None, None, None,
            )
            .expect("window");
            let list = child(w!("SysListView32"), LVS_REPORT, top, (0, 0, 600, 300));
            let mut text: Vec<u16> = "row\0".encode_utf16().collect();
            for c in 0..8 {
                let col = LVCOLUMNW { mask: LVCF_TEXT | LVCF_WIDTH, cx: 60, pszText: PWSTR(text.as_mut_ptr()), ..Default::default() };
                SendMessageW(list, LVM_INSERTCOLUMNW, Some(WPARAM(c)), Some(LPARAM(&raw const col as isize)));
            }
            for i in 0..ROWS {
                let item = LVITEMW { mask: LVIF_TEXT, iItem: i, pszText: PWSTR(text.as_mut_ptr()), ..Default::default() };
                SendMessageW(list, LVM_INSERTITEMW, None, Some(LPARAM(&raw const item as isize)));
            }
            child(w!("Edit"), ES_PASSWORD as u32, list, (10, 50, 120, 20));
            child(w!("Edit"), ES_PASSWORD as u32, top, (10, 320, 150, 22));
            child(w!("Edit"), 0, top, (200, 320, 170, 24));
            let rows = SendMessageW(list, LVM_GETITEMCOUNT, None, None).0;
            tx.send((top.0 as isize, rows)).expect("send");
            while stopped.try_recv().is_err() {
                let mut m = MSG::default();
                while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&m);
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            let _ = DestroyWindow(top);
        }
    });
    let (hwnd, rows) = rx.recv().expect("hwnd");
    assert_eq!(rows, ROWS as isize);
    let (found, took, silent) = std::thread::spawn(move || {
        // SAFETY: first COM call of this thread.
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let mut p = PasswordFieldProbe::new().expect("PasswordFieldProbe::new");
        let t0 = Instant::now();
        let found = p.find_for(hwnd, "lists");
        (found, t0.elapsed(), p.unanswered())
    })
    .join()
    .expect("probe thread");
    stop.send(()).expect("stop");
    t.join().expect("window thread");
    println!("lists: {took:?}, {found:?}");
    let mut sizes: Vec<_> = found.expect("an answer").iter().map(|r| (r.width(), r.height())).collect();
    sizes.sort_unstable();
    assert_eq!(sizes, [(120, 20), (150, 22)], "both password boxes and nothing else");
    assert!(!silent);
}

#[test]
fn a_busy_program_is_asked_less_and_less_often() {
    let _why = br_testwhy::why!("2027-01-03: a search goes on inside the program after its time limit, so quick retries piled up");
    let waits: Vec<i64> = (1..6).map(PasswordFieldProbe::ask_again_ms).collect();
    assert_eq!(waits, [5_000, 10_000, 20_000, 30_000, 30_000]);
}
