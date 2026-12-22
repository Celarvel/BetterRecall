// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Purge fence tests (time windows, monotonic expiry, purge-all, app/site, audio overlap).

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use br_contracts::{NewReplayFrame, PurgeScope};
use br_core::{EncryptedStore, StoreError};
use chrono::{Duration as ChronoDuration, Utc};

use common::{FAKE_WEBP, TempStore, audio, screen, vec_info, vec_seeded};

const IMAGE: &[u8] = b"RIFF\x00\x00\x00\x00WEBPVP8 sweep4-image-bytes";

#[test]
fn range_purge_ending_now_fences_its_window_only() {
    let _why = br_testwhy::why!("documented: range purge ending <=5 min before now or later fences up to now while older ranges do not (agents.md 3.4)");
    enum RangeCase {
        EndingNow,
        EndingFuture,
        OldRange,
    }
    for case in [RangeCase::EndingNow, RangeCase::EndingFuture, RangeCase::OldRange] {
        let t = TempStore::new();
        let now = Utc::now();
        match case {
            RangeCase::EndingNow => {
                t.store()
                    .purge(&PurgeScope::range(now - ChronoDuration::hours(1), now))
                    .expect("purge");
                assert!(matches!(
                    t.store().add_screen_capture(&screen(
                        now - ChronoDuration::seconds(10),
                        "chrome.exe",
                        "x",
                        true
                    )),
                    Err(StoreError::PurgedWindow(_))
                ));
                assert!(matches!(
                    t.store().add_audio_capture(&audio(
                        now - ChronoDuration::minutes(30),
                        "late transcript",
                        "teams.exe"
                    )),
                    Err(StoreError::PurgedWindow(_))
                ));
                assert!(
                    t.store()
                        .add_screen_capture(&screen(
                            now - ChronoDuration::hours(2),
                            "chrome.exe",
                            "x",
                            true
                        ))
                        .is_ok()
                );
                assert!(
                    t.store()
                        .add_screen_capture(&screen(
                            Utc::now() + ChronoDuration::seconds(1),
                            "chrome.exe",
                            "x",
                            true
                        ))
                        .is_ok()
                );
            }
            RangeCase::EndingFuture => {
                t.store()
                    .purge(&PurgeScope::range(
                        now - ChronoDuration::hours(1),
                        now + ChronoDuration::hours(5),
                    ))
                    .expect("purge");
                assert!(matches!(
                    t.store().add_screen_capture(&screen(
                        now - ChronoDuration::seconds(1),
                        "chrome.exe",
                        "x",
                        true
                    )),
                    Err(StoreError::PurgedWindow(_))
                ));
                assert!(
                    t.store()
                        .add_screen_capture(&screen(
                            Utc::now() + ChronoDuration::seconds(2),
                            "chrome.exe",
                            "x",
                            true
                        ))
                        .is_ok()
                );
            }
            RangeCase::OldRange => {
                t.store()
                    .purge(&PurgeScope::range(
                        now - ChronoDuration::days(3),
                        now - ChronoDuration::days(2),
                    ))
                    .expect("purge");
                assert!(
                    t.store()
                        .add_screen_capture(&screen(
                            now - ChronoDuration::days(2) - ChronoDuration::hours(1),
                            "chrome.exe",
                            "x",
                            true,
                        ))
                        .is_ok()
                );
            }
        }
    }
}

#[test]
fn fence_expires_by_the_monotonic_clock_after_a_wall_clock_step_back() {
    let _why = br_testwhy::why!("documented: purge fences expire after 15 min on monotonic clock, unaffected by wall-clock step back (agents.md 3.4)");
    for is_app in [false, true] {
        let t = TempStore::new();
        let mono = Arc::new(AtomicI64::new(1_000_000));
        let m2 = mono.clone();
        t.store().set_mono_ms_for_test(move || m2.load(Ordering::Relaxed));

        let now = Utc::now();
        let (scope, ts, app) = if is_app {
            (
                PurgeScope::for_app("notepad"),
                now - ChronoDuration::seconds(5),
                "notepad.exe",
            )
        } else {
            (
                PurgeScope::last(ChronoDuration::minutes(10)),
                now - ChronoDuration::minutes(3),
                "chrome.exe",
            )
        };
        t.store().purge(&scope).expect("purge");
        assert!(matches!(
            t.store().add_screen_capture(&screen(ts, app, "x", true)),
            Err(StoreError::PurgedWindow(_))
        ));
        mono.fetch_add(EncryptedStore::FENCE_LIFETIME_MS, Ordering::Relaxed);
        assert!(
            t.store()
                .add_screen_capture(&screen(ts, app, "x", true))
                .is_ok()
        );
    }
}

#[test]
fn replay_carry_in_sample_restamped_after_the_fence_is_refused_by_its_grab_time() {
    let _why = br_testwhy::why!("documented: replay frames are tested against purge fences by original captured_at grab time even if restamped (agents.md 3.4)");
    let t = TempStore::new();
    let now = Utc::now();
    t.store()
        .purge(&PurgeScope::last(ChronoDuration::minutes(5)))
        .expect("purge");
    let mut frame = NewReplayFrame {
        ts: Utc::now() + ChronoDuration::seconds(1),
        replay_id: "rp2".to_string(),
        offset_ms: 0,
        app: "app".to_string(),
        title: "t".to_string(),
        monitor: 0,
        width: 64,
        height: 32,
        image: FAKE_WEBP.to_vec(),
        image_mime: "image/webp".to_string(),
        site: String::new(),
        captured_at: Some(now - ChronoDuration::seconds(20)),
    };
    assert!(matches!(
        t.store().add_replay_frame(&frame),
        Err(StoreError::PurgedWindow(_))
    ));
    frame.captured_at = None;
    assert!(t.store().add_replay_frame(&frame).is_ok());
}

#[test]
fn store_after_purge_all_refuses_captures_stamped_before_it() {
    let _why = br_testwhy::why!("documented: reopened store after purge all is fenced to finish time for 15 min to reject in-flight captures (agents.md 3.4)");
    let mut t = TempStore::new();
    let grabbed = Utc::now() - ChronoDuration::seconds(3);
    t.store().delete_all_files();
    let purged_at = Utc::now();
    t.reopen();
    t.store().fence_up_to(purged_at).expect("fence");

    assert!(matches!(
        t.store().add_screen_capture(&screen(grabbed, "chrome.exe", "x", true)),
        Err(StoreError::PurgedWindow(_))
    ));
    assert!(matches!(
        t.store().add_audio_capture(&audio(grabbed, "pre purge marker alpha", "teams.exe")),
        Err(StoreError::PurgedWindow(_))
    ));
    assert!(matches!(
        t.store().add_replay_frame(&NewReplayFrame {
            ts: grabbed,
            replay_id: "r1".to_string(),
            offset_ms: 0,
            app: "chrome".to_string(),
            title: "t".to_string(),
            monitor: 0,
            width: 64,
            height: 36,
            image: IMAGE.to_vec(),
            image_mime: "image/webp".to_string(),
            site: String::new(),
            captured_at: None,
        }),
        Err(StoreError::PurgedWindow(_))
    ));
    assert_eq!(
        t.store()
            .count_purge(&PurgeScope {
                kind: "all".to_string(),
                from: None,
                to: None,
                app: None,
                site: None,
                id: None,
            })
            .expect("c"),
        0
    );
    assert!(
        t.store()
            .add_screen_capture(&screen(Utc::now() + ChronoDuration::seconds(1), "chrome.exe", "x", true))
            .is_ok()
    );
}

#[test]
fn app_purge_refuses_frames_of_that_app_grabbed_before_it() {
    let _why = br_testwhy::why!("documented: purge app fences matching app captures grabbed before purge instant with case-insensitive .exe match (agents.md 3.4)");
    let t = TempStore::new();
    let before = Utc::now() - ChronoDuration::seconds(25);
    let id = t
        .store()
        .add_screen_capture(&screen(before - ChronoDuration::minutes(10), "notepad.exe", "row", true))
        .expect("add");
    t.store().set_embedding(&id, &vec_seeded(1), &vec_info()).expect("e");
    t.store().purge(&PurgeScope::for_app("notepad")).expect("purge");

    assert!(matches!(
        t.store().add_screen_capture(&screen(before, "notepad.exe", "t", true)),
        Err(StoreError::PurgedWindow(_))
    ));
    assert!(matches!(
        t.store().add_screen_capture(&screen(before, "Notepad", "t", true)),
        Err(StoreError::PurgedWindow(_))
    ));
    assert!(matches!(
        t.store().add_audio_capture(&audio(before, "said in notepad", "notepad")),
        Err(StoreError::PurgedWindow(_))
    ));
    assert!(matches!(
        t.store().add_replay_frame(&NewReplayFrame {
            ts: before,
            replay_id: "r1".to_string(),
            offset_ms: 0,
            app: "notepad".to_string(),
            title: "t".to_string(),
            monitor: 0,
            width: 64,
            height: 36,
            image: IMAGE.to_vec(),
            image_mime: "image/webp".to_string(),
            site: String::new(),
            captured_at: None,
        }),
        Err(StoreError::PurgedWindow(_))
    ));
    assert!(t.store().add_screen_capture(&screen(before, "chrome.exe", "t", true)).is_ok());
    assert!(
        t.store()
            .add_screen_capture(&screen(Utc::now() + ChronoDuration::seconds(1), "notepad.exe", "t", true))
            .is_ok()
    );
}

#[test]
fn site_purge_refuses_frames_of_that_site_grabbed_before_it() {
    let _why = br_testwhy::why!("documented: purge site fences normalised site captures grabbed before purge instant without blocking other sites (agents.md 3.4)");
    let t = TempStore::new();
    let before = Utc::now() - ChronoDuration::seconds(5);
    t.store().purge(&PurgeScope::for_site("www.Example.com")).expect("purge");

    let mut c1 = screen(before, "msedge.exe", "t", true);
    c1.site = "example.com".to_string();
    assert!(matches!(
        t.store().add_screen_capture(&c1),
        Err(StoreError::PurgedWindow(_))
    ));
    assert!(matches!(
        t.store().add_replay_frame(&NewReplayFrame {
            ts: before,
            replay_id: "r1".to_string(),
            offset_ms: 0,
            app: "msedge".to_string(),
            title: "t".to_string(),
            monitor: 0,
            width: 64,
            height: 36,
            image: IMAGE.to_vec(),
            image_mime: "image/webp".to_string(),
            site: "www.example.com".to_string(),
            captured_at: None,
        }),
        Err(StoreError::PurgedWindow(_))
    ));
    let mut c2 = screen(before, "msedge.exe", "t", true);
    c2.site = "other.org".to_string();
    assert!(t.store().add_screen_capture(&c2).is_ok());
    let mut c3 = screen(Utc::now() + ChronoDuration::seconds(1), "msedge.exe", "t", true);
    c3.site = "example.com".to_string();
    assert!(t.store().add_screen_capture(&c3).is_ok());
}

#[test]
fn audio_row_overlapping_a_purged_range_is_refused() {
    let _why = br_testwhy::why!("documented: audio rows overlapping a purged range over [ts, ts+duration] are refused by purge fence (agents.md 3.4)");
    let t = TempStore::new();
    let now = Utc::now();
    let from = now - ChronoDuration::seconds(5);
    t.store()
        .purge(&PurgeScope::range(from, now + ChronoDuration::minutes(1)))
        .expect("purge");
    assert!(matches!(
        t.store().add_audio_capture(&audio(
            from - ChronoDuration::milliseconds(600),
            "spoken across the start",
            "teams.exe",
        )),
        Err(StoreError::PurgedWindow(_))
    ));
    assert!(
        t.store()
            .add_audio_capture(&audio(
                from - ChronoDuration::seconds(10),
                "before the window",
                "teams.exe",
            ))
            .is_ok()
    );
}

fn heard(ts: chrono::DateTime<Utc>, source_app: &str, fg_app: &str) -> br_contracts::NewAudioCapture {
    br_contracts::NewAudioCapture {
        fg_app: fg_app.to_string(),
        ..audio(ts, "we ship on friday", source_app)
    }
}

#[test]
fn audio_capture_stores_fg_app() {
    let _why = br_testwhy::why!("documented: audio captures store sound source in app and distinct foreground app in fg_app (agents.md 3.4, 0cd8c6b)");
    let t = TempStore::new();
    let ts = Utc::now() - ChronoDuration::minutes(5);
    let id = t.store().add_audio_capture(&heard(ts, "teams", "brave")).expect("add");
    let d = t.store().get(&id).expect("get").expect("row");
    assert_eq!("teams", d.app);
    assert_eq!("brave", d.fg_app);
    let id = t.store().add_audio_capture(&heard(ts, "teams", "Teams")).expect("add");
    assert_eq!("", t.store().get(&id).expect("get").expect("row").fg_app);
}

#[test]
fn purge_app_removes_audio_heard_while_it_was_in_front() {
    let _why = br_testwhy::why!("documented: purge app removes audio rows matching either app or fg_app so audio heard in front is deleted (agents.md 3.4, 0cd8c6b)");
    let t = TempStore::new();
    let ts = Utc::now() - ChronoDuration::minutes(5);
    let in_front = t.store().add_audio_capture(&heard(ts, "teams", "brave")).expect("add");
    let other = t.store().add_audio_capture(&heard(ts, "teams", "notepad")).expect("add");
    t.store().purge(&PurgeScope::for_app("brave")).expect("purge");
    assert!(t.store().get(&in_front).expect("get").is_none());
    assert!(t.store().get(&other).expect("get").is_some());
}

#[test]
fn purge_app_matches_front_apps_with_non_ascii_capitals_s20_b13() {
    let _why = br_testwhy::why!("s20 B13: audio heard in front of an app such as \u{c9}cran.exe or \u{416}.exe stayed after deleting that app, because SQLite lower() changes ASCII letters only; the name is compared in Rust now");
    let t = TempStore::new();
    let ts = Utc::now() - ChronoDuration::minutes(5);
    let gone: Vec<String> = ["\u{c9}cran.exe", "\u{c9}cran", "\u{e9}cran.exe"]
        .iter()
        .map(|fg| t.store().add_audio_capture(&heard(ts, "spotify", fg)).expect("add"))
        .collect();
    let kept: Vec<String> = ["\u{416}.exe", ""]
        .iter()
        .map(|fg| t.store().add_audio_capture(&heard(ts, "spotify", fg)).expect("add"))
        .collect();
    let scope = PurgeScope::for_app("\u{c9}cran.exe");
    assert_eq!(3, t.store().count_purge(&scope).expect("count"));
    assert_eq!(3, t.store().purge(&scope).expect("purge"));
    for id in &gone {
        assert!(t.store().get(id).expect("get").is_none());
    }
    for id in &kept {
        assert!(t.store().get(id).expect("get").is_some());
    }
}

#[test]
fn fence_refuses_audio_whose_fg_app_was_purged() {
    let _why = br_testwhy::why!("documented: app purge fence refuses late audio rows whose fg_app matches the purged app (agents.md 3.4, 0cd8c6b)");
    let t = TempStore::new();
    let before = Utc::now() - ChronoDuration::seconds(25);
    t.store().purge(&PurgeScope::for_app("brave")).expect("purge");
    assert!(matches!(
        t.store().add_audio_capture(&heard(before, "teams", "brave")),
        Err(StoreError::PurgedWindow(_))
    ));
    assert!(t.store().add_audio_capture(&heard(before, "teams", "notepad")).is_ok());
}

#[test]
fn a_window_purge_takes_sound_that_runs_into_the_window() {
    let _why = br_testwhy::why!("sweep21 C3: delete last 5 minutes and the panic delete kept a transcript that began just before the window, with the words spoken inside it, and the preview did not count it; sound counts from its start to its end");
    let t = TempStore::new();
    let now = Utc::now();
    let ago = |s: i64| now - ChronoDuration::seconds(s);
    let sound = |from: i64, seconds: i32| {
        let mut a = audio(ago(from), "words", "zoom.exe");
        a.duration_ms = seconds * 1000;
        t.store().add_audio_capture(&a).unwrap()
    };
    let into = sound(2410, 30);
    let before = sound(2445, 30);
    let until = sound(2430, 30);
    let shot = t.store().add_screen_capture(&screen(ago(2401), "a.exe", "x", true)).unwrap();
    let scope = PurgeScope::range(ago(2400), ago(1800));
    assert_eq!(1, t.store().count_purge(&scope).unwrap());
    assert_eq!(1, t.store().purge(&scope).unwrap());
    let into2 = sound(310, 30);
    let last = PurgeScope::last(ChronoDuration::minutes(5));
    assert_eq!(1, t.store().count_purge(&last).unwrap());
    assert_eq!(1, t.store().purge(&last).unwrap());
    for id in [&into, &into2] {
        assert!(t.store().get(id).unwrap().is_none());
    }
    for id in [&before, &until] {
        assert!(t.store().get(id).unwrap().is_some());
    }
    assert_eq!(1, t.store().count_purge(&PurgeScope { kind: "id".into(), id: Some(shot), from: None, to: None, app: None, site: None }).unwrap());
}
