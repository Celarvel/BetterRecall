// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use br_contracts::{
    CoreHostOptions, DataPaths, EmbeddingInfo, InstallLayout, PipeNames, PurgeNotice, PurgeScope,
    Settings, StorageSettings, StorageUse,
};
use br_core::{AgentControl, CancelToken, CoreHost, SettingsStore};
use chrono::{DateTime, Duration as ChronoDuration, FixedOffset, TimeZone, Utc};

use br_agent::host::{
    AgentHost, AgentOptions, PauseController, ReadGate, StartupRegistration,
    UNLOCK_GRACE_MS, UiPresence, UiRelock,
    StorageGuard, StorageStore,
};
use br_agent::util::{AgentLog, RetryBackoff};

use common::{FakeStore, RealStore, TempDir, new_screen_capture};

fn real_home() -> PathBuf {
    let local = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Users\Default\AppData\Local"));
    local.join("BetterRecall")
}

#[test]
fn installed_folder_keeps_the_plain_names_others_get_their_own() {
    let _why = br_testwhy::why!("c22f453 / bbb4259: dev/test agents shared installed mutex and quit event; default home keeps plain names while other homes get SHA-256 scoped names");
    let real = real_home();
    let real_slash = PathBuf::from(format!("{}\\", real.display()));
    assert!(DataPaths::is_default_home(&real_slash));
    assert_eq!(PipeNames::AGENT_MUTEX, PipeNames::agent_mutex_for(&real));
    assert_eq!(
        PipeNames::AGENT_QUIT_EVENT,
        PipeNames::agent_quit_event_for(&real)
    );

    let dev = Path::new(r"K:\scratch\betterrecall-dev-home");
    assert!(!DataPaths::is_default_home(dev));
    assert!(
        PipeNames::agent_mutex_for(dev).starts_with(&format!("{}.", PipeNames::AGENT_MUTEX))
    );
    assert_ne!(
        PipeNames::agent_mutex_for(dev),
        PipeNames::agent_mutex_for(Path::new(r"K:\scratch\other"))
    );
    assert_eq!(
        PipeNames::agent_quit_event_for(dev),
        PipeNames::agent_quit_event_for(Path::new(r"k:\scratch\betterrecall-dev-home\"))
    );
}

#[test]
fn only_the_installed_layout_registers_autostart() {
    let _why = br_testwhy::why!("c22f453: dev/test agents overwrote HKCU Run autostart; only an installed layout with .install marker on the default home may register autostart");
    let dir = TempDir::new("installed-check");
    let install_dir = dir.path();

    assert!(!StartupRegistration::is_installed_with_default_check(
        install_dir,
        true
    ));
    assert!(!StartupRegistration::is_installed_with_default_check(
        install_dir,
        false
    ));

    fs::write(install_dir.join(InstallLayout::INSTALL_MARKER), "0.3.0-dev\n").unwrap();
    assert!(StartupRegistration::is_installed_with_default_check(
        install_dir,
        true
    ));
    assert!(!StartupRegistration::is_installed_with_default_check(
        install_dir,
        false
    ));

    assert!(!StartupRegistration::is_installed(
        install_dir,
        Path::new(r"K:\scratch\h")
    ));
    let real = real_home();
    let unmarked = dir.path().join("unmarked");
    fs::create_dir_all(&unmarked).unwrap();
    assert!(!StartupRegistration::is_installed(&unmarked, &real));
    assert!(StartupRegistration::is_installed(install_dir, &real));
}

#[test]
fn autostart_exe_always_returns_agent_exe() {
    let _why = br_testwhy::why!("documented: HKCU Run autostart points directly to BetterRecall.Agent.exe in the install folder (agents.md 2.4)");
    let dir = TempDir::new("autostart-exe");
    let install = dir.path().join("BetterRecall");
    fs::create_dir_all(&install).unwrap();
    assert_eq!(
        InstallLayout::full(&install, InstallLayout::AGENT_EXE),
        StartupRegistration::autostart_exe(&install)
    );
}

const RELOCK: UiRelock = UiRelock {
    foreground_min: 30,
    background_min: 0,
};

fn mono_gate() -> (ReadGate, Arc<AtomicI64>) {
    let mono = Arc::new(AtomicI64::new(1_000));
    let m = mono.clone();
    let gate = ReadGate::with_clocks(
        Arc::new(Utc::now),
        Arc::new(move || m.load(Ordering::Acquire)),
    );
    (gate, mono)
}

fn advance_min(mono: &AtomicI64, min: i64) {
    mono.fetch_add(min * 60_000, Ordering::AcqRel);
}

#[test]
fn a_check_that_began_before_a_lock_does_not_open_the_gate() {
    let _why = br_testwhy::why!("D-5 A2 a Windows Hello prompt that was open when the window crashed could unlock BetterRecall after the crash had locked it; every lock is counted, and a check that began before the last one opens nothing");
    let (gate, _mono) = mono_gate();
    let locks: [fn(&ReadGate); 2] = [ReadGate::close, ReadGate::lock_by_user];
    for lock in locks {
        let before = gate.locks();
        lock(&gate);
        assert!(!gate.open_since(before, 15, RELOCK));
        assert!(!gate.is_open(true) && !gate.is_ui_open(true));
        assert!(gate.open_since(gate.locks(), 15, RELOCK));
        assert!(gate.is_open(true) && gate.is_ui_open(true));
    }
}

#[test]
fn ui_gate_follows_idle_time_in_front_and_pipes_keep_their_window() {
    let _why = br_testwhy::why!("documented: two-sided ReadGate keeps UI open via foregroundRelockMin activity while MCP/CLI pipe window expires at unlockTimeoutMin (88e8163, agents.md 3.2)");
    let (gate, mono) = mono_gate();
    gate.open(15, RELOCK);
    assert!(gate.is_ui_open(true) && gate.is_open(true));
    for _ in 0..3 {
        advance_min(&mono, 20);
        gate.presence(UiPresence::Activity, RELOCK);
    }
    assert!(gate.is_ui_open(true));
    assert!(!gate.is_open(true), "MCP/CLI window is 15 minutes");
    advance_min(&mono, 29);
    assert!(gate.is_ui_open(true));
    advance_min(&mono, 1);
    assert!(!gate.is_ui_open(true));
    gate.presence(UiPresence::Activity, RELOCK);
    assert!(!gate.is_ui_open(true));
}

#[test]
fn ui_gate_relocks_at_once_in_the_background_but_pipes_stay_open() {
    let _why = br_testwhy::why!("documented: backgroundRelockMin=0 relocks UI side immediately on background while pipes stay open; presence never reopens (88e8163, agents.md 3.2)");
    let (gate, mono) = mono_gate();
    gate.open(15, RELOCK);
    mono.fetch_add(UNLOCK_GRACE_MS, Ordering::AcqRel);
    gate.presence(UiPresence::Background, RELOCK);
    assert!(!gate.is_ui_open(true));
    assert!(gate.is_open(true), "MCP keeps reading after the UI relocks");
    gate.presence(UiPresence::Foreground, RELOCK);
    assert!(!gate.is_ui_open(true), "coming back needs an unlock");
    advance_min(&mono, 15);
    assert!(!gate.is_open(true));
}

#[test]
fn ui_gate_instant_background_waits_out_the_unlock_prompt() {
    let _why = br_testwhy::why!("Cc1/Dc1 (34a400d): Hello prompt stole focus right after unlock and triggered instant background relock; UNLOCK_GRACE_MS (10 s) must defer instant relock");
    let (gate, mono) = mono_gate();
    gate.open(15, RELOCK);
    gate.presence(UiPresence::Background, RELOCK);
    assert!(gate.is_ui_open(true), "background right after the unlock is the prompt");
    mono.fetch_add(500, Ordering::AcqRel);
    gate.presence(UiPresence::Foreground, RELOCK);
    advance_min(&mono, 1);
    assert!(gate.is_ui_open(true), "back in front keeps the UI open");
    gate.presence(UiPresence::Background, RELOCK);
    assert!(!gate.is_ui_open(true));
    gate.open(15, RELOCK);
    gate.presence(UiPresence::Background, RELOCK);
    mono.fetch_add(UNLOCK_GRACE_MS, Ordering::AcqRel);
    assert!(!gate.is_ui_open(true));
}

#[test]
fn ui_gate_background_waits_for_running_ui_work() {
    let _why = br_testwhy::why!("Ac1 (34a400d): instant background relock aborted running exports and streaming chat; hold_ui must defer background relock until work ends");
    let (gate, mono) = mono_gate();
    gate.open(15, RELOCK);
    mono.fetch_add(UNLOCK_GRACE_MS, Ordering::AcqRel);
    gate.hold_ui();
    gate.presence(UiPresence::Background, RELOCK);
    assert!(gate.is_ui_open(true), "export keeps running in the background");
    assert!(gate.release_ui(RELOCK), "the relock applies once it ends");
    assert!(!gate.is_ui_open(true));
    gate.open(15, RELOCK);
    mono.fetch_add(UNLOCK_GRACE_MS, Ordering::AcqRel);
    gate.hold_ui();
    gate.presence(UiPresence::Background, RELOCK);
    gate.presence(UiPresence::Foreground, RELOCK);
    assert!(!gate.release_ui(RELOCK));
    assert!(gate.is_ui_open(true));
}

#[test]
fn ui_gate_idle_timer_waits_for_running_ui_work() {
    let _why = br_testwhy::why!("N6/N7 (d9cd1f5): long exports were aborted by the foreground idle timer; hold_ui must keep UI open past foregroundRelockMin until release");
    let (gate, mono) = mono_gate();
    gate.open(15, RELOCK);
    gate.presence(UiPresence::Foreground, RELOCK);
    gate.hold_ui();
    advance_min(&mono, RELOCK.foreground_min as i64 + 5);
    assert!(gate.is_ui_open(true), "export still running past the idle time");
    assert!(!gate.release_ui(RELOCK));
    assert!(gate.is_ui_open(true), "idle time starts again when the export ends");
    advance_min(&mono, RELOCK.foreground_min as i64 + 1);
    assert!(!gate.is_ui_open(true), "then the idle relock applies");
}

#[test]
fn ui_gate_background_timer_and_coming_back_in_time() {
    let _why = br_testwhy::why!("documented: non-zero backgroundRelockMin keeps UI unlocked if user returns to foreground before the background timer elapses (88e8163, agents.md 3.2)");
    let relock = UiRelock {
        foreground_min: 15,
        background_min: 5,
    };
    let (gate, mono) = mono_gate();
    gate.open(15, relock);
    gate.presence(UiPresence::Background, relock);
    advance_min(&mono, 4);
    assert!(gate.is_ui_open(true));
    gate.presence(UiPresence::Foreground, relock);
    advance_min(&mono, 14);
    assert!(gate.is_ui_open(true));
    gate.presence(UiPresence::Background, relock);
    advance_min(&mono, 5);
    assert!(!gate.is_ui_open(true));
}

#[test]
fn lock_and_close_shut_both_sides_and_presence_parses() {
    let _why = br_testwhy::why!("documented: user lock and close shut both UI and pipe gate sides, and presence parses only foreground/background/activity (88e8163, agents.md 2.2, 3.2)");
    let (gate, _mono) = mono_gate();
    gate.open(15, RELOCK);
    gate.lock_by_user();
    assert!(!gate.is_ui_open(true) && !gate.is_open(true));
    assert!(!gate.is_ui_open(false), "a user lock holds without requireUnlock");
    gate.open(15, RELOCK);
    gate.close();
    assert!(!gate.is_ui_open(true) && !gate.is_open(true));
    assert!(gate.is_ui_open(false) && gate.is_open(false));
    assert_eq!(UiPresence::parse("Foreground"), Some(UiPresence::Foreground));
    assert_eq!(UiPresence::parse("background"), Some(UiPresence::Background));
    assert_eq!(UiPresence::parse("activity"), Some(UiPresence::Activity));
    assert_eq!(UiPresence::parse("away"), None);
}

#[test]
fn read_gate_opens_for_timeout_and_closes() {
    let _why = br_testwhy::why!("documented: ReadGate stays open for unlockTimeoutMin, closes on expiry or close(), and stays open when requireUnlock is false (agents.md 3.2)");
    let now = Arc::new(Mutex::new(
        Utc.with_ymd_and_hms(2026, 11, 10, 12, 0, 0).unwrap(),
    ));
    let n = now.clone();
    let gate = ReadGate::with_clock(move || *n.lock().unwrap());
    assert!(!gate.is_open(true));
    assert!(gate.is_open(false));
    gate.open(15, RELOCK);
    assert!(gate.is_open(true));
    *now.lock().unwrap() += ChronoDuration::seconds(14 * 60 + 54);
    assert!(gate.is_open(true));
    *now.lock().unwrap() += ChronoDuration::seconds(12);
    assert!(!gate.is_open(true));
    gate.open(15, RELOCK);
    gate.close();
    assert!(!gate.is_open(true));
}

#[test]
fn pause_reasons_priority_and_expiry() {
    let _why = br_testwhy::why!("documented: PauseController merges pause holds by priority (consent > user > fullscreen), expires timed holds, and honors replay.duringFullscreen (agents.md 3.2)");
    let now = Arc::new(Mutex::new(DateTime::<Utc>::UNIX_EPOCH));
    let n = now.clone();
    let p = PauseController::with_clock(move || *n.lock().unwrap());
    assert!(p.current().0.is_none());
    p.set("fullscreen", None);
    let until = *now.lock().unwrap() + ChronoDuration::minutes(15);
    p.set("user", Some(until));
    assert_eq!(Some("user".to_string()), p.current().0);
    assert!(p.continuous_paused(true));
    p.set("consent", None);
    assert_eq!(Some("consent".to_string()), p.current().0);
    p.clear("consent");
    *now.lock().unwrap() += ChronoDuration::minutes(16);
    assert_eq!(Some("fullscreen".to_string()), p.current().0);
    assert!(p.keyframes_paused());
    assert!(!p.continuous_paused(true));
    assert!(p.continuous_paused(false));
}

#[test]
fn backoff_doubles_caps_and_resets() {
    let _why = br_testwhy::why!("documented: RetryBackoff doubles delay per failure up to its cap and resets on success for worker/encoder/updater retries (agents.md 2.3, 3.2)");
    let b = RetryBackoff::new(1000, 4000);
    assert!(b.due(0));
    assert_eq!(1000, b.failed(0));
    assert!(!b.due(999));
    assert!(b.due(1000));
    assert_eq!(2000, b.failed(1000));
    assert_eq!(4000, b.failed(3000));
    assert_eq!(4000, b.failed(7000));
    assert_eq!(4, b.failures());
    b.succeeded();
    assert!(b.due(7001));
    assert_eq!(1000, b.failed(7001));
}

#[test]
fn bench_pause_is_set_while_held_and_cleared_on_success_cancel_and_failure() {
    let _why = br_testwhy::why!("documented: PauseHold sets bench pause across success, cancel, and failure and ranks below user pause (7c81578, agents.md 3.2)");
    let p = PauseController::new();
    let run = |outcome: Result<(), &'static str>| -> Result<(), &'static str> {
        let _held = p.hold("bench");
        assert_eq!(Some("bench".to_string()), p.current().0);
        outcome
    };
    for outcome in [Ok(()), Err("cancelled"), Err("failed")] {
        let _ = run(outcome);
        assert_eq!(None, p.current().0, "{outcome:?}");
    }
    p.set("user", None);
    {
        let _held = p.hold("bench");
        assert_eq!(Some("user".to_string()), p.current().0, "a user pause outranks the bench");
    }
    assert!(p.has("user") && !p.has("bench"));
}

#[test]
fn setting_the_same_pause_reason_again_does_not_raise_changed() {
    let _why = br_testwhy::why!("a6a1160: replay rebuilt every 30 s in storeerror because PauseController::set fired on_changed without an actual change");
    let p = PauseController::new();
    let changed = Arc::new(AtomicI64::new(0));
    let c = changed.clone();
    p.on_changed(move || {
        c.fetch_add(1, Ordering::AcqRel);
    });
    p.set("storeerror", None);
    p.set("storeerror", None);
    assert_eq!(1, changed.load(Ordering::Acquire));
    let until = Utc::now() + ChronoDuration::minutes(5);
    p.set("user", Some(until));
    p.set("user", Some(until));
    assert_eq!(2, changed.load(Ordering::Acquire));
    p.set("user", Some(until + ChronoDuration::minutes(1)));
    assert_eq!(3, changed.load(Ordering::Acquire));
}

#[test]
fn store_error_retry_never_leaves_a_moment_without_a_pause_reason() {
    let _why = br_testwhy::why!("a6a1160: transitioning from keylocked to storeerror must set storeerror before clearing keylocked so capture never briefly unpauses");
    let p = Arc::new(PauseController::new());
    p.set("keylocked", None);
    let seen = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
    let s = seen.clone();
    let p2 = p.clone();
    p.on_changed(move || {
        s.lock().unwrap().push(p2.current().0);
    });
    for _ in 0..3 {
        p.set("storeerror", None);
        p.clear("keylocked");
    }
    let list = seen.lock().unwrap();
    assert!(!list.contains(&None));
    assert_eq!(2, list.len());
}

#[test]
fn pause_survives_a_wall_clock_step() {
    let _why = br_testwhy::why!("documented: PauseController deadlines run on monotonic tick count so wall-clock jumps forward cannot prematurely expire a timed pause (agents.md 3.2)");
    let wall = Arc::new(Mutex::new(Utc::now()));
    let mono = Arc::new(AtomicI64::new(1_000_000));
    let w = wall.clone();
    let m = mono.clone();
    let pc = PauseController::with_clocks(
        Arc::new(move || *w.lock().unwrap()),
        Arc::new(move || m.load(Ordering::Acquire)),
    );
    let expired = Arc::new(Mutex::new(None::<String>));
    let e = expired.clone();
    pc.on_expired(move |r| *e.lock().unwrap() = Some(r.to_string()));
    let until = *wall.lock().unwrap() + ChronoDuration::hours(1);
    pc.set("user", Some(until));
    *wall.lock().unwrap() += ChronoDuration::minutes(70);
    assert!(pc.has("user"));
    assert_eq!(Some("user".to_string()), pc.current().0);
    mono.fetch_add(3_600_000, Ordering::AcqRel);
    assert!(!pc.has("user"));
    assert_eq!(Some("user".to_string()), *expired.lock().unwrap());
}

#[test]
fn read_gate_timeout_ignores_a_backwards_step() {
    let _why = br_testwhy::why!("documented: ReadGate unlock timeout runs on monotonic tick count so stepping the wall clock backward cannot extend an unlock window (agents.md 3.2)");
    let wall = Arc::new(Mutex::new(Utc::now()));
    let mono = Arc::new(AtomicI64::new(5_000));
    let w = wall.clone();
    let m = mono.clone();
    let gate = ReadGate::with_clocks(
        Arc::new(move || *w.lock().unwrap()),
        Arc::new(move || m.load(Ordering::Acquire)),
    );
    gate.open(5, RELOCK);
    *wall.lock().unwrap() -= ChronoDuration::hours(2);
    mono.fetch_add(5 * 60_000, Ordering::AcqRel);
    assert!(!gate.is_open(true));
}

#[test]
fn rules_count_as_unlocked_while_the_window_is() {
    let _why = br_testwhy::why!("0.7.0 hand test round 1: Run on the Recall Gate page said BetterRecall was locked while its window was unlocked, because only the 15-minute scripts window was checked; the lock hotkey still locks rules");
    let (gate, mono) = mono_gate();
    gate.open(15, RELOCK);
    advance_min(&mono, 20);
    gate.presence(UiPresence::Activity, RELOCK);
    assert!(!gate.is_open(true) && gate.is_open_for_rules(true));
    gate.lock_by_user();
    assert!(!gate.is_open_for_rules(true));
    assert!(!gate.is_open_for_rules(false));
}

#[test]
fn user_lock_closes_the_gate_without_require_unlock() {
    let _why = br_testwhy::why!("documented: explicit user lock closes ReadGate even when security.requireUnlock is off until released or unlocked (agents.md 2.2, 3.2)");
    let gate = ReadGate::new();
    assert!(gate.is_open(false));
    gate.lock_by_user();
    assert!(!gate.is_open(false));
    assert!(gate.until().is_none());
    gate.release_user_lock();
    assert!(gate.is_open(false));

    gate.lock_by_user();
    gate.open(5, RELOCK);
    assert!(gate.is_open(true));
    gate.close();
    assert!(gate.is_open(false));
}

#[test]
fn expired_timed_pause_is_reported_once_whichever_call_sees_it() {
    let _why = br_testwhy::why!("documented: expired timed pause fires on_expired exactly once regardless of whether has, continuous_paused, or current sees it first (agents.md 3.2)");
    for via in ["has", "continuous", "current"] {
        let now = Arc::new(Mutex::new(DateTime::<Utc>::UNIX_EPOCH));
        let n = now.clone();
        let p = PauseController::with_clock(move || *n.lock().unwrap());
        let expired = Arc::new(Mutex::new(Vec::<String>::new()));
        let e = expired.clone();
        p.on_expired(move |r| e.lock().unwrap().push(r.to_string()));
        let until = *now.lock().unwrap() + ChronoDuration::minutes(60);
        p.set("ipc", Some(until));
        p.set("fullscreen", None);
        assert!(p.has("ipc"));
        assert!(expired.lock().unwrap().is_empty());

        *now.lock().unwrap() += ChronoDuration::minutes(61);
        match via {
            "has" => assert!(!p.has("ipc")),
            "continuous" => assert!(p.continuous_paused(false)),
            _ => assert_eq!(Some("fullscreen".to_string()), p.current().0),
        }
        assert_eq!(vec!["ipc".to_string()], *expired.lock().unwrap());
        let _ = p.current();
        let _ = p.has("ipc");
        assert_eq!(1, expired.lock().unwrap().len());
    }
}

#[test]
fn manual_clear_is_not_an_expiry() {
    let _why = br_testwhy::why!("documented: manually clearing a timed pause must not trigger on_expired callbacks or expiry logs (agents.md 3.2)");
    let p = PauseController::new();
    let expired = Arc::new(Mutex::new(Vec::<String>::new()));
    let e = expired.clone();
    p.on_expired(move |r| e.lock().unwrap().push(r.to_string()));
    p.set("user", Some(Utc::now() + ChronoDuration::hours(1)));
    p.clear("user");
    let _ = p.current();
    assert!(expired.lock().unwrap().is_empty());
}

#[test]
fn embedding_and_reindex_pause_on_panic_and_bench() {
    let _why = br_testwhy::why!("B-4 (67c64a6): embedding scheduler and reindex ignored panic and bench pauses; both must pause on panic, bench, keylocked, and consent");
    for reason in ["panic", "bench", "keylocked", "consent"] {
        let p = PauseController::new();
        assert!(!AgentHost::embedding_paused(&p));
        p.set(reason, None);
        assert!(AgentHost::embedding_paused(&p), "{reason}");
        assert!(AgentHost::reindex_paused(&p), "{reason}");
    }
    let p = PauseController::new();
    p.set("user", None);
    assert!(!AgentHost::embedding_paused(&p));
    assert!(AgentHost::reindex_paused(&p));
}

#[test]
fn guard_probes_stay_on_while_audio_is_captured() {
    let _why = br_testwhy::why!("B-1 (0f9c7ae): pausing UIA guard probes when capture and replay were off broke Chromium audio guarding; probes must stay on while audio runs");
    let p = PauseController::new();
    let mut s = Settings::default();
    s.capture.enabled = false;
    s.replay.enabled = false;
    s.audio.system = false;
    s.audio.mic = false;
    assert!(AgentHost::guard_probes_paused(&s, &p, true));
    s.audio.mic = true;
    assert!(!AgentHost::guard_probes_paused(&s, &p, true));
    p.set("user", None);
    assert!(AgentHost::guard_probes_paused(&s, &p, true));
}

#[test]
fn resume_clears_ipc_and_optionally_user_pause() {
    let _why = br_testwhy::why!("D5 (agents.md 2.2, 3.2): public pipe resume clears IPC pause only and must never clear an active user pause");
    let cases: &[(&str, bool, Option<&str>)] = &[
        ("ipc", true, Some("user")),
        ("user", false, None),
    ];
    for &(reason, expect_user, expect_current) in cases {
        let p = PauseController::new();
        p.set("user", None);
        p.set("ipc", Some(Utc::now() + ChronoDuration::minutes(1)));
        AgentHost::clear_for_resume(&p, reason);
        assert_eq!(expect_user, p.has("user"), "reason={reason}");
        assert!(!p.has("ipc"), "reason={reason}");
        assert_eq!(
            expect_current.map(str::to_string),
            p.current().0,
            "reason={reason}"
        );
    }
}

#[test]
fn agent_log_stamps_local_time_with_offset() {
    let _why = br_testwhy::why!("documented: AgentLog timestamp format is local time with UTC offset yyyy-MM-ddTHH:mm:ss.fffzzz (agents.md 3.2)");
    let offset = FixedOffset::east_opt(7 * 3600).unwrap();
    let dt = offset
        .with_ymd_and_hms(2026, 11, 16, 4, 5, 6)
        .unwrap()
        + ChronoDuration::milliseconds(789);
    assert_eq!("2026-11-16T04:05:06.789+07:00", AgentLog::stamp(dt));
}

#[test]
fn audio_sources_are_retried_while_wanted_and_missing() {
    let _why = br_testwhy::why!("a6a1160: loopback and mic never recovered after loss; audio_needs_sync must retry whenever a wanted audio source is closed or lost");
    let cases = [
        (false, false, false, false, false, false),
        (true, true, true, true, false, false),
        (false, false, true, true, false, false),
        (true, false, false, false, false, true),
        (false, false, true, false, false, true),
        (false, false, true, true, true, true),
    ];
    for (ws, so, wm, mo, ml, expected) in cases {
        assert_eq!(
            expected,
            AgentHost::audio_needs_sync(ws, so, wm, mo, ml),
            "case=({ws},{so},{wm},{mo},{ml})"
        );
    }
}

#[test]
fn audio_status_follows_loopback_and_mic_loss() {
    let _why = br_testwhy::why!("A13 (7ca50f3): status reported system audio on whenever the object existed and lost mic on; audio_state_of must reflect live running state");
    let on = |sys: bool, mic: bool| (sys, mic);
    let st = |a: br_contracts::AudioState| (a.system, a.mic);
    assert_eq!(
        on(true, true),
        st(AgentHost::audio_state_of(true, true, true, false))
    );
    assert_eq!(
        on(false, true),
        st(AgentHost::audio_state_of(true, false, true, false))
    );
    assert_eq!(
        on(true, false),
        st(AgentHost::audio_state_of(true, true, true, true))
    );
    assert_eq!(
        on(false, false),
        st(AgentHost::audio_state_of(false, true, false, false))
    );
}

#[test]
fn reaches_ring_table() {
    let _why = br_testwhy::why!("b3b066b / dfe4d72 / A1 (6b6a810): app/site purges and paused-ring overlapping ranges must clear replay rings while retention/drop/old ranges do not");
    let now = Utc.with_ymd_and_hms(2026, 11, 12, 10, 0, 0).unwrap();
    let old = now - ChronoDuration::days(10);

    let cases: &[(&str, PurgeNotice, i32, bool)] = &[
        (
            "app-old",
            PurgeNotice {
                reason: "purge".to_string(),
                ids: Vec::new(),
                from: Some(old),
                to: Some(old),
                newest: Some(old),
                scope: Some("app".to_string()),
            },
            60,
            true,
        ),
        (
            "site-old",
            PurgeNotice {
                reason: "purge".to_string(),
                ids: Vec::new(),
                from: Some(old),
                to: Some(old),
                newest: Some(old),
                scope: Some("site".to_string()),
            },
            60,
            true,
        ),
        (
            "range-old",
            PurgeNotice {
                reason: "purge".to_string(),
                ids: Vec::new(),
                from: Some(old),
                to: Some(old),
                newest: Some(old),
                scope: Some("range".to_string()),
            },
            60,
            false,
        ),
        (
            "last-15m",
            PurgeNotice {
                reason: "purge".to_string(),
                ids: Vec::new(),
                from: Some(now - ChronoDuration::minutes(15)),
                to: Some(now),
                newest: None,
                scope: None,
            },
            120,
            true,
        ),
        (
            "recent-id",
            PurgeNotice {
                reason: "purge".to_string(),
                ids: vec!["s_1".to_string()],
                from: None,
                to: None,
                newest: Some(now - ChronoDuration::minutes(1)),
                scope: None,
            },
            120,
            true,
        ),
        (
            "purge-all",
            PurgeNotice {
                reason: "all".to_string(),
                ids: Vec::new(),
                from: Some(DateTime::<Utc>::MIN_UTC),
                to: Some(now),
                newest: None,
                scope: None,
            },
            120,
            true,
        ),
        (
            "old-range-1d",
            PurgeNotice {
                reason: "purge".to_string(),
                ids: vec!["s_1".to_string()],
                from: Some(now - ChronoDuration::days(2)),
                to: Some(now - ChronoDuration::days(1)),
                newest: Some(now - ChronoDuration::days(1)),
                scope: None,
            },
            120,
            false,
        ),
        (
            "old-1h",
            PurgeNotice {
                reason: "purge".to_string(),
                ids: vec!["s_1".to_string()],
                from: None,
                to: None,
                newest: Some(now - ChronoDuration::hours(1)),
                scope: None,
            },
            120,
            false,
        ),
        (
            "retention",
            PurgeNotice {
                reason: "retention".to_string(),
                ids: vec!["s_1".to_string()],
                from: None,
                to: None,
                newest: Some(now - ChronoDuration::seconds(1)),
                scope: None,
            },
            120,
            false,
        ),
        (
            "drop",
            PurgeNotice {
                reason: "drop".to_string(),
                ids: vec!["s_1".to_string()],
                from: None,
                to: None,
                newest: Some(now - ChronoDuration::seconds(1)),
                scope: None,
            },
            120,
            false,
        ),
        (
            "replay",
            PurgeNotice {
                reason: "replay".to_string(),
                ids: vec!["r_1".to_string()],
                from: None,
                to: None,
                newest: Some(now - ChronoDuration::seconds(1)),
                scope: None,
            },
            120,
            false,
        ),
    ];

    for (label, notice, replay_s, expected) in cases {
        assert_eq!(
            *expected,
            AgentHost::reaches_ring(notice, now, *replay_s, None, None),
            "case={label}"
        );
    }

    let ten_min_ago = now - ChronoDuration::minutes(10);
    let paused_overlap = PurgeNotice {
        reason: "purge".to_string(),
        ids: Vec::new(),
        from: Some(now - ChronoDuration::minutes(11)),
        to: Some(now - ChronoDuration::minutes(9)),
        newest: Some(ten_min_ago),
        scope: Some("range".to_string()),
    };
    assert!(
        AgentHost::reaches_ring(&paused_overlap, now, 30, Some(ten_min_ago), None),
        "A1: range overlapping oldest ring packet while paused must reach ring"
    );
    assert!(
        AgentHost::reaches_ring(&paused_overlap, now, 30, None, Some(ten_min_ago)),
        "A1: range overlapping oldest sample while paused must reach ring"
    );
    let older_than_held = PurgeNotice {
        reason: "purge".to_string(),
        ids: Vec::new(),
        from: Some(now - ChronoDuration::hours(2)),
        to: Some(now - ChronoDuration::hours(1)),
        newest: Some(now - ChronoDuration::hours(1)),
        scope: Some("range".to_string()),
    };
    assert!(
        !AgentHost::reaches_ring(
            &older_than_held,
            now,
            30,
            Some(ten_min_ago),
            Some(ten_min_ago)
        ),
        "A1: range strictly older than held packets and samples must not clear ring"
    );
}

#[test]
fn turning_text_detection_on_is_noticed() {
    let _why = br_testwhy::why!("documented: turning OCR or any text redaction flag on must be detected so replay text masks are refreshed (agents.md 3.2)");
    let mut old = Settings::default();
    old.ocr.enabled = false;
    let mut s = Settings::default();
    s.ocr.enabled = true;
    assert!(AgentHost::text_detection_turned_on(&old, &s));
    assert!(!AgentHost::text_detection_turned_on(&s, &s));
    let mut s2 = s.clone();
    s2.privacy.redact_emails = true;
    assert!(AgentHost::text_detection_turned_on(&s, &s2));
    let mut open = s.clone();
    open.privacy.require_text_recognition = false;
    assert!(AgentHost::text_detection_turned_on(&open, &s), "the kept screen is read again");
    assert!(!AgentHost::text_detection_turned_on(&s, &open));
}

#[test]
fn retention_waits_for_a_readable_settings_file_and_runs_after_reset() {
    let _why = br_testwhy::why!("S11 / D4 (592a674): unreadable settings.json caused maintenance to delete old captures using default retention; retention must pause until settings reset");
    let rs = RealStore::new("s11");
    fs::write(
        DataPaths::settings_file(rs.dir.path()),
        "{\"retention\":{\"days\":3650}} x",
    )
    .unwrap();
    let settings = SettingsStore::load(rs.dir.path());
    assert!(settings.load_error().is_some());

    let mut c = new_screen_capture(vec![1, 2, 3]);
    c.ts = Utc::now() - ChronoDuration::days(400);
    c.title = "old".to_string();
    let id = rs.store.add_screen_capture(&c).unwrap();
    let mut v = vec![0.0f32; 768];
    v[0] = 1.0;
    rs.store
        .set_embedding(
            &id,
            &v,
            &EmbeddingInfo {
                model_id: "fake-gemma".to_string(),
                revision: "r1".to_string(),
                dim: 768,
                text_revision: None,
                text_only: false,
            },
        )
        .unwrap();

    let mut logged = false;
    rs.store
        .run_maintenance(
            &settings.current(),
            AgentHost::retention_allowed(Some(&settings), &mut logged),
        )
        .unwrap();
    assert!(logged);
    assert_eq!(1, rs.store.stats().unwrap().rows);

    assert!(settings.reset_unreadable().unwrap());
    rs.store
        .run_maintenance(
            &settings.current(),
            AgentHost::retention_allowed(Some(&settings), &mut logged),
        )
        .unwrap();
    assert!(!logged);
    assert_eq!(0, rs.store.stats().unwrap().rows);
}

#[test]
fn sync_key_lock_pause_and_replay_pause_cover_passphrase_purge_all_window() {
    let _why = br_testwhy::why!("5bdf397: post-purge-all in passphrase mode left replay recording with store=None; sync_key_lock_pause and should_pause_replay must hold keylocked");
    let pause = PauseController::new();
    assert!(AgentHost::should_pause_replay(&pause, false, false, true));
    assert!(!AgentHost::should_pause_replay(&pause, false, true, true));

    AgentHost::sync_key_lock_pause(&pause, true, false);
    assert!(!pause.has("keylocked"));

    AgentHost::sync_key_lock_pause(&pause, false, true);
    assert!(pause.has("keylocked"));
    assert_eq!(Some("keylocked".to_string()), pause.current().0);
    assert!(AgentHost::should_pause_replay(&pause, false, true, true));
}

#[test]
fn on_purged_all_in_passphrase_mode_sets_keylocked_pause_and_clears_capturing() {
    let _why = br_testwhy::why!("5bdf397: post-purge-all in passphrase mode still reported capturing=true without keylocked pause; on_purged(all) must set keylocked and clear capturing");
    let dir = TempDir::new("b5");
    fs::write(
        DataPaths::settings_file(dir.path()),
        r#"{"security":{"keyProtection":"passphrase"},"capture":{"consented":true}}"#,
    )
    .unwrap();
    let core = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: dir.path().to_path_buf(),
            install_dir: dir.path().to_path_buf(),
        },
        false,
    );
    let agent = AgentHost::new(
        core.clone(),
        AgentOptions {
            install_dir: dir.path().to_path_buf(),
            home: dir.path().to_path_buf(),
            autostart: false,
        },
    );
    agent.set_capture_started_for_test(true);

    agent.on_purged(&PurgeNotice {
        reason: "all".to_string(),
        ids: Vec::new(),
        from: Some(DateTime::<Utc>::MIN_UTC),
        to: Some(Utc::now()),
        newest: None,
        scope: None,
    });

    let st = agent.get_status();
    assert!(st.paused);
    assert_eq!(Some("keylocked".to_string()), st.pause_reason);
    assert!(!st.capturing);
    agent.shutdown();
    core.shutdown();
}

fn dpapi_host(home: &Path) -> (Arc<CoreHost>, Arc<AgentHost>) {
    let settings = DataPaths::settings_file(home);
    if !settings.exists() {
        fs::write(settings, r#"{"security":{"keyProtection":"dpapi"}}"#).unwrap();
    }
    let core = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: home.to_path_buf(),
            install_dir: home.to_path_buf(),
        },
        false,
    );
    let agent = AgentHost::new(
        core.clone(),
        AgentOptions {
            install_dir: home.to_path_buf(),
            home: home.to_path_buf(),
            autostart: false,
        },
    );
    (core, agent)
}

#[test]
fn quitting_stops_a_running_store_rebuild_b9() {
    let _why = br_testwhy::why!("0.7.1 B9 review: quitting joined the storage timer without stopping the text index rebuild, so it waited up to 10 s for the step to end; shutdown cancels store maintenance before the join");
    let dir = TempDir::new("quit_rebuild");
    let (core, agent) = dpapi_host(dir.path());
    core.open_store(&CancelToken::none()).unwrap();
    let store = core.store().expect("store");
    let settings = core.settings().current();
    let mut old = new_screen_capture(vec![1]);
    old.ts = Utc::now() - ChronoDuration::days(i64::from(settings.retention.days) + 5);
    let id = store.add_screen_capture(&old).unwrap();
    agent.shutdown();
    store.run_maintenance(&settings, true).expect("a cancelled run is not an error");
    assert_eq!(1, store.count_purge(&PurgeScope::for_id(&id)).unwrap(), "maintenance went on after the quit");
    core.shutdown();
}

#[test]
fn pause_panic_and_user_lock_survive_a_restart() {
    let _why = br_testwhy::why!("s20 G6: pause, the pause after panic and the user lock were only in memory, so a reboot or an automatic update started capture and opened the history again; they are kept in holds.json and restored before anything starts");
    let dir = TempDir::new("holds");
    let file = DataPaths::holds_file(dir.path());
    let restart = |core: Arc<CoreHost>, agent: Arc<AgentHost>| {
        agent.shutdown();
        core.shutdown();
        drop((agent, core));
        dpapi_host(dir.path())
    };
    let (core, agent) = dpapi_host(dir.path());
    assert!(!agent.held_by_user() && !file.exists());
    agent.pause(None, "user");
    agent.pause(Some(Duration::from_secs(3600)), "mcp:Test client");
    agent.pause_controller().set("fullscreen", None);

    let (core, agent) = restart(core, agent);
    let p = agent.pause_controller();
    assert!(p.has("user") && p.has("mcp") && !p.has("fullscreen"));
    assert!(p.holds(&["mcp"])["mcp"].is_some_and(|u| u > Utc::now()));
    assert!(agent.held_by_user() && !agent.is_user_locked());
    agent.resume("user");
    assert!(!agent.held_by_user() && !file.exists());
    agent.panic();

    let (core, agent) = restart(core, agent);
    assert!(agent.pause_controller().has("panic") && agent.is_user_locked());
    assert!(!agent.is_unlocked_for_pipes());
    let locks = agent.read_gate_locks();
    agent.lock();
    assert!(!agent.open_read_gate_since(locks));
    assert!(agent.is_user_locked() && file.exists());
    agent.open_read_gate();
    assert!(!agent.held_by_user() && !file.exists());
    agent.lock();
    agent.pause(Some(Duration::from_millis(50)), "user");
    std::thread::sleep(Duration::from_millis(120));

    let (core, agent) = restart(core, agent);
    assert!(agent.is_user_locked());
    assert!(!agent.pause_controller().has("user"), "a pause that ended while off is over");
    core.open_store(&CancelToken::none()).unwrap();
    core.purge_all(&CancelToken::none());
    assert!(!file.exists(), "Delete everything removes the file");
    agent.shutdown();
    core.shutdown();
}

#[test]
fn a_panic_delete_that_failed_is_said_and_done_later() {
    let _why = br_testwhy::why!("s20 A3: with the store closed or the delete failing, panic still said the last minutes were deleted; the text now says they are not, and the delete is owed until it went through, also across a restart");
    let said = AgentHost::panic_result_text("Locked", 5, false, 0);
    assert!(said.contains("not deleted yet"), "{said}");
    assert_eq!("Locked, last 5 min deleted.", AgentHost::panic_result_text("Locked", 5, true, 0));
    assert!(AgentHost::panic_result_text("Locked", 5, true, 2).ends_with("2 saved replays from that time were kept."));

    let dir = TempDir::new("owed_purge");
    fs::write(
        DataPaths::settings_file(dir.path()),
        r#"{"security":{"keyProtection":"dpapi"},"privacy":{"panicPurgeMinutes":5}}"#,
    )
    .unwrap();
    let (core, agent) = dpapi_host(dir.path());
    core.open_store(&CancelToken::none()).unwrap();
    let store = core.store().unwrap();
    let mut old = new_screen_capture(vec![1]);
    old.ts = Utc::now() - ChronoDuration::minutes(20);
    let kept = store.add_screen_capture(&old).unwrap();
    let recent = store.add_screen_capture(&new_screen_capture(vec![2])).unwrap();
    let there = |core: &CoreHost, id: &str| core.store().unwrap().count_purge(&PurgeScope::for_id(id)).unwrap() == 1;
    assert!(there(&core, &kept) && there(&core, &recent));
    drop(store);
    agent.shutdown();
    core.shutdown();
    drop((agent, core));

    let (core, agent) = dpapi_host(dir.path());
    agent.panic();
    agent.panic();
    agent.shutdown();
    core.shutdown();
    drop((agent, core));

    let (core, agent) = dpapi_host(dir.path());
    agent.open_read_gate();
    agent.retry_owed_purges();
    assert!(DataPaths::holds_file(dir.path()).exists(), "still owed while the store is closed");
    core.open_store(&CancelToken::none()).unwrap();
    assert!(there(&core, &recent));
    agent.retry_owed_purges();
    assert!(there(&core, &kept) && !there(&core, &recent));
    assert!(!DataPaths::holds_file(dir.path()).exists());
    agent.shutdown();
    core.shutdown();
}

#[test]
fn a_damaged_holds_file_starts_paused_and_locked() {
    let _why = br_testwhy::why!("s20 G6: a kept pause that cannot be read must not start capture or open the history; a damaged holds.json counts as paused and locked");
    let dir = TempDir::new("holds_bad");
    fs::write(DataPaths::holds_file(dir.path()), "{\"locked\":fal").unwrap();
    let (core, agent) = dpapi_host(dir.path());
    assert!(agent.pause_controller().has("user") && agent.is_user_locked());
    agent.shutdown();
    core.shutdown();
}

#[test]
fn end_session_cancels_maintenance_and_checkpoints_real_store() {
    let _why = br_testwhy::why!("dfe4d72 / 5bdf397: logoff skipped shutdown and risked corrupting WAL; WM_ENDSESSION must cancel maintenance and checkpoint the real store WAL");
    let dir = TempDir::new("c4");
    fs::write(
        DataPaths::settings_file(dir.path()),
        r#"{"security":{"keyProtection":"dpapi"}}"#,
    )
    .unwrap();
    let core = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: dir.path().to_path_buf(),
            install_dir: dir.path().to_path_buf(),
        },
        false,
    );
    core.open_store(&CancelToken::none()).unwrap();
    let store = core.store().unwrap();

    let mut old = new_screen_capture(vec![1, 2, 3]);
    old.ts = Utc::now() - ChronoDuration::days(400);
    old.title = "expired".to_string();
    let id = store.add_screen_capture(&old).unwrap();
    let mut vec4 = vec![0.0f32; 4];
    vec4[0] = 1.0;
    store
        .set_embedding(
            &id,
            &vec4,
            &EmbeddingInfo {
                model_id: "fake".to_string(),
                revision: "r1".to_string(),
                dim: 4,
                text_revision: None,
                text_only: false,
            },
        )
        .unwrap();
    assert_eq!(1, store.stats().unwrap().rows);

    let wal = PathBuf::from(format!("{}-wal", DataPaths::store_db(dir.path()).display()));
    let wal_before = fs::metadata(&wal).map(|m| m.len()).unwrap_or(0);
    assert!(wal_before > 0, "expected non-empty WAL before end_session_shutdown");

    let agent = AgentHost::new(
        core.clone(),
        AgentOptions {
            install_dir: dir.path().to_path_buf(),
            home: dir.path().to_path_buf(),
            autostart: false,
        },
    );
    agent.end_session_shutdown();

    let wal_after = fs::metadata(&wal).map(|m| m.len()).unwrap_or(0);
    assert_eq!(0, wal_after, "end_session_shutdown did not checkpoint WAL");

    store.run_maintenance(&Settings::default(), true).unwrap();
    assert_eq!(
        1,
        store.stats().unwrap().rows,
        "maintenance was not cancelled by end_session_shutdown"
    );

    agent.shutdown();
    core.shutdown();
}

#[test]
fn normal_quit_cancels_maintenance() {
    let _why = br_testwhy::why!("A13: a normal quit joined the maintenance timer without cancelling store maintenance, so quitting waited for the whole pass; shutdown and end_session_shutdown share stop_background_work");
    let dir = TempDir::new("quit_maintenance");
    fs::write(
        DataPaths::settings_file(dir.path()),
        r#"{"security":{"keyProtection":"dpapi"}}"#,
    )
    .unwrap();
    let core = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: dir.path().to_path_buf(),
            install_dir: dir.path().to_path_buf(),
        },
        false,
    );
    core.open_store(&CancelToken::none()).unwrap();
    let store = core.store().unwrap();
    let mut old = new_screen_capture(vec![1, 2, 3]);
    old.ts = Utc::now() - ChronoDuration::days(400);
    let id = store.add_screen_capture(&old).unwrap();
    store
        .set_embedding(
            &id,
            &[1.0, 0.0, 0.0, 0.0],
            &EmbeddingInfo {
                model_id: "fake".to_string(),
                revision: "r1".to_string(),
                dim: 4,
                text_revision: None,
                text_only: false,
            },
        )
        .unwrap();
    assert_eq!(1, store.stats().unwrap().rows);
    let agent = AgentHost::new(
        core.clone(),
        AgentOptions {
            install_dir: dir.path().to_path_buf(),
            home: dir.path().to_path_buf(),
            autostart: false,
        },
    );
    agent.shutdown();

    store.run_maintenance(&Settings::default(), true).unwrap();
    assert_eq!(1, store.stats().unwrap().rows, "maintenance was not cancelled by shutdown");
    core.shutdown();
}

#[test]
fn pause_hotkey_resumes_a_pause_made_by_an_ai_client() {
    let _why = br_testwhy::why!("A7: the pause hotkey and the tray menu ignored a pause made over MCP, so the hotkey added a second pause instead of resuming; status, tray and hotkey share PauseController::paused_by_request");
    let dir = TempDir::new("mcp_pause_hotkey");
    let core = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: dir.path().to_path_buf(),
            install_dir: dir.path().to_path_buf(),
        },
        false,
    );
    let agent = AgentHost::new(
        core.clone(),
        AgentOptions {
            install_dir: dir.path().to_path_buf(),
            home: dir.path().to_path_buf(),
            autostart: false,
        },
    );
    let p = agent.pause_controller().clone();
    for r in ["fullscreen", "lock", "panic"] {
        p.set(r, None);
        assert!(!p.paused_by_request(), "{r}");
        p.clear(r);
    }
    p.set("mcp", None);
    assert!(p.paused_by_request());
    agent.on_hotkey_for_test("pause");
    assert!(!p.has("mcp") && !p.has("user"));
    agent.on_hotkey_for_test("pause");
    assert!(p.has("user"));
    agent.shutdown();
    core.shutdown();
}

#[test]
fn end_session_shutdown_does_not_wait_past_the_writer_budget() {
    let _why = br_testwhy::why!("c4be0f3: Rust agent stalled Windows logoff when a writer or pipe hung; end_session_shutdown must not wait past its writer budget");
    let dir = TempDir::new("end_session_budget");
    let core = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: dir.path().to_path_buf(),
            install_dir: dir.path().to_path_buf(),
        },
        false,
    );
    let agent = AgentHost::new(
        core.clone(),
        AgentOptions {
            install_dir: dir.path().to_path_buf(),
            home: dir.path().to_path_buf(),
            autostart: false,
        },
    );
    agent.set_end_session_writer_budget_for_test(Duration::from_millis(200));
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = Arc::new(Mutex::new(release_rx));
    agent.set_on_stop_pipes_for_test(Some(Arc::new(move || {
        let _ = release_rx.lock().unwrap().recv();
    })));
    let started = Instant::now();
    agent.end_session_shutdown();
    let took = started.elapsed();
    assert!(
        took >= Duration::from_millis(150),
        "returned before the budget: {took:?}"
    );
    assert!(
        took < Duration::from_millis(2200),
        "waited past the budget: {took:?}"
    );
    release_tx.send(()).unwrap();
    agent.shutdown();
    core.shutdown();
}

#[test]
fn end_session_stops_pipes_once_and_dedupes_with_shutdown() {
    let _why = br_testwhy::why!("5bdf397: WM_ENDSESSION followed by normal shutdown must stop named pipes exactly once without racing or double-stopping (agents.md 3.4)");
    let dir = TempDir::new("c3_c4_end_session");
    let core = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: dir.path().to_path_buf(),
            install_dir: dir.path().to_path_buf(),
        },
        false,
    );
    let agent = AgentHost::new(
        core.clone(),
        AgentOptions {
            install_dir: dir.path().to_path_buf(),
            home: dir.path().to_path_buf(),
            autostart: false,
        },
    );
    let pipe_stops = Arc::new(AtomicI32::new(0));
    let ps = pipe_stops.clone();
    agent.set_on_stop_pipes_for_test(Some(Arc::new(move || {
        ps.fetch_add(1, Ordering::AcqRel);
    })));
    agent.on_end_session_for_test();
    assert_eq!(1, pipe_stops.load(Ordering::Acquire));
    agent.shutdown();
    assert_eq!(1, pipe_stops.load(Ordering::Acquire));
    core.shutdown();
}

fn make_storage_guard(
    disk_free: i64,
    files: i64,
    free: i64,
    overwrite: bool,
) -> (StorageGuard, Arc<FakeStore>, Arc<Mutex<i64>>) {
    let store = FakeStore::new();
    store.inner.lock().unwrap().storage_use = StorageUse {
        file_bytes: files,
        free_bytes: free,
    };
    let mut s = Settings::default();
    s.storage.min_free_gb = 25;
    s.storage.max_gb = 20;
    s.storage.overwrite = overwrite;
    let disk = Arc::new(Mutex::new(disk_free));
    let st_cb = store.clone();
    let d_cb = disk.clone();
    let g = StorageGuard::new(
        move || Some(st_cb.clone() as Arc<dyn StorageStore>),
        move || s.clone(),
        move || Some(*d_cb.lock().unwrap()),
    );
    (g, store, disk)
}

#[test]
fn free_space_is_that_of_the_data_folder_not_of_the_drive_letter() {
    let _why = br_testwhy::why!("Optiplex full drive 2026-12-24, found in the code: with the data folder on a mounted volume or behind a link the storage check read the free space of the drive letter, so it never paused; the folder itself is asked, and the drive only when that fails");
    let ask = |known: &'static [(&'static str, i64)]| {
        StorageGuard::free_of_folder_or_root(r"C:\data", r"C:\", |p| known.iter().find(|(k, _)| *k == p).map(|&(_, n)| n))
    };
    assert_eq!(Some(5), ask(&[(r"C:\data", 5), (r"C:\", 900)]));
    assert_eq!(Some(900), ask(&[(r"C:\", 900)]));
    assert_eq!(None, ask(&[]));
    let dir = TempDir::new("free-of-folder");
    assert!(StorageGuard::free_bytes_of(dir.path()).is_some());
    assert!(StorageGuard::free_bytes_of(&dir.path().join("missing").join("deep")).is_some());
}

#[test]
fn low_disk_pauses_once_and_resumes_with_margin() {
    let _why = br_testwhy::why!("documented: StorageGuard pauses once when free disk drops below storage.minFreeGb and resumes only above the resume margin (agents.md 3.2)");
    let gb = StorageGuard::GB;
    let (g, store, disk) = make_storage_guard(24 * gb, 5 * gb, 0, false);
    let d = g.check();
    assert!(d.pause);
    assert!(d.notify);
    assert_eq!("disk", d.why);
    assert!(!g.check().notify);
    *disk.lock().unwrap() = 25 * gb + gb / 2;
    assert!(g.check().pause);
    *disk.lock().unwrap() = 26 * gb + 1;
    assert!(!g.check().pause);
    assert_eq!(0, store.inner.lock().unwrap().delete_calls);
}

#[test]
fn reusable_free_pages_count_as_free_space() {
    let _why = br_testwhy::why!("documented: StorageGuard counts reusable SQLite free pages as available space against storage.minFreeGb (agents.md 3.2)");
    let gb = StorageGuard::GB;
    let (g, _, _) = make_storage_guard(24 * gb, 6 * gb, 2 * gb, false);
    assert!(!g.check().pause);
}

#[test]
fn a_nearly_full_drive_pauses_also_with_the_free_space_check_off() {
    let _why = br_testwhy::why!("Optiplex full drive 2026-12-24, decided by the user: with storage.minFreeGb 0 a full drive dropped every capture without a word; below 100 MB capture pauses, resumes at 200 MB, deletes nothing, and does not count the free pages in the store, because the write-ahead log, the log and new files need room on the drive");
    let (gb, mb) = (StorageGuard::GB, 1024 * 1024);
    let guard = |min_free_gb: i32, disk: Option<i64>, live: i64| {
        let store = FakeStore::new();
        {
            let mut st = store.inner.lock().unwrap();
            st.storage_use = StorageUse { file_bytes: live + 5 * gb, free_bytes: 5 * gb };
            st.deletable = 100_000;
            st.freed_per_row = 1024 * 1024;
        }
        let free = Arc::new(Mutex::new(disk));
        let mut s = Settings::default();
        s.storage.min_free_gb = min_free_gb;
        s.storage.overwrite = true;
        let (given, asked) = (store.clone(), free.clone());
        let g = StorageGuard::new(
            move || Some(given.clone() as Arc<dyn StorageStore>),
            move || s.clone(),
            move || *asked.lock().unwrap(),
        );
        (g, store, free)
    };

    let (g, store, free) = guard(0, Some(100 * mb), 19 * gb + 500 * mb);
    assert!(!g.check().pause);
    *free.lock().unwrap() = Some(100 * mb - 1);
    let d = g.check();
    assert!(d.pause && d.notify && g.at_floor());
    assert_eq!(("floor", 0), (d.why, d.deleted));
    assert!(d.note(&StorageSettings::default()).contains("less than 100 MB free"));
    *free.lock().unwrap() = Some(200 * mb - 1);
    let d = g.check();
    assert!(d.pause && !d.notify, "still paused, told once");
    *free.lock().unwrap() = Some(200 * mb);
    assert!(!g.check().pause, "resumes, although the store is within 1 GB of its size limit");
    assert_eq!(0, store.inner.lock().unwrap().delete_calls);

    assert!(!guard(0, None, gb).0.check().pause, "free space unknown");
    assert!(!guard(1, Some(100 * mb), gb).0.check().pause, "with the check on, free pages count as before");
}

#[test]
fn a_nearly_full_drive_pauses_with_the_free_space_check_on() {
    let _why = br_testwhy::why!("R5 capture 4: with the free space check on, free pages in the store hid a full data drive and capture went on; below 100 MB it pauses with the check on too");
    let gb = StorageGuard::GB;
    let mb = gb / 1024;
    let (g, store, free) = make_storage_guard(100 * mb, 35 * gb, 30 * gb, true);
    assert!(!g.check().pause, "100 MB and 30 GB of free pages are enough");
    *free.lock().unwrap() = 100 * mb - 1;
    let d = g.check();
    assert!(d.pause && d.notify && g.paused());
    assert_eq!(("disk", 0), (d.why, d.deleted));
    assert!(!g.at_floor(), "the text about a check that is off does not fit");
    assert_eq!(0, store.inner.lock().unwrap().delete_calls);
    *free.lock().unwrap() = 200 * mb - 1;
    assert!(g.check().pause);
    *free.lock().unwrap() = 200 * mb;
    assert!(!g.check().pause);
}

#[test]
fn a_storage_pause_stops_transcripts_and_not_the_replay() {
    let _why = br_testwhy::why!("R5 capture 4: a storage pause stopped screens only and transcripts went on filling the drive; transcripts now follow it, the replay does not need the drive");
    let p = PauseController::new();
    let mut s = Settings::default();
    s.capture.consented = true;
    s.replay.enabled = false;
    s.audio.mic = true;
    assert!(!p.transcripts_paused());
    assert!(!AgentHost::guard_probes_paused(&s, &p, true));
    p.set("storage", None);
    assert!(p.transcripts_paused());
    assert!(!p.continuous_paused(true));
    assert!(AgentHost::guard_probes_paused(&s, &p, true));
    p.clear("storage");
    p.set("battery", None);
    assert!(!p.transcripts_paused());
}

#[test]
fn over_size_pauses_without_overwrite() {
    let _why = br_testwhy::why!("documented: StorageGuard pauses with reason size when store live bytes exceed storage.maxGb and storage.overwrite is off (agents.md 3.2)");
    let gb = StorageGuard::GB;
    let (g, _, _) = make_storage_guard(500 * gb, 21 * gb, 0, false);
    let d = g.check();
    assert!(d.pause);
    assert_eq!("size", d.why);
}

#[test]
fn overwrite_deletes_until_margin_instead_of_pausing() {
    let _why = br_testwhy::why!("documented: with storage.overwrite enabled, StorageGuard deletes oldest captures down to maxGb minus margin instead of pausing (agents.md 3.2)");
    let gb = StorageGuard::GB;
    let (g, store, _) = make_storage_guard(500 * gb, 21 * gb, 0, true);
    {
        let mut st = store.inner.lock().unwrap();
        st.deletable = 100_000;
        st.freed_per_row = 1024 * 1024;
    }
    let d = g.check();
    assert!(!d.pause);
    assert!(d.deleted > 0);
    assert!(
        store.inner.lock().unwrap().storage_use.live_bytes()
            <= 20 * gb - StorageGuard::margin(&StorageSettings::default())
    );
}

#[test]
fn overwrite_inside_the_resume_band_deletes_and_resumes_s2_8() {
    let _why = br_testwhy::why!("S2-8 (a9a7222): capture stayed stuck in storage pause inside the hysteresis band; overwrite must delete down to resume margin while paused");
    let gb = StorageGuard::GB;
    let (g, store, _) = make_storage_guard(500 * gb, 21 * gb, 0, true);
    assert!(g.check().pause, "nothing deletable yet: paused");
    let margin = StorageGuard::margin(&StorageSettings::default());
    assert!(margin > 0);
    {
        let mut st = store.inner.lock().unwrap();
        st.storage_use.file_bytes = 20 * gb - margin / 2;
        st.deletable = 100_000;
        st.freed_per_row = 1024 * 1024;
    }
    let d = g.check();
    assert!(d.deleted > 0, "must delete inside the band");
    assert!(!d.pause, "must resume");
}

#[test]
fn overwrite_pauses_when_nothing_is_left_to_delete() {
    let _why = br_testwhy::why!("documented: with storage.overwrite on, StorageGuard pauses only after exhausting deletable captures if disk is still below minFreeGb (agents.md 3.2)");
    let gb = StorageGuard::GB;
    let (g, store, _) = make_storage_guard(24 * gb, 5 * gb, 0, true);
    {
        let mut st = store.inner.lock().unwrap();
        st.deletable = 3;
        st.freed_per_row = 1024;
    }
    let d = g.check();
    assert!(d.pause);
    assert_eq!(3, d.deleted);
    assert_eq!("disk", d.why);
}

#[test]
fn overwrite_keeps_the_store_when_deleting_cannot_free_enough() {
    let _why = br_testwhy::why!("documented: StorageGuard refuses to empty the store on low disk when live store bytes cannot cover the shortfall caused by other apps (agents.md 3.2)");
    let gb = StorageGuard::GB;
    let (g, store, _) = make_storage_guard(10 * gb, gb, 0, true);
    {
        let mut st = store.inner.lock().unwrap();
        st.deletable = 100_000;
        st.freed_per_row = 1024 * 1024;
    }
    let d = g.check();
    assert!(d.pause);
    assert!(d.notify);
    assert_eq!(0, d.deleted);
    assert_eq!(0, store.inner.lock().unwrap().delete_calls);
    assert_eq!("disk", d.why);
}

#[test]
fn overwrite_deletes_for_disk_when_the_store_covers_the_shortfall() {
    let _why = br_testwhy::why!("documented: StorageGuard deletes oldest rows for low disk when live store bytes are sufficient to cover the shortfall (agents.md 3.2)");
    let gb = StorageGuard::GB;
    let (g, store, _) = make_storage_guard(24 * gb, 5 * gb, 0, true);
    {
        let mut st = store.inner.lock().unwrap();
        st.deletable = 100_000;
        st.freed_per_row = 1024 * 1024;
    }
    let d = g.check();
    assert!(!d.pause);
    assert!(d.deleted > 0);
    assert!(store.inner.lock().unwrap().deletable > 0);
}

static B2_PANIC_COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn b2_panicking_tick(_: &Arc<AgentHost>) {
    let prev = B2_PANIC_COUNT.fetch_add(1, Ordering::SeqCst);
    if prev == 0 {
        panic!("simulated timer panic");
    }
}

#[test]
fn b2_timer_survives_panic_and_keeps_running() {
    let _why = br_testwhy::why!("B2 (8bfca25): an uncaught panic in a timer tick killed the timer for the entire session; spawn_timer must catch panics and keep firing");
    let dir = TempDir::new("b2-timer");
    let core = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: dir.path().to_path_buf(),
            install_dir: dir.path().to_path_buf(),
        },
        false,
    );
    let agent = AgentHost::new(
        core.clone(),
        AgentOptions {
            install_dir: dir.path().to_path_buf(),
            home: dir.path().to_path_buf(),
            autostart: false,
        },
    );

    B2_PANIC_COUNT.store(0, Ordering::SeqCst);
    let _handle = agent.spawn_timer_for_test(
        "b2-test-timer",
        Duration::from_millis(10),
        Duration::from_millis(20),
        b2_panicking_tick,
    );

    let start = std::time::Instant::now();
    while B2_PANIC_COUNT.load(Ordering::SeqCst) < 2 && start.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        B2_PANIC_COUNT.load(Ordering::SeqCst) >= 2,
        "timer should continue running after panic"
    );

    agent.shutdown();
    core.shutdown();
}

#[test]
fn c4_stop_auto_updater_returns_within_two_seconds_when_thread_stalls() {
    let _why = br_testwhy::why!("C4 (f7db10e, 8bfca25): quit stalled 10 s while an update check hung; stopping the auto-updater must return within 2 s");
    let dir = TempDir::new("c4-updater");
    let core = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: dir.path().to_path_buf(),
            install_dir: dir.path().to_path_buf(),
        },
        false,
    );
    let agent = AgentHost::new(
        core.clone(),
        AgentOptions {
            install_dir: dir.path().to_path_buf(),
            home: dir.path().to_path_buf(),
            autostart: false,
        },
    );

    let ignore_cancel_thread = std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(10));
    });
    agent.set_auto_updater_handle_for_test(br_core::CancelSource::new(), ignore_cancel_thread);

    let start = std::time::Instant::now();
    agent.stop_auto_updater_for_test();
    let elapsed = start.elapsed();

    assert!(
        elapsed >= Duration::from_millis(1900),
        "should wait about 2 s before giving up, took {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_millis(3500),
        "should not wait full 10 s, took {elapsed:?}"
    );

    agent.shutdown();
    core.shutdown();
}

#[test]
fn b1_second_instance_action_shows_launcher_only_without_args() {
    let _why = br_testwhy::why!("B1 (6b6a810): Start menu shortcut did nothing while agent ran; bare second launch must show the launcher while flagged launches exit silently");
    use br_agent::{SecondInstanceAction, second_instance_action};

    assert_eq!(
        SecondInstanceAction::ShowLauncher,
        second_instance_action(&[])
    );
    for args in [
        vec!["--unregister".to_string()],
        vec!["--no-autostart".to_string()],
        vec!["--console".to_string()],
        vec!["--exit-after".to_string(), "5".to_string()],
        vec!["--allow-default-home".to_string()],
    ] {
        assert_eq!(
            SecondInstanceAction::ExitSilent,
            second_instance_action(&args),
            "args={args:?}"
        );
    }
}

#[test]
fn d1_try_lock_recover_handles_poison_and_preserves_would_block() {
    let _why = br_testwhy::why!("D1 (6b6a810): after a caught timer panic, poisoned try_lock treated mutexes as busy forever; try_lock_recover must clear poison while preserving WouldBlock");
    use std::sync::{Barrier, Mutex};
    use br_agent::util::try_lock_recover;

    let m = Arc::new(Mutex::new(41i32));

    let entered = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let m1 = m.clone();
    let e1 = entered.clone();
    let r1 = release.clone();
    let holder = std::thread::spawn(move || {
        let _g = m1.lock().unwrap();
        e1.wait();
        r1.wait();
    });
    entered.wait();
    assert!(try_lock_recover(&m, "test_lock").is_none());
    release.wait();
    holder.join().unwrap();

    let m2 = m.clone();
    let _ = std::thread::spawn(move || {
        let mut g = m2.lock().unwrap();
        *g = 42;
        panic!("simulated panic while holding lock");
    })
    .join();
    assert!(m.is_poisoned());

    {
        let g = try_lock_recover(&m, "test_lock").expect("poisoned lock must be recovered");
        assert_eq!(*g, 42);
    }
    assert!(!m.is_poisoned());
    assert_eq!(
        *m.try_lock().expect("lock should be clean after recovery"),
        42
    );
}

#[test]
fn session_lock_clears_thumbnail_cache_when_lock_on_session_lock_enabled_s2_11() {
    let _why = br_testwhy::why!("S2-11 (13f64ff): Win+L left decrypted thumbnails in RAM; session lock must clear the thumbnail cache when security.lockOnSessionLock is on");
    use br_contracts::ThumbData;

    const WTS_SESSION_LOCK: i32 = 7;

    let dir = TempDir::new("s2-11-on");
    let core = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: dir.path().to_path_buf(),
            install_dir: dir.path().to_path_buf(),
        },
        false,
    );
    let agent = AgentHost::new(
        core.clone(),
        AgentOptions {
            install_dir: dir.path().to_path_buf(),
            home: dir.path().to_path_buf(),
            autostart: false,
        },
    );
    agent.thumbs().cache().put(
        ("cap-1".to_string(), 320),
        ThumbData {
            id: "cap-1".to_string(),
            mime: "image/webp".to_string(),
            width: 320,
            height: 180,
            bytes: vec![0xAA; 256],
        },
    );
    assert_eq!(1, agent.thumbs().cache().count());
    agent.on_session_changed(WTS_SESSION_LOCK);
    assert_eq!(
        0,
        agent.thumbs().cache().count(),
        "session lock must clear cached decrypted thumbnails when lock_on_session_lock is enabled"
    );
    assert_eq!(0, agent.thumbs().cache().bytes());
    agent.shutdown();
    core.shutdown();

    let dir2 = TempDir::new("s2-11-off");
    fs::write(
        DataPaths::settings_file(dir2.path()),
        r#"{"security":{"lockOnSessionLock":false}}"#,
    )
    .unwrap();
    let core2 = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: dir2.path().to_path_buf(),
            install_dir: dir2.path().to_path_buf(),
        },
        false,
    );
    let agent2 = AgentHost::new(
        core2.clone(),
        AgentOptions {
            install_dir: dir2.path().to_path_buf(),
            home: dir2.path().to_path_buf(),
            autostart: false,
        },
    );
    agent2.thumbs().cache().put(
        ("cap-2".to_string(), 320),
        ThumbData {
            id: "cap-2".to_string(),
            mime: "image/webp".to_string(),
            width: 320,
            height: 180,
            bytes: vec![0xBB; 256],
        },
    );
    agent2.on_session_changed(WTS_SESSION_LOCK);
    assert_eq!(1, agent2.thumbs().cache().count());
    agent2.shutdown();
    core2.shutdown();
}

#[test]
fn expired_timed_pause_raises_changed_from_has_and_continuous_s2_14() {
    let _why = br_testwhy::why!("S2-14 (13f64ff): timed pause expiry was silent; has() and continuous_paused() must notify on_changed listeners when a timed pause expires");
    for via in ["has", "continuous"] {
        let now = Arc::new(Mutex::new(DateTime::<Utc>::UNIX_EPOCH));
        let n = now.clone();
        let p = PauseController::with_clock(move || *n.lock().unwrap());
        let changes = Arc::new(AtomicI32::new(0));
        let c = changes.clone();
        p.on_changed(move || {
            c.fetch_add(1, Ordering::AcqRel);
        });
        let until = *now.lock().unwrap() + ChronoDuration::minutes(15);
        p.set("ipc", Some(until));
        assert_eq!(1, changes.load(Ordering::Acquire));

        *now.lock().unwrap() += ChronoDuration::minutes(16);
        match via {
            "has" => assert!(!p.has("ipc")),
            _ => assert!(!p.continuous_paused(true)),
        }
        assert_eq!(
            2,
            changes.load(Ordering::Acquire),
            "expiry via {via} must notify on_changed listeners"
        );
    }
}

// LOCK: the messages of a process go to its newest agent window only, so two tests with a window at the same time hang.
static ONE_WINDOW: Mutex<()> = Mutex::new(());

#[test]
fn message_window_disposes_on_creator_thread_when_run_exits_s2_15() {
    let _why = br_testwhy::why!("S2-15 (13f64ff): MessageWindow was destroyed off its creator thread; run() exit must destroy the HWND on its creator thread");
    let _one = ONE_WINDOW.lock().unwrap_or_else(|e| e.into_inner());
    use std::ffi::c_void;
    use br_agent::host::MessageWindow;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;

    let win = MessageWindow::new().expect("create MessageWindow");
    let raw = win.handle();
    assert_ne!(0, raw);
    // SAFETY: GetWindowThreadProcessId validates the HWND internally and returns 0 if invalid.
    let tid_before = unsafe { GetWindowThreadProcessId(HWND(raw as *mut c_void), None) };
    assert_ne!(0, tid_before, "window must exist before run exits");

    win.quit();
    win.run();

    assert_eq!(0, win.handle(), "run exit must dispose MessageWindow");
    // SAFETY: GetWindowThreadProcessId validates the destroyed HWND internally and returns 0.
    let tid_after = unsafe { GetWindowThreadProcessId(HWND(raw as *mut c_void), None) };
    assert_eq!(
        0, tid_after,
        "HWND must be destroyed on the creator thread when run exits"
    );
}

#[test]
fn setup_gate_only_setup_start_waits() {
    let _why = br_testwhy::why!("C2 (8d46ade): agent started mid-upgrade ran hidden on old exe; non-Setup starts must exit 4 while Setup holds the mutex, only --from-setup waits");
    use br_agent::{SetupGate, setup_gate};
    assert_eq!(SetupGate::Start, setup_gate(false, false));
    assert_eq!(SetupGate::Start, setup_gate(true, false));
    assert_eq!(SetupGate::WaitThenStart, setup_gate(true, true));
    assert_eq!(SetupGate::Exit, setup_gate(false, true));
    assert_ne!(
        br_contracts::InstallLayout::SETUP_RUNNING_EXIT_CODE,
        br_core::install_integrity::INTEGRITY_EXIT_CODE
    );
}

#[test]
fn mcp_resume_clears_only_the_mcp_pause() {
    let _why = br_testwhy::why!("documented: MCP resume clears only the mcp pause hold and never clears a user pause, whereas user resume clears both (1d27f15, agents.md 3.2)");
    let p = PauseController::new();
    p.set("user", None);
    p.set("mcp", Some(Utc::now() + ChronoDuration::minutes(30)));
    AgentHost::clear_for_resume(&p, "mcp");
    assert!(p.has("user") && !p.has("mcp"));
    p.set("mcp", Some(Utc::now() + ChronoDuration::minutes(30)));
    AgentHost::clear_for_resume(&p, "user");
    assert!(!p.has("user") && !p.has("mcp"));
}

#[test]
fn stalled_capture_is_not_reported_as_capturing() {
    let _why = br_testwhy::why!("V14 (7206a67): status reported Capturing while every duplication output was stalled; capturing must be false when all outputs are stalled");
    assert_eq!(
        (true, false),
        AgentHost::capture_state(true, false, true, false)
    );
    assert_eq!(
        (false, true),
        AgentHost::capture_state(true, false, true, true)
    );
    assert_eq!(
        (false, false),
        AgentHost::capture_state(true, true, true, true)
    );
    assert_eq!(
        (false, false),
        AgentHost::capture_state(true, false, false, true)
    );
    assert_eq!(
        (false, false),
        AgentHost::capture_state(false, false, true, true)
    );
}

#[test]
fn no_output_device_reports_system_audio_off() {
    let _why = br_testwhy::why!("documented: missing audio output or mic sets noOutputDevice/noMicDevice and reports system/mic capture off in AgentStatus (7ee9cb9, agents.md 2.2)");
    let a = AgentHost::audio_state_with_devices(true, true, true, false, true, false);
    assert!(!a.system && a.mic);
    assert!(a.no_output_device && !a.no_mic_device);

    let b = AgentHost::audio_state_with_devices(false, false, false, false, false, true);
    assert!(!b.system && !b.mic);
    assert!(!b.no_output_device && b.no_mic_device);

    let c = AgentHost::audio_state_with_devices(true, true, true, false, false, false);
    assert_eq!(c, AgentHost::audio_state_of(true, true, true, false));
}

#[test]
fn capture_drops_of_none_when_all_zero() {
    let _why = br_testwhy::why!("documented: status.captureDrops is omitted when all counts are zero and capture_drops_log_line formats 10-min drop deltas (91acdae, agents.md 2.2, 3.2)");
    use br_agent::host::agent_host::{DropLogSnapshot, capture_drops_log_line, capture_drops_of};
    use br_agent::seams::KeyframeDropCounts;

    let now = Utc::now();
    assert_eq!(
        None,
        capture_drops_of(KeyframeDropCounts::default(), 0, now)
    );

    let some = capture_drops_of(
        KeyframeDropCounts {
            unchecked: 2,
            ocr_timeouts: 3,
            worker_busy: 1,
            superseded: 4,
            held_total: 5,
            hold_recovered: 4,
        },
        7,
        now,
    )
    .expect("non-zero counts should return Some");
    assert_eq!(2, some.unchecked);
    assert_eq!(3, some.ocr_timeouts);
    assert_eq!(7, some.nsfw);
    assert_eq!(1, some.worker_busy);
    assert_eq!(4, some.superseded);
    assert_eq!(now, some.since);

    let base = DropLogSnapshot {
        unchecked: 1,
        ocr_timeouts: 2,
        nsfw: 0,
        worker_busy: 0,
        superseded: 3,
        held_total: 1,
        hold_recovered: 1,
        replay_text_behind_secs: 0,
        near_duplicates: 4,
    };
    assert_eq!(None, capture_drops_log_line(&base, &base));
    let next = DropLogSnapshot {
        unchecked: 3,
        ocr_timeouts: 5,
        nsfw: 1,
        worker_busy: 0,
        superseded: 4,
        held_total: 2,
        hold_recovered: 1,
        replay_text_behind_secs: 15,
        near_duplicates: 10,
    };
    let line = capture_drops_log_line(&base, &next).expect("delta line");
    assert!(line.contains("unchecked 2"), "{line}");
    assert!(line.contains("ocr timeouts 3"), "{line}");
    assert!(line.contains("nsfw 1"), "{line}");
    assert!(line.contains("superseded 1"), "{line}");
    assert!(line.contains("held 1/recovered 0"), "{line}");
    assert!(line.contains("replay_text_behind 15 s"), "{line}");
    assert!(
        line.contains("near-duplicates while indexing is behind 6"),
        "{line}"
    );
    let only_near_dups = DropLogSnapshot {
        near_duplicates: 5,
        ..base
    };
    assert!(capture_drops_log_line(&base, &only_near_dups).is_some());
}

#[test]
fn thread_cpu_line_groups_threads_by_name_and_ranks_them() {
    let _why = br_testwhy::why!("documented: O53-05 10-min agent thread CPU log line groups duplicate names with xN, ranks top N, sums other, and omits zero deltas (128f8c5, agents.md 3.2)");
    use br_agent::native::{ThreadCpu, own_thread_cpu, thread_cpu_log_line};

    let t = |tid: u32, name: &str, s: f64| ThreadCpu { tid, name: name.into(), cpu_100ns: (s * 10_000_000.0) as u64 };
    let prev = vec![t(1, "BetterRecall.Capture", 10.0), t(2, "BetterRecall.Capture", 10.0), t(3, "", 0.0)];
    let cur = vec![
        t(1, "BetterRecall.Capture", 40.0),
        t(2, "BetterRecall.Capture", 40.0),
        t(3, "", 6.0),
        t(4, "BetterRecall.Encode", 60.0),
    ];
    let line = thread_cpu_log_line(&prev, &cur, 600.0, 2).expect("line");
    assert_eq!(
        "agent threads (10 min, % of one core): total 21.0%; BetterRecall.Capture x2 10.0%, BetterRecall.Encode 10.0%, other 1.0%",
        line
    );
    assert_eq!(None, thread_cpu_log_line(&cur, &cur, 600.0, 10));
    let own = own_thread_cpu();
    assert!(!own.is_empty(), "the test process sees its own threads");
}

#[test]
fn index_backlog_line_counts_takes_keep_reasons_and_text_embeds_per_window() {
    let _why = br_testwhy::why!("documented: O53-03 10-min index backlog log line formats behind flag, takes behind/total, keep reasons, low-change keeps, and near-dup text embeds (77a8273, agents.md 3.2)");
    use br_agent::capture::change_map::{ChangeResult, KeepReason, KeepReasonCounts};
    use br_agent::host::agent_host::{BacklogLogSnapshot, index_backlog_log_line};
    use br_agent::scheduling::embedding_scheduler::IndexBacklogCounts;

    let small = ChangeResult::new(5.0, 0.0, 5.0, true);
    let big = ChangeResult::new(60.0, 0.0, 60.0, true);
    assert!(KeepReasonCounts::is_low_change(KeepReason::Trigger, small));
    assert!(KeepReasonCounts::is_low_change(KeepReason::Change, small));
    assert!(!KeepReasonCounts::is_low_change(KeepReason::Switch, small));
    assert!(!KeepReasonCounts::is_low_change(KeepReason::Change, big));
    assert_eq!(None, KeepReasonCounts::slot(KeepReason::Skip));
    assert_eq!(Some(1), KeepReasonCounts::slot(KeepReason::Switch));

    let base = BacklogLogSnapshot::default();
    assert_eq!(None, index_backlog_log_line(&base, &base, true));
    let cur = BacklogLogSnapshot {
        keeps: KeepReasonCounts::from_slots([1, 40, 12, 3, 0, 2, 9]),
        index: IndexBacklogCounts { takes: 20, takes_behind: 18, near_dup_text: 4 },
    };
    let line = index_backlog_log_line(&base, &cur, true).expect("line");
    assert!(line.starts_with("index backlog (10 min): behind now yes, takes behind 18/20"), "{line}");
    assert!(line.contains("kept first 1 switch 40 trigger 12 change 3 hash 0 force 2"), "{line}");
    assert!(line.contains("near-duplicate change limit 9"), "{line}");
    assert!(line.ends_with("embedded by text 4"), "{line}");
    assert_eq!(None, index_backlog_log_line(&cur, &cur, false));
}

#[test]
fn status_carries_replay_text_and_warnings_map_reasons() {
    let _why = br_testwhy::why!("documented: ReplayTextReason maps to replay-text-unchecked/starting/behind status warnings and populates AgentStatus.replayText (efefc81, agents.md 2.2, 3.2)");
    use br_agent::capture::CaptureService;
    use br_contracts::ReplayTextReason;

    assert_eq!(
        "replay-text-unchecked",
        CaptureService::replay_text_warning_code(ReplayTextReason::Failing)
    );
    assert_eq!(
        "replay-text-starting",
        CaptureService::replay_text_warning_code(ReplayTextReason::Starting)
    );
    assert_eq!(
        "replay-text-behind",
        CaptureService::replay_text_warning_code(ReplayTextReason::Behind)
    );

    let dir = TempDir::new("p9-host-rt");
    let core = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: dir.path().to_path_buf(),
            install_dir: dir.path().to_path_buf(),
        },
        false,
    );
    let agent = AgentHost::new(
        core.clone(),
        AgentOptions {
            install_dir: dir.path().to_path_buf(),
            home: dir.path().to_path_buf(),
            autostart: false,
        },
    );

    let pipe = br_agent::capture::KeyframePipeline::new(
        Arc::new(|| None),
        Arc::new(Settings::default),
        Arc::new(|_| {}),
        None,
        None,
        None,
    );
    pipe.track_monitors(&[0]);
    pipe.set_any_unchecked_at_ms_for_test(
        br_agent::native::tick_count64() - CaptureService::WARN_AFTER_MS,
    );
    let guard = br_agent::guardrails::GuardrailService::new(
        Settings::default,
        || false,
        Vec::new,
        dir.path(),
    );
    let cs = CaptureService::new(
        Arc::new(Settings::default),
        Arc::new(|| false),
        Arc::new(|| false),
        guard,
        Some(pipe.clone()),
        None,
        false,
    );
    agent.set_capture_for_test(cs);

    let st = agent.get_status();
    let rt = st.replay_text.expect("replay_text status");
    assert_eq!(ReplayTextReason::Failing, rt.reason);
    assert!(
        st.warnings
            .unwrap_or_default()
            .contains(&"replay-text-unchecked".to_string())
    );
    pipe.stop();
    agent.shutdown();
    core.shutdown();
}

#[test]
fn quit_watchdog_due_only_after_limit_without_loop_end() {
    let _why = br_testwhy::why!("0.4.6 C5 (6d08834): stuck drivers hung normal agent quit; QuitWatchdog must trigger only once QUIT_LOOP_LIMIT_MS elapses without message loop exit");
    use br_agent::host::agent_host::{QUIT_LOOP_LIMIT_MS, quit_watchdog_due};

    assert!(!quit_watchdog_due(0, false, 100_000));
    assert!(!quit_watchdog_due(10_000, true, 10_000 + QUIT_LOOP_LIMIT_MS + 1000));
    assert!(!quit_watchdog_due(10_000, false, 10_000 + QUIT_LOOP_LIMIT_MS - 1));
    assert!(quit_watchdog_due(10_000, false, 10_000 + QUIT_LOOP_LIMIT_MS));
}

#[test]
fn display_change_does_not_block_message_thread() {
    let _why = br_testwhy::why!("0.4.6 C5 (6d08834): display change blocked the Win32 message thread during capture rebuild; rebuild must run asynchronously off the message thread");
    use br_agent::capture::CaptureService;
    use br_agent::guardrails::GuardrailService;

    let dir = TempDir::new("c5-disp");
    let core = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: dir.path().to_path_buf(),
            install_dir: dir.path().to_path_buf(),
        },
        false,
    );
    let agent = AgentHost::new(
        core.clone(),
        AgentOptions {
            install_dir: dir.path().to_path_buf(),
            home: dir.path().to_path_buf(),
            autostart: false,
        },
    );
    let guard = GuardrailService::new(Settings::default, || false, Vec::new, dir.path());
    let cs = CaptureService::new(
        Arc::new(Settings::default),
        Arc::new(|| false),
        Arc::new(|| false),
        guard,
        None,
        None,
        false,
    );
    let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let gate_cb = gate.clone();
    let calls = Arc::new(AtomicI32::new(0));
    let calls_cb = calls.clone();
    cs.set_rebuild_hook_for_test(Some(Arc::new(move || {
        calls_cb.fetch_add(1, Ordering::AcqRel);
        let mut g = gate_cb.0.lock().unwrap();
        while !*g {
            let (next, _) = gate_cb.1.wait_timeout(g, Duration::from_secs(5)).unwrap();
            g = next;
        }
    })));
    agent.set_capture_for_test(cs.clone());

    let t0 = Instant::now();
    agent.handle_display_change();
    let elapsed = t0.elapsed();
    assert!(elapsed < Duration::from_millis(250), "blocked for {elapsed:?}");
    assert!(common::until(|| calls.load(Ordering::Acquire) == 1, Duration::from_secs(5)));

    *gate.0.lock().unwrap() = true;
    gate.1.notify_all();
    cs.stop();
    agent.shutdown();
    core.shutdown();
}

#[test]
fn session_connect_requests_capture_rebuild() {
    let _why = br_testwhy::why!("0.4.6 C4 (467248f): capture remained stuck after RDP or console reconnect; WTS_CONSOLE_CONNECT must request an async capture rebuild");
    use br_agent::capture::CaptureService;
    use br_agent::guardrails::GuardrailService;
    use br_agent::native::WTS_CONSOLE_CONNECT;

    let dir = TempDir::new("c4-sess");
    let core = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: dir.path().to_path_buf(),
            install_dir: dir.path().to_path_buf(),
        },
        false,
    );
    let agent = AgentHost::new(
        core.clone(),
        AgentOptions {
            install_dir: dir.path().to_path_buf(),
            home: dir.path().to_path_buf(),
            autostart: false,
        },
    );
    let guard = GuardrailService::new(Settings::default, || false, Vec::new, dir.path());
    let cs = CaptureService::new(
        Arc::new(Settings::default),
        Arc::new(|| false),
        Arc::new(|| false),
        guard,
        None,
        None,
        false,
    );
    let rebuilds = Arc::new(AtomicI32::new(0));
    let rebuilds_cb = rebuilds.clone();
    cs.set_rebuild_hook_for_test(Some(Arc::new(move || {
        rebuilds_cb.fetch_add(1, Ordering::AcqRel);
    })));
    agent.set_capture_for_test(cs.clone());

    agent.on_session_changed(WTS_CONSOLE_CONNECT);
    assert!(common::until(
        || rebuilds.load(Ordering::Acquire) == 1,
        Duration::from_secs(5)
    ));

    cs.stop();
    agent.shutdown();
    core.shutdown();
}

#[test]
fn capture_stall_balloon_once_per_episode() {
    let _why = br_testwhy::why!("0.4.6 C4 (467248f): capture stall balloon fires once after 60 s stalled per episode and resets only when capture recovers (agents.md 3.2)");
    use br_agent::host::agent_host::capture_stall_balloon_step;

    let t0 = Instant::now();
    let s1 = capture_stall_balloon_step(t0, None, false, true);
    assert!(!s1.show);
    assert_eq!(Some(t0), s1.next_stalled_since);

    let s2 = capture_stall_balloon_step(t0 + Duration::from_secs(59), s1.next_stalled_since, s1.next_was_shown, true);
    assert!(!s2.show);

    let s3 = capture_stall_balloon_step(t0 + Duration::from_secs(60), s2.next_stalled_since, s2.next_was_shown, true);
    assert!(s3.show);
    assert!(s3.next_was_shown);

    let s4 = capture_stall_balloon_step(t0 + Duration::from_secs(120), s3.next_stalled_since, s3.next_was_shown, true);
    assert!(!s4.show);

    let s5 = capture_stall_balloon_step(t0 + Duration::from_secs(130), s4.next_stalled_since, s4.next_was_shown, false);
    assert!(!s5.show);
    assert!(!s5.next_was_shown);
    assert_eq!(None, s5.next_stalled_since);
}

#[test]
fn wgc_border_warnings_and_status_fields() {
    let _why = br_testwhy::why!("documented: borderless WGC states map to AgentStatus.wgcBorder and capture-border-off:apps or capture-border-policy (a95d513, agents.md 2.2, 3.2); tester 2026-12-28: a laptop with two graphics chips showed a notice at every start although capture worked, so working screen capture gives no warning and no fallback");
    use br_agent::capture::{Borderless, CaptureService, DownReason, OutputCapture, OutputInfo};
    use br_agent::guardrails::GuardrailService;
    use br_agent::seams::CaptureSubsystem;

    let dir = TempDir::new("c3-b5-warn");
    let core = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: dir.path().to_path_buf(),
            install_dir: dir.path().to_path_buf(),
        },
        false,
    );
    let agent = AgentHost::new(
        core.clone(),
        AgentOptions {
            install_dir: dir.path().to_path_buf(),
            home: dir.path().to_path_buf(),
            autostart: false,
        },
    );
    let out = Arc::new(OutputCapture::new(
        OutputInfo {
            index: 0,
            device_name: r"\\.\DISPLAY1".to_string(),
            adapter_luid: 1,
            vendor_id: 0x8086,
            adapter_name: "gpu".to_string(),
            left: 0,
            top: 0,
            width: 1920,
            height: 1080,
            monitor: 0,
            refresh_hz: 60,
        },
        Arc::new(br_agent::capture::GpuDeviceCache::new()),
        Arc::new(|_| {}),
    ));
    let guard = GuardrailService::new(Settings::default, || false, Vec::new, dir.path());
    let cs = CaptureService::new(
        Arc::new(Settings::default),
        Arc::new(|| false),
        Arc::new(|| false),
        guard,
        None,
        None,
        false,
    );
    cs.set_outputs_for_test(vec![out.clone()], false);
    agent.set_capture_for_test(cs.clone());
    agent.set_capture_started_for_test(true);

    out.set_wgc_state_for_test(false, None);
    let st_ok = agent.get_status();
    assert_eq!(None, st_ok.wgc_border);
    assert!(!cs.diagnostics().unwrap().contains("borderless"));

    out.set_down_for_test(DownReason::Unsupported, 0x887A_0004_u32 as i32, 0x22);
    out.set_wgc_state_for_test(false, Some(Borderless::OffUser));
    let st_off = agent.get_status();
    assert_eq!(Some("off-user"), st_off.wgc_border.as_deref());
    let warns = st_off.warnings.unwrap_or_default();
    assert!(warns.contains(&"capture-border-off:apps".to_string()), "{warns:?}");
    assert!(!warns.contains(&"capture-stalled".to_string()), "{warns:?}");
    assert!(!warns.contains(&"capture-stalled-hybrid".to_string()), "{warns:?}");
    assert!(cs.diagnostics().unwrap().contains("borderless off-user"));

    out.set_wgc_state_for_test(false, Some(Borderless::OffPolicy));
    let st_pol = agent.get_status();
    assert_eq!(Some("off-policy"), st_pol.wgc_border.as_deref());
    assert!(
        st_pol
            .warnings
            .unwrap_or_default()
            .contains(&"capture-border-policy".to_string())
    );

    out.set_down_for_test(DownReason::None, 0, 0);
    out.set_wgc_state_for_test(true, None);
    let st_wgc = agent.get_status();
    assert_eq!(Some("allowed"), st_wgc.wgc_border.as_deref());
    let warns_wgc = st_wgc.warnings.unwrap_or_default();
    assert!(!warns_wgc.iter().any(|w| w.starts_with("capture-")), "{warns_wgc:?}");
    agent.check_fallbacks();
    let fallbacks = br_agent::host::fallbacks::snapshot();
    assert!(!fallbacks.iter().any(|f| f.component.starts_with("capture-")), "{fallbacks:?}");
    assert!(cs.diagnostics().unwrap().contains("borderless allowed"));

    cs.stop();
    agent.shutdown();
    core.shutdown();
}

#[test]
fn ui_opens_at_start_for_first_run_and_after_setup_upgrades() {
    let _why = br_testwhy::why!("cd70e2b: fresh install skipped onboarding and Setup upgrade skipped What's new when ui.startMinimized was on; ui_due_at_start must open UI in those cases");
    use br_agent::host::agent_host::ui_due_at_start;
    assert!(ui_due_at_start(false, true, false, false, "0.5.0-beta", "0.5.0-beta"));
    assert!(ui_due_at_start(true, false, false, false, "", "0.5.0-beta"));
    assert!(ui_due_at_start(true, true, true, false, "0.4.5-beta.part2", "0.5.0-beta"));
    assert!(ui_due_at_start(true, true, true, false, "", "0.5.0-beta"));
    assert!(!ui_due_at_start(true, true, true, false, "0.5.0-beta", "0.5.0-beta"));
    assert!(!ui_due_at_start(true, true, false, false, "0.4.5-beta", "0.5.0-beta"));
    for start_minimized in [true, false] {
        assert!(!ui_due_at_start(start_minimized, true, true, true, "0.4.5-beta", "0.5.0-beta"), "an update the app started itself opens no window");
    }
}

#[test]
fn a_panic_delete_stays_owed_until_its_images_are_gone() {
    let _why = br_testwhy::why!("PRIVACY: fix070-embed purge: the retry of a panic delete found no rows any more and said everything is deleted while an image was still on disk; it stays owed until the image is gone too");
    let dir = TempDir::new("owed_images");
    fs::write(
        DataPaths::settings_file(dir.path()),
        r#"{"security":{"keyProtection":"dpapi"},"privacy":{"panicPurgeMinutes":5}}"#,
    )
    .unwrap();
    let (core, agent) = dpapi_host(dir.path());
    core.open_store(&CancelToken::none()).unwrap();
    let mut cap = new_screen_capture(vec![2]);
    cap.ts = Utc::now() - ChronoDuration::seconds(5);
    let id = core.store().unwrap().add_screen_capture(&cap).unwrap();
    agent.shutdown();
    core.shutdown();
    drop((agent, core));
    let month = DataPaths::keyframes_dir(dir.path()).join(format!("{}.db", cap.ts.format("%Y-%m")));
    let bytes = fs::read(&month).unwrap();
    fs::write(&month, (0..8192u32).map(|i| (i % 251) as u8).collect::<Vec<u8>>()).unwrap();

    let (core, agent) = dpapi_host(dir.path());
    core.open_store(&CancelToken::none()).unwrap();
    let notices = Arc::new(AtomicUsize::new(0));
    let seen = notices.clone();
    let _guard = core.on_purged(move |_| {
        seen.fetch_add(1, Ordering::AcqRel);
    });
    agent.panic();
    agent.panic();
    let store = core.store().unwrap();
    assert_eq!(0, store.count_purge(&PurgeScope::for_id(&id)).unwrap());
    let owed = || {
        fs::read_to_string(DataPaths::holds_file(dir.path())).is_ok_and(|s| {
            let v: serde_json::Value = serde_json::from_str(&s).unwrap();
            v["owedPurges"].as_array().is_some_and(|a| !a.is_empty())
        })
    };
    assert!(owed());
    agent.retry_owed_purges();
    assert!(owed(), "no row left, but the image is");
    assert_eq!(1, notices.load(Ordering::Acquire), "r-embed2 E4: the retry has no rows to report");
    fs::write(&month, bytes).unwrap();
    assert_eq!(1, store.keyframe_count_for_test().unwrap());
    agent.retry_owed_purges();
    assert_eq!(0, store.keyframe_count_for_test().unwrap());
    assert!(!owed());
    drop(store);
    agent.shutdown();
    core.shutdown();
}

#[test]
fn a_connection_to_a_locked_session_stays_paused_until_it_is_unlocked() {
    let _why = br_testwhy::why!("S21-B10 PRIVACY: a remote or console connection that ends on the Windows lock screen cleared the lock pause, so microphone and sound were recorded while the PC was locked; only an unlock event or several checks in a row without a lock end it");
    use br_agent::host::agent_host::CONNECT_UNLOCKED_CHECKS;
    use br_agent::native::{
        WTS_CONSOLE_CONNECT, WTS_REMOTE_CONNECT, WTS_REMOTE_DISCONNECT, WTS_SESSION_LOCK,
        WTS_SESSION_UNLOCK,
    };
    const WTS_SESSION_LOGON: i32 = 5;
    let later = || br_agent::native::tick_count64() + 10_000;
    let dir = TempDir::new("s21-b10");
    let agent = common::make_test_host(&dir);
    let paused = || agent.pause_controller().has("lock");

    agent.on_session_changed(WTS_SESSION_LOCK);
    agent.on_session_changed(WTS_REMOTE_CONNECT);
    assert!(paused(), "a connection alone is no unlock");
    for _ in 0..10 {
        agent.check_lock_after_connect(Some(true), later());
    }
    assert!(paused());
    agent.on_session_changed(WTS_SESSION_UNLOCK);
    assert!(!paused());

    agent.on_session_changed(WTS_REMOTE_DISCONNECT);
    agent.on_session_changed(WTS_CONSOLE_CONNECT);
    agent.on_session_changed(WTS_SESSION_LOGON);
    for _ in 1..CONNECT_UNLOCKED_CHECKS {
        agent.check_lock_after_connect(Some(false), later());
        assert!(paused());
    }
    agent.check_lock_after_connect(Some(false), later());
    assert!(!paused(), "connected without a lock: no unlock event comes, the checks resume");

    agent.on_session_changed(WTS_CONSOLE_CONNECT);
    assert!(!paused(), "an unlock before the connect event stays an unlock");

    agent.on_session_changed(WTS_REMOTE_DISCONNECT);
    agent.on_session_changed(WTS_REMOTE_CONNECT);
    agent.on_session_changed(WTS_SESSION_LOCK);
    for _ in 0..10 {
        agent.check_lock_after_connect(Some(false), later());
    }
    assert!(paused(), "a real lock event is only ended by an unlock event");
    agent.shutdown();
}

#[test]
fn a_passed_sign_in_prompt_ends_a_lock_that_windows_did_not_end() {
    let _why = br_testwhy::why!("remote connection: when Windows sent no unlock event and kept saying locked, capture stayed paused until the next Win+L and unlock; the Windows prompt that the user passes in the app proves an unlocked desktop. A lock that comes during the prompt still counts");
    use br_agent::native::{WTS_REMOTE_CONNECT, WTS_SESSION_LOCK};
    let dir = TempDir::new("w2-remote");
    let agent = common::make_test_host(&dir);
    let paused = || agent.pause_controller().has("lock");
    agent.end_stale_lock(agent.lock_before_prompt());
    let open_when_unlocked = agent.lock_before_prompt();
    agent.on_session_changed(WTS_SESSION_LOCK);
    agent.end_stale_lock(open_when_unlocked);
    assert!(paused(), "locked while the prompt was open");
    let old = agent.lock_before_prompt();
    agent.on_session_changed(WTS_SESSION_LOCK);
    agent.end_stale_lock(old);
    assert!(paused(), "locked again while the prompt was open");
    agent.on_session_changed(WTS_REMOTE_CONNECT);
    agent.check_lock_after_connect(Some(true), br_agent::native::tick_count64() + 10_000);
    assert!(paused());
    agent.end_stale_lock(agent.lock_before_prompt());
    assert!(!paused());
    agent.shutdown();
}

#[test]
fn a_lock_without_an_event_from_windows_still_pauses() {
    let _why = br_testwhy::why!("S21-B9 PRIVACY: when Windows refused WTSRegisterSessionNotification, no lock was ever noticed and nothing was logged; the registration is tried again and the lock state is read each second until it works");
    let dir = TempDir::new("s21-b9");
    let agent = common::make_test_host(&dir);
    let paused = || agent.pause_controller().has("lock");
    let now = br_agent::native::tick_count64() + 10_000;
    agent.match_lock_state(None, now);
    agent.match_lock_state(Some(false), now);
    assert!(!paused());
    agent.match_lock_state(Some(true), now);
    assert!(paused());
    agent.match_lock_state(None, now);
    assert!(paused(), "an unknown state changes nothing");
    for _ in 0..2 {
        agent.match_lock_state(Some(false), now);
        assert!(paused(), "one unlocked reading is not enough (review R6)");
    }
    agent.match_lock_state(Some(false), now);
    assert!(!paused());
    agent.shutdown();
}

#[test]
fn a_fallback_alert_waits_for_the_tray_icon() {
    let _why = br_testwhy::why!("S21-B11: capture, text recognition and fallback alerts were marked as shown while the tray icon did not exist yet at sign-in, so the user never saw them; they stay due until a notification can be shown");
    use br_agent::host::fallbacks;
    let dir = TempDir::new("s21-b11");
    let agent = common::make_test_host(&dir);
    fallbacks::set("s21-b11-test", "test", None, 3);
    agent.check_fallbacks();
    let due = fallbacks::due_notifications(Instant::now());
    fallbacks::clear("s21-b11-test");
    assert!(due.iter().any(|f| f.component == "s21-b11-test"), "still due without a tray icon");
    agent.shutdown();
}

#[test]
fn a_hotkey_another_program_held_is_tried_again() {
    let _why = br_testwhy::why!("S21-B14: a hotkey (panic, pause) that another program held at sign-in stayed dead until a restart; the failed ones, and only those, are tried again each minute");
    let dir = TempDir::new("s21-b14");
    let agent = common::make_test_host(&dir);
    let failed = || agent.get_status().hotkeys_failed;
    agent.register_hotkeys_with(false, &mut |_, name, _| name != "panic");
    assert_eq!(failed(), Some(vec!["panic".to_string()]));
    let mut tried = Vec::new();
    agent.register_hotkeys_with(true, &mut |_, name, _| {
        tried.push(name.to_string());
        false
    });
    assert_eq!(failed(), Some(vec!["panic".to_string()]));
    agent.register_hotkeys_with(true, &mut |_, name, _| {
        tried.push(name.to_string());
        true
    });
    assert_eq!(failed(), None);
    assert_eq!(tried, ["panic", "panic"]);
    agent.shutdown();
}

#[test]
fn consent_turned_off_again_keeps_the_consent_pause() {
    let _why = br_testwhy::why!("S21-B17: turning consent on and off quickly let the late window call of the first change clear the pause of the second; it reads the setting again first");
    let dir = TempDir::new("s21-b17");
    let agent = common::make_test_host(&dir);
    agent.pause_controller().set("consent", None);
    agent.clear_consent_pause();
    assert!(agent.pause_controller().has("consent"), "no consent in the settings");
    agent.shutdown();
}

#[test]
fn an_unknown_lock_state_or_a_late_burst_of_checks_is_no_unlock() {
    let _why = br_testwhy::why!("S21-B R2/R5 PRIVACY: after a connection three failed lock queries counted as unlocked, and three checks queued behind a busy window thread ran back to back; only unlocked readings count, and never within 2 s of the connection");
    use br_agent::native::{WTS_REMOTE_CONNECT, WTS_SESSION_LOCK, tick_count64};
    let dir = TempDir::new("s21-b10-r");
    let agent = common::make_test_host(&dir);
    let paused = || agent.pause_controller().has("lock");
    agent.on_session_changed(WTS_SESSION_LOCK);
    let connected = tick_count64();
    agent.on_session_changed(WTS_REMOTE_CONNECT);
    let late = connected + 60_000;
    for _ in 0..10 {
        agent.check_lock_after_connect(None, late);
    }
    assert!(paused(), "unknown is not unlocked");
    for _ in 0..10 {
        agent.check_lock_after_connect(Some(false), connected + 1_900);
    }
    assert!(paused(), "a burst right after the connection");
    agent.check_lock_after_connect(None, late);
    assert!(paused());
    agent.check_lock_after_connect(Some(false), late);
    assert!(!paused());
    agent.shutdown();
}

#[test]
fn panic_and_pause_count_until_the_agent_is_gone() {
    let _why = br_testwhy::why!("PRIVACY: gate B of 0.8.0: the window ended before the rest of the agent, so a panic key 0.6 s after Restore was lost and the next start was neither locked nor paused; the loop now runs until the end");
    let _one = ONE_WINDOW.lock().unwrap_or_else(|e| e.into_inner());
    use br_agent::host::MessageWindow;
    for (name, locked, reason) in [("panic", true, "panic"), ("lock", true, ""), ("pause", false, "user")] {
        let dir = TempDir::new("last-keys");
        let (core, agent) = dpapi_host(dir.path());
        let win = MessageWindow::new().unwrap();
        agent.set_window_for_test(win.clone());
        agent.request_quit_with_source("test");
        let (a, c, w) = (agent.clone(), core.clone(), win.clone());
        agent.wind_down(move || {
            a.shutdown();
            c.shutdown();
            a.request_quit_with_source("again");
            std::thread::sleep(Duration::from_millis(50));
            let (tx, rx) = std::sync::mpsc::channel();
            let a = a.clone();
            w.invoke(move || {
                a.on_hotkey_for_test(name);
                let _ = tx.send(());
            });
            rx.recv_timeout(Duration::from_secs(5)).expect("the loop must still run after everything else stopped");
        });
        assert_eq!(0, win.handle(), "the window goes last");
        drop((agent, core));
        let (core, next) = dpapi_host(dir.path());
        assert_eq!(locked, user_locked(&dir), "{name}");
        assert_eq!(!reason.is_empty(), next.pause_controller().has(reason), "{name}");
        next.shutdown();
        core.shutdown();
    }
}

#[test]
fn a_panic_key_during_the_start_locks_the_agent() {
    let _why = br_testwhy::why!("PRIVACY: gate B of 0.8.0: no key worked while a new agent put a restored history in place; a small listener takes panic, lock and pause until the window is there, and no key deletes or resumes");
    use br_agent::host::early_keys::EarlyKeys;
    let dir = TempDir::new("last-keys");
    fs::write(
        DataPaths::settings_file(dir.path()),
        r#"{"security":{"keyProtection":"dpapi"},"hotkeys":{"panic":"Ctrl+Alt+Shift+F22","lock":"Ctrl+Alt+Shift+F23","pause":"Ctrl+Alt+Shift+F24"}}"#,
    )
    .unwrap();
    let keys = EarlyKeys::start(dir.path()).unwrap();
    for n in [2, 0, 0, 2] {
        keys.press_for_test(n);
    }
    assert_eq!(vec!["pause", "panic"], keys.stop());
    let (core, agent) = dpapi_host(dir.path());
    let held = || (user_locked(&dir), agent.pause_controller().has("panic"), agent.pause_controller().has("user"));
    assert_eq!((true, true, true), held(), "written before the host reads the file");
    agent.take_early_keys(&["pause"]);
    assert_eq!((true, true, true), held(), "a pause key at the start never ends a pause");
    agent.shutdown();
    core.shutdown();
}

fn user_locked(dir: &TempDir) -> bool {
    fs::read_to_string(DataPaths::holds_file(dir.path())).is_ok_and(|s| s.replace(' ', "").contains("\"locked\":true"))
}

#[test]
fn a_panic_key_taken_over_from_the_start_never_arms_the_delete() {
    let _why = br_testwhy::why!("PRIVACY: G1, review of a9633728: a panic key pressed during the start counted as a first press at the takeover, so the next press within 10 s deleted the last minutes; it only locks now, and the next press is a first one");
    let dir = TempDir::new("early-panic");
    fs::write(DataPaths::settings_file(dir.path()), r#"{"security":{"keyProtection":"dpapi"},"privacy":{"panicPurgeMinutes":5}}"#).unwrap();
    let (core, agent) = dpapi_host(dir.path());
    agent.take_early_keys(&["panic", "panic"]);
    assert!(user_locked(&dir) && agent.pause_controller().has("panic"));
    assert!(!agent.panic_armed_for_test(), "the old press arms nothing");
    agent.on_hotkey_for_test("panic");
    assert!(agent.panic_armed_for_test(), "the next press is a first press: it locks and asks, and deletes nothing");
    agent.on_hotkey_for_test("panic");
    assert!(!agent.panic_armed_for_test(), "two presses after the takeover still delete");
    agent.shutdown();
    core.shutdown();
}

#[test]
fn a_panic_delete_while_quitting_is_owed_until_it_is_through() {
    let _why = br_testwhy::why!("PRIVACY: L2, review of 430ce92f and 40fd29a2: a panic delete that took longer than the last 5 s of a quit was cut off and forgotten; it is written to holds.json before it starts, and doing it again deletes nothing else");
    let _one = ONE_WINDOW.lock().unwrap_or_else(|e| e.into_inner());
    let dir = TempDir::new("owed_quit");
    fs::write(
        DataPaths::settings_file(dir.path()),
        r#"{"security":{"keyProtection":"dpapi"},"privacy":{"panicPurgeMinutes":5}}"#,
    )
    .unwrap();
    let owed = |text: &str| {
        let v: serde_json::Value = serde_json::from_str(text).unwrap();
        v["owedPurges"].as_array().map_or(0, Vec::len)
    };
    let (core, agent) = dpapi_host(dir.path());
    core.open_store(&CancelToken::none()).unwrap();
    let store = core.store().unwrap();
    let mut old = new_screen_capture(vec![1]);
    old.ts = Utc::now() - ChronoDuration::minutes(20);
    let kept = store.add_screen_capture(&old).unwrap();
    let recent = store.add_screen_capture(&new_screen_capture(vec![2])).unwrap();
    let during = Arc::new(Mutex::new(String::new()));
    let (seen, file) = (during.clone(), DataPaths::holds_file(dir.path()));
    let id = store.on_purged(move |_| *seen.lock().unwrap() = fs::read_to_string(&file).unwrap());
    agent.set_window_for_test(br_agent::host::MessageWindow::new().unwrap());
    let a = agent.clone();
    agent.wind_down(move || {
        a.panic();
        a.panic();
    });
    store.remove_purged_listener(id);
    drop(store);
    let during = during.lock().unwrap().clone();
    assert_eq!(1, owed(&during), "on disk before the delete is through");
    assert_eq!(0, owed(&fs::read_to_string(DataPaths::holds_file(dir.path())).unwrap()), "gone after it");
    agent.shutdown();
    core.shutdown();
    drop((agent, core));

    fs::write(DataPaths::holds_file(dir.path()), during).unwrap();
    let (core, agent) = dpapi_host(dir.path());
    core.open_store(&CancelToken::none()).unwrap();
    agent.retry_owed_purges();
    let there = |id: &str| core.store().unwrap().count_purge(&PurgeScope::for_id(id)).unwrap() == 1;
    assert!(there(&kept) && !there(&recent), "as after a process that ended in the middle");
    assert_eq!(0, owed(&fs::read_to_string(DataPaths::holds_file(dir.path())).unwrap()));
    agent.shutdown();
    core.shutdown();
}
