// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Screens whose AI work is done again: they stay visible and are kept from connected apps until then.

mod common;

use br_core::EncryptedStore;
use br_core::store::encrypted_store::redo::{REDO_CHECK, REDO_READ};
use chrono::{DateTime, Duration, Utc};
use common::{TempStore, screen};

fn stored(s: &EncryptedStore, at: DateTime<Utc>) -> String {
    let mut c = screen(at, "a.exe", "A", true);
    (c.text, c.ocr_rev) = (Some("words".to_string()), Some("cur".to_string()));
    let id = s.add_screen_capture(&c).unwrap();
    s.settle_without_vector(&id).unwrap();
    id
}

fn is_shown(s: &EncryptedStore, id: &str) -> bool {
    s.get_keyframe(id).unwrap().is_some()
}

#[test]
fn doubtful_screens_stay_visible_but_are_not_shared_until_they_are_done_again() {
    let _why = br_testwhy::why!("verified behavior (hardware order, step F): the text of a device that answered wrong may show private words, so connected apps and AI must not get it before it is read again, and the user must not lose the screen");
    let mut t = TempStore::new();
    let now = Utc::now();
    let old = stored(t.store(), now - Duration::hours(3));
    let bad = stored(t.store(), now - Duration::minutes(10));
    let from = (now - Duration::hours(1)).timestamp_millis();
    assert_eq!(t.store().queue_redo(from, now.timestamp_millis(), REDO_READ | REDO_CHECK).unwrap(), 1);
    t.close();
    t.reopen();

    let s = t.store();
    assert!(s.is_withheld(&bad) && !s.is_withheld(&old), "the queue is kept over a restart");
    assert!(is_shown(s, &bad));
    let mut ids = vec![old.clone(), bad.clone()];
    s.keep_shareable(&mut ids, |id| id);
    assert_eq!(ids, [old]);

    assert_eq!(s.redo_read_batch(10).unwrap().iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), [bad.as_str()]);
    s.redo_done(&bad, REDO_READ).unwrap();
    assert!(s.is_withheld(&bad), "the picture check still waits");
    assert_eq!(s.queue_rechecks().unwrap(), 1);
    s.redo_done(&bad, REDO_CHECK).unwrap();
    assert!(!s.is_withheld(&bad) && s.redo_waiting() == 0 && is_shown(s, &bad));
}

#[test]
fn work_done_late_counts_by_the_time_it_was_done() {
    let _why = br_testwhy::why!("verified behavior (hardware order, step F): an old screen indexed on a faulty device must be done again too, although its own time is before the last good test");
    let t = TempStore::new();
    let s = t.store();
    s.note_ai_times(true);
    let now = Utc::now();
    let old = stored(s, now - Duration::days(2));
    let from = (now - Duration::minutes(1)).timestamp_millis();
    let to = (now + Duration::minutes(1)).timestamp_millis();
    assert_eq!(s.queue_redo(from, to, REDO_CHECK).unwrap(), 1);
    assert!(s.is_withheld(&old));
}

#[test]
fn a_visible_screen_the_filter_would_drop_stays_and_is_never_shared() {
    let _why = br_testwhy::why!("verified behavior (hardware order, step F): the second check must not hide or delete a screen the user already sees, and must not hand it to connected apps either");
    let t = TempStore::new();
    let s = t.store();
    let now = Utc::now();
    let id = stored(s, now);
    s.queue_redo(now.timestamp_millis() - 1000, now.timestamp_millis() + 1000, REDO_CHECK).unwrap();
    assert_eq!(s.queue_rechecks().unwrap(), 1);
    s.recheck_flagged(&id).unwrap();
    assert!(is_shown(s, &id) && s.is_withheld(&id) && !s.needs_recheck(&id));
    assert_eq!(s.queue_rechecks().unwrap(), 0, "it is not checked over and over");
}
