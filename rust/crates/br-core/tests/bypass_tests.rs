// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Bypass permissions (0.8.0): who can turn it on, how it ends, and what survives a restart.

mod common;

use std::os::windows::fs::OpenOptionsExt;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use br_contracts::bypass::BypassFeature;
use br_core::bypass::Bypass;
use br_core::{CancelToken, ClientSession, CommandProcessor, SettingsGuard, SettingsStore};
use chrono::{DateTime, Duration, Utc};
use common::ports::{PortFixture, PortFixtureOpts};
use serde_json::json;

const ALL: [&str; 6] = ["programs", "mcp", "mcpImages", "gate", "ai", "aiImages"];

struct Clock {
    wall: Arc<Mutex<DateTime<Utc>>>,
    ticks: Arc<AtomicI64>,
}

impl Clock {
    fn on(settings: &SettingsStore, now: DateTime<Utc>) -> Self {
        let c = Self { wall: Arc::new(Mutex::new(now)), ticks: Arc::new(AtomicI64::new(1_000_000)) };
        let (w, t) = (c.wall.clone(), c.ticks.clone());
        settings.bypass().set_clocks_for_test(move || *w.lock().unwrap(), move || t.load(Ordering::SeqCst));
        c
    }

    fn wall(&self, by: Duration) {
        *self.wall.lock().unwrap() += by;
    }

    fn ticks(&self, by: Duration) {
        self.ticks.fetch_add(by.num_milliseconds(), Ordering::SeqCst);
    }

    fn pass(&self, by: Duration) {
        self.wall(by);
        self.ticks(by);
    }
}

fn request(features: &[&str], minutes: i64) -> String {
    format!("bypass {}", json!({ "features": features, "minutes": minutes }))
}

fn active(f: &PortFixture) -> Vec<String> {
    f.settings.bypass().active().into_iter().map(|a| a.feature).collect()
}

fn refused(f: &PortFixture, s: &mut ClientSession, line: &str) -> String {
    let (ok, _, err) = f.call(s, line);
    assert!(!ok, "{line}");
    assert!(active(f).is_empty(), "{line}");
    assert!(f.current_settings().security.bypass.is_empty(), "{line}");
    err.unwrap()
}

#[test]
fn only_the_window_turns_it_on_after_a_real_check() {
    let _why = br_testwhy::why!("0.8.0 bypass gaps 1, 2: AI clients, programs, settings patches and a stale or missing identity check must never start a bypass; one verb on the window's pipe with Windows Hello or the password is the only way");
    let f = PortFixture::new();
    let mut ui = PortFixture::ui();
    let five = request(&["programs"], 5);

    f.confirm_identity();
    for mut other in [PortFixture::pub_sess(), PortFixture::mcp()] {
        for line in [five.as_str(), "bypass", "bypass off", "read-access"] {
            assert!(refused(&f, &mut other, line).contains("Unknown command"), "{line}");
        }
    }
    let term = json!({ "from": "2026-01-01T00:00:00Z", "until": "forever" });
    for patch in [json!({"security": {"bypass": {"mcp": term}}}), json!({"security": {"bypass": {}}})] {
        let err = refused(&f, &mut ui, &format!("settings set {patch}"));
        assert!(err.contains("BetterRecall window"), "{err}");
        assert!(f.settings.try_update(&patch).is_some(), "try_update");
    }
    let mut whole = f.current_settings();
    whole.security.bypass = serde_json::from_value(json!({ "mcp": term })).unwrap();
    let _ = f.settings.replace(whole);
    assert!(f.current_settings().security.bypass.is_empty(), "replace cannot widen it");

    for (line, needle) in [
        (request(&["programs"], 7), "Invalid minutes."),
        (request(&[], 5), "Usage"),
        (request(&["everything"], 5), "Usage"),
        (request(&["ai"], 300), "Confirm the long time first."),
        (request(&["ai"], 0), "Confirm the long time first."),
        (r#"bypass {"features":["ai"],"minutes":5,"token":"x"}"#.to_string(), "Usage"),
    ] {
        let err = refused(&f, &mut ui, &line);
        assert!(err.contains(needle), "{line}: {err}");
    }

    *f.now.lock().unwrap() += Duration::seconds(61);
    assert!(refused(&f, &mut ui, &five).starts_with(CommandProcessor::ERR_PRESENCE_REQUIRED), "stale");
    f.confirm_identity();
    assert!(f.call(&mut PortFixture::ui(), "lock").0);
    f.agent.unlocked.store(true, Ordering::Release);
    assert!(!refused(&f, &mut ui, &five).is_empty(), "a lock ends the check");

    f.confirm_identity();
    let (ok, data, err) = f.call(&mut ui, &five);
    assert!(ok, "{err:?}");
    assert_eq!("programs", data.unwrap()["active"][0]["feature"]);
    assert!(f.store.read_audit(5).unwrap().iter().any(|a| a.verb == "bypass on programs 5 min"));
}

#[test]
fn passes_without_a_real_check_do_not_count() {
    let _why = br_testwhy::why!("0.8.0 bypass gap 2: Developer Mode, an unlock that asked nothing and a PC without Windows Hello and password passed as a fresh check; a bypass needs a real one, and without a method it is refused");
    let f = PortFixture::new();
    let mut ui = PortFixture::ui();
    let five = request(&ALL, 5);
    f.set_settings(json!({"security": {"requireUnlock": false}}));
    assert!(f.call(&mut ui, "unlock").0);
    assert!(refused(&f, &mut ui, &five).starts_with(CommandProcessor::ERR_PRESENCE_REQUIRED), "nothing was asked");
    f.set_settings(json!({"developer": {"mode": true}}));
    br_contracts::developer::with_machine_flag_override(true, || {
        assert!(refused(&f, &mut ui, &five).starts_with(CommandProcessor::ERR_PRESENCE_REQUIRED), "Developer Mode");
    });

    let bare = PortFixture::with_opts(PortFixtureOpts { hello_available: false, ..Default::default() });
    let _ = bare.call(&mut ui, "unlock");
    assert!(refused(&bare, &mut ui, &five).contains("Windows Hello or an unlock password"));
    let (ok, data, _) = bare.call(&mut ui, "bypass");
    assert!(ok);
    assert_eq!(false, data.unwrap()["canTurnOn"]);
}

#[test]
fn every_way_it_ends() {
    let _why = br_testwhy::why!("0.8.0 bypass section 3: a bypass ends by the wall clock, by the uptime when the clock was changed, when the clock goes back before its start, by the user and by the panic key; a lock does not end it");
    let f = PortFixture::new();
    let mut ui = PortFixture::ui();
    let start = Utc::now();

    let turn_on = || {
        let c = Clock::on(&f.settings, start);
        f.bypass_on(&ALL, 10);
        assert_eq!(6, active(&f).len());
        c
    };
    let ended = |why: &str| {
        assert!(active(&f).is_empty(), "{why}");
        for feature in BypassFeature::ALL {
            assert!(!f.settings.bypass().on(feature), "{why}");
        }
        let _ = Bypass::tick(&f.settings, Some(&f.store));
        assert!(f.current_settings().security.bypass.is_empty(), "{why}: saved");
    };

    let c = turn_on();
    c.pass(Duration::seconds(599));
    assert_eq!(6, active(&f).len());
    assert!(Bypass::tick(&f.settings, Some(&f.store)).timed_out.is_empty());
    c.pass(Duration::seconds(1));
    assert_eq!(6, Bypass::tick(&f.settings, Some(&f.store)).timed_out.len());
    assert!(Bypass::tick(&f.settings, Some(&f.store)).timed_out.is_empty(), "said once");
    ended("time over");
    c.wall(Duration::seconds(-300));
    ended("what ended stays ended");

    let c = turn_on();
    c.wall(Duration::seconds(-5));
    ended("clock set back before the start");
    let c = turn_on();
    c.wall(Duration::seconds(-1));
    c.ticks(Duration::minutes(10));
    ended("uptime");
    let c = turn_on();
    c.ticks(Duration::minutes(10));
    ended("uptime with a standing clock");
    let c = turn_on();
    c.wall(Duration::minutes(10));
    ended("wall clock alone");

    turn_on();
    let (ok, data, _) = f.call(&mut ui, "bypass off ai,aiImages");
    assert!(ok);
    assert_eq!(4, data.unwrap()["active"].as_array().unwrap().len());
    assert!(f.call(&mut ui, "bypass off").0);
    ended("user");

    turn_on();
    assert!(f.call(&mut PortFixture::ui(), "lock").0);
    assert_eq!(6, active(&f).len(), "a lock does not end it");
    f.agent.unlocked.store(true, Ordering::Release);
    let _ = f.p.handle(&mut PortFixture::ui(), "panic", &CancelToken::none());
    ended("panic");
}

fn restart(f: &PortFixture, now: DateTime<Utc>) -> SettingsStore {
    let next = SettingsStore::load(f.home.path());
    let at = now;
    next.bypass().set_clocks_for_test(move || at, || 5_000);
    assert!(next.bypass().active().is_empty(), "nothing runs before the signature is checked");
    SettingsGuard::check_and_reconcile(f.home.path(), &f.vault, &next, Some(&f.store));
    next
}

fn edit_file(f: &PortFixture, edit: impl FnOnce(&mut serde_json::Value)) {
    let path = br_contracts::DataPaths::settings_file(f.home.path());
    let mut v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    edit(&mut v);
    std::fs::write(&path, v.to_string()).unwrap();
}

#[test]
fn a_restart_keeps_only_what_is_signed_and_in_time() {
    let _why = br_testwhy::why!("0.8.0 bypass gap 3: an edited settings.json, a removed or broken signed copy and a clock set back over a restart must not start or extend a bypass");
    let on = |minutes: i64| {
        let f = PortFixture::new();
        SettingsGuard::check_and_reconcile(f.home.path(), &f.vault, &f.settings, Some(&f.store));
        let start = Utc::now();
        Clock::on(&f.settings, start);
        f.bypass_on(&["mcp"], minutes);
        let _ = Bypass::tick(&f.settings, Some(&f.store));
        (f, start)
    };
    let live = |s: &SettingsStore| s.bypass().active().len();
    let clean = |s: &SettingsStore, why: &str| {
        assert_eq!(0, live(s), "{why}");
        assert!(s.current().security.bypass.is_empty(), "{why}");
    };

    let (f, start) = on(60);
    assert_eq!(1, live(&restart(&f, start + Duration::minutes(59))), "survives a restart");
    let late = restart(&f, start + Duration::minutes(61));
    assert_eq!(1, Bypass::tick(&late, Some(&f.store)).timed_out.len());
    clean(&late, "over during the restart");

    let (f, start) = on(0);
    assert_eq!(1, live(&restart(&f, start + Duration::days(400))), "until turned off");
    clean(&restart(&f, start - Duration::seconds(1)), "clock set back");

    let (f, start) = on(10);
    edit_file(&f, |v| v["security"]["bypass"]["mcp"]["until"] = json!("forever"));
    let s = restart(&f, start + Duration::minutes(1));
    assert!(s.bypass().active().iter().all(|a| a.until.is_some()), "an edited end is never used");
    edit_file(&f, |v| v["security"]["bypass"]["ai"] = json!({"from": start.to_rfc3339(), "until": "forever"}));
    let s = restart(&f, start + Duration::minutes(1));
    assert!(!s.bypass().on(BypassFeature::Ai), "an added feature");

    let (f, start) = on(10);
    f.store.set_meta(br_core::settings_guard::GUARD_META_KEY, None).unwrap();
    clean(&restart(&f, start), "no copy in the encrypted history");

    let fresh = PortFixture::new();
    edit_file(&fresh, |v| {
        v["security"]["bypass"] = json!({"mcp": {"from": "2026-01-01T00:00:00Z", "until": "forever"}});
    });
    clean(&restart(&fresh, Utc::now()), "first use never signs it");
    clean(&restart(&fresh, Utc::now()), "nor the start after it");
    edit_file(&fresh, |v| v["security"]["bypass"] = json!({"mcp": {"from": 5, "until": "soon"}, "ai": 1}));
    clean(&restart(&fresh, Utc::now()), "unreadable values are off");
}

#[test]
fn old_switches_are_not_carried_over() {
    let _why = br_testwhy::why!("0.8.0 bypass section 3: the old AI and MCP bypass switches covered less, so an update must turn them off and say so once");
    for (raw, notice) in [
        (r#"{"schemaVersion":1,"mcp":{"bypassPermissions":true}}"#, true),
        (r#"{"schemaVersion":1,"ai":{"bypassPermissions":true}}"#, true),
        (r#"{"schemaVersion":1,"ai":{"bypassPermissions":false}}"#, false),
    ] {
        let f = PortFixture::with_opts(PortFixtureOpts {
            initial_settings_raw: Some(raw.to_string()),
            ..Default::default()
        });
        assert!(active(&f).is_empty());
        assert_eq!(notice, f.current_settings().ui.bypass_notice, "{raw}");
        assert!(f.call(&mut PortFixture::ui(), "notice dismiss bypass-replaced").0);
        assert!(!f.current_settings().ui.bypass_notice);
    }
}


fn signed_and_on(features: &[&str]) -> PortFixture {
    let f = PortFixture::new();
    SettingsGuard::check_and_reconcile(f.home.path(), &f.vault, &f.settings, Some(&f.store));
    f.bypass_on(features, 0);
    f
}

fn hold_settings(f: &PortFixture) -> std::fs::File {
    let path = br_contracts::DataPaths::settings_file(f.home.path());
    std::fs::OpenOptions::new().read(true).share_mode(1).open(path).unwrap()
}

fn live_after_restart(f: &PortFixture) -> usize {
    restart(f, Utc::now()).bypass().active().len()
}

#[test]
fn an_end_counts_after_a_restart_when_settings_json_cannot_be_written() {
    let _why = br_testwhy::why!("0.8.0 bypass review 1: with settings.json held open by another program, Turn off and the panic key ended the bypass only until the next start, and Turn off answered success; the end is recorded in the encrypted history first and wins over the older signed state");
    let f = signed_and_on(&["programs", "mcp"]);
    let held = hold_settings(&f);
    assert_eq!(2, live_after_restart(&f), "it is on and signed");
    let (ok, _, err) = f.call(&mut PortFixture::ui(), "bypass off");
    assert!(!ok, "a failed save is said");
    assert_eq!(Some(CommandProcessor::ERR_BYPASS_END_NOT_SAVED), err.as_deref());
    assert!(active(&f).is_empty(), "off at once all the same");
    assert_eq!(0, live_after_restart(&f), "Turn off");
    drop(held);
    let _ = Bypass::tick(&f.settings, Some(&f.store));
    assert!(f.settings.current().security.bypass.is_empty(), "saved once the file is free");
    assert_eq!(0, live_after_restart(&f));

    let f = signed_and_on(&["programs", "mcp"]);
    let held = hold_settings(&f);
    assert!(!f.call(&mut PortFixture::ui(), "bypass off mcp").0);
    let next = restart(&f, Utc::now());
    assert!(next.bypass().on(BypassFeature::Programs) && !next.bypass().on(BypassFeature::Mcp), "only what was ended");
    let _ = f.p.handle(&mut PortFixture::ui(), "panic", &CancelToken::none());
    assert_eq!(0, live_after_restart(&f), "panic");
    drop(held);

    std::thread::sleep(std::time::Duration::from_millis(5));
    let f = signed_and_on(&["mcp"]);
    assert!(f.call(&mut PortFixture::ui(), "bypass off").0);
    std::thread::sleep(std::time::Duration::from_millis(5));
    f.bypass_on(&["mcp"], 0);
    assert_eq!(1, live_after_restart(&f), "a new start after the end is kept");
}

#[test]
fn an_end_without_the_data_key_waits_for_it() {
    let _why = br_testwhy::why!("0.8.0 bypass review 1: a panic before the data key was loaded cleaned settings.json but not its signed copy, so the old file put back turned the bypass on again; the end waits in a file and goes into the encrypted history with the key");
    let f = signed_and_on(&["mcp"]);
    let path = br_contracts::DataPaths::settings_file(f.home.path());
    let waiting = br_contracts::DataPaths::bypass_ended_file(f.home.path());
    let old = std::fs::read(&path).unwrap();
    let locked = SettingsStore::load(f.home.path());
    locked.bypass().end_all();
    locked.end_bypass(&BypassFeature::ALL, None).unwrap();
    assert!(waiting.exists());
    std::fs::write(&path, &old).unwrap();
    assert_eq!(0, live_after_restart(&f));
    assert!(!waiting.exists(), "kept in the history from now on");
    std::fs::write(&path, &old).unwrap();
    assert_eq!(0, live_after_restart(&f), "and it stays there");

    let f = signed_and_on(&["mcp"]);
    let waiting = br_contracts::DataPaths::bypass_ended_file(f.home.path());
    std::fs::write(&waiting, "broken").unwrap();
    assert_eq!(0, live_after_restart(&f), "a record that cannot be read ends everything");
    assert!(!waiting.exists());
    std::thread::sleep(std::time::Duration::from_millis(5));
    f.settings.bypass().set_clocks_for_test(Utc::now, || 1_000);
    f.bypass_on(&["mcp"], 0);
    assert_eq!(1, live_after_restart(&f), "and only once");
}

#[test]
fn an_end_that_is_saved_nowhere_is_known_until_it_is_r5_5() {
    let _why = br_testwhy::why!("0.8.0 r5 5: a panic end that could not be written anywhere was only logged; it is known until it is saved, so the panic notification says it");
    let f = signed_and_on(&["mcp"]);
    let waiting = br_contracts::DataPaths::bypass_ended_file(f.home.path());
    std::fs::create_dir(&waiting).unwrap();
    assert!(!f.settings.bypass_end_unsaved());
    let _ = f.settings.end_bypass(&BypassFeature::ALL, None);
    assert!(f.settings.bypass_end_unsaved());
    std::fs::remove_dir(&waiting).unwrap();
    let _ = Bypass::tick(&f.settings, None);
    assert!(!f.settings.bypass_end_unsaved(), "it waits in the file");
    let _ = Bypass::tick(&f.settings, Some(&f.store));
    assert!(!f.settings.bypass_end_unsaved());
}

#[test]
fn an_unsigned_value_is_never_used_while_settings_json_is_held_open() {
    let _why = br_testwhy::why!("0.8.0 bypass review 1: an edited settings.json that could not be cleaned was still read from memory, so an unsigned bypass started; only checked terms are started");
    let f = PortFixture::new();
    SettingsGuard::check_and_reconcile(f.home.path(), &f.vault, &f.settings, Some(&f.store));
    edit_file(&f, |v| {
        v["security"]["bypass"] = json!({"mcp": {"from": "2026-01-01T00:00:00Z", "until": "forever"}});
    });
    let _held = hold_settings(&f);
    assert_eq!(0, live_after_restart(&f));
    assert_eq!(0, live_after_restart(&f), "nor signed on the way");
}

#[test]
fn an_end_in_the_future_does_not_end_a_later_bypass() {
    let _why = br_testwhy::why!("0.8.0 bypass review 3b: an end recorded with a time in the future, from a clock that was ahead or a planted file, made every later Until I turn it off vanish at each restart; a checked and signed turn-on clears the ends of its features");
    let future = r#"{"mcp":9000000000000000,"ai":9000000000000000}"#;
    let kept = |f: &PortFixture| f.store.get_meta(br_core::bypass_ends::BYPASS_ENDED_META).unwrap().unwrap_or_default();

    let f = signed_and_on(&["programs"]);
    std::fs::write(br_contracts::DataPaths::bypass_ended_file(f.home.path()), future).unwrap();
    assert_eq!(1, live_after_restart(&f));
    f.bypass_on(&["mcp"], 0);
    assert_eq!(2, live_after_restart(&f), "planted file");
    assert!(kept(&f).contains("ai") && !kept(&f).contains("mcp"), "only the ends of what was turned on: {}", kept(&f));

    let f = signed_and_on(&["mcp"]);
    let c = Clock::on(&f.settings, Utc::now() + Duration::days(900));
    assert!(f.call(&mut PortFixture::ui(), "bypass off").0);
    c.wall(Duration::days(-900));
    f.bypass_on(&["mcp"], 0);
    let _ = Bypass::tick(&f.settings, Some(&f.store));
    assert_eq!(1, live_after_restart(&f), "clock was ahead");

    let old = std::fs::read(br_contracts::DataPaths::settings_file(f.home.path())).unwrap();
    assert!(f.call(&mut PortFixture::ui(), "bypass off").0);
    std::fs::write(br_contracts::DataPaths::settings_file(f.home.path()), old).unwrap();
    assert_eq!(0, live_after_restart(&f), "an end after it counts as before");
}

#[test]
fn ends_are_kept_while_the_new_term_is_not_signed() {
    let _why = br_testwhy::why!("0.8.0 bypass review 3b: clearing the ends before the new term is signed would let an older signed state come back");
    let f = signed_and_on(&["mcp"]);
    assert!(f.call(&mut PortFixture::ui(), "bypass off").0);
    let ends = f.store.get_meta(br_core::bypass_ends::BYPASS_ENDED_META).unwrap();
    assert!(ends.as_deref().is_some_and(|e| e.contains("mcp")));
    f.vault.destroy_key().unwrap();
    assert!(!f.vault.key_loaded(), "nothing can be signed");
    f.bypass_on(&["mcp"], 0);
    assert_eq!(1, active(&f).len());
    assert_eq!(ends, f.store.get_meta(br_core::bypass_ends::BYPASS_ENDED_META).unwrap());
}

#[test]
fn the_recovery_code_is_made_and_removed_only_after_the_identity_check() {
    let _why = br_testwhy::why!("sweep 26 B2: at an unlocked PC anybody could make a new recovery code or remove it without Windows Hello or the password");
    let f = PortFixture::new();
    let mut ui = PortFixture::ui();
    f.agent.unlocked.store(true, Ordering::Release);
    *f.now.lock().unwrap() += Duration::seconds(61);
    for verb in ["recovery create", "recovery remove"] {
        assert!(refused(&f, &mut ui, verb).starts_with(CommandProcessor::ERR_PRESENCE_REQUIRED), "{verb}");
    }
    f.confirm_identity();
    for verb in ["recovery create", "recovery remove"] {
        let (ok, _, err) = f.call(&mut ui, verb);
        assert!(ok, "{verb}: {err:?}");
    }
}
