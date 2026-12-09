// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! 0.4.6 M6 unit tests for pure model residency policy (`Residency`).

use std::time::{Duration, Instant};

use br_worker::engine::residency::{Residency, Slot};

#[test]
fn for_edition_budgets() {
    let full = Residency::for_edition(false);
    assert_eq!(2_200, full.budget_mb);
    let lite = Residency::for_edition(true);
    assert_eq!(600, lite.budget_mb);
}

#[test]
fn make_room_evicts_lru_first() {
    let t0 = Instant::now();
    let mut r = Residency::for_edition(false);
    r.budget_mb = 1_000;
    r.loaded(Slot::TextTower, 400, t0);
    r.loaded(Slot::Whisper, 350, t0 + Duration::from_secs(10));
    r.loaded(Slot::Ocr, 250, t0 + Duration::from_secs(20));

    let evict = r.make_room(200, Slot::VisionTower);
    assert_eq!(vec![Slot::Whisper], evict);
}

#[test]
fn make_room_never_evicts_pinned_text() {
    let t0 = Instant::now();
    let mut r = Residency::for_edition(false);
    r.budget_mb = 800;
    r.loaded(Slot::TextTower, 600, t0);
    r.loaded(Slot::Nsfw, 150, t0 + Duration::from_secs(30));

    let evict = r.make_room(200, Slot::VisionTower);
    assert_eq!(vec![Slot::Nsfw], evict);
    assert!(!evict.contains(&Slot::TextTower));
}

#[test]
fn make_room_skips_in_use() {
    let t0 = Instant::now();
    let mut r = Residency::for_edition(false);
    r.budget_mb = 500;
    r.loaded(Slot::Ocr, 300, t0);
    r.loaded(Slot::Ner, 200, t0 + Duration::from_secs(10));

    let evict = r.make_room(100, Slot::Ocr);
    assert_eq!(vec![Slot::Ner], evict);
    assert!(!evict.contains(&Slot::Ocr));
}

#[test]
fn idle_lists_only_expired() {
    let t0 = Instant::now();
    let mut r = Residency::for_edition(false);
    r.loaded(Slot::Whisper, 800, t0);
    r.loaded(Slot::Ner, 200, t0 + Duration::from_secs(200));
    r.loaded(Slot::Ocr, 250, t0);

    let at_4min = r.idle(t0 + Duration::from_secs(240));
    assert!(at_4min.is_empty(), "{at_4min:?}");

    let at_6min = r.idle(t0 + Duration::from_secs(360));
    assert_eq!(vec![Slot::Whisper], at_6min);
}

#[test]
fn unloaded_frees_budget() {
    let t0 = Instant::now();
    let mut r = Residency::for_edition(false);
    r.loaded(Slot::TextTower, 400, t0);
    r.loaded(Slot::Whisper, 800, t0);
    assert_eq!(1_200, r.resident_mb());
    r.unloaded(Slot::Whisper);
    assert_eq!(400, r.resident_mb());
}
