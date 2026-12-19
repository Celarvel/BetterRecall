// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! 0.4.6 M6 unit tests for pure model residency policy (`Residency`).

use std::time::{Duration, Instant};

use br_worker::engine::residency::{Residency, Slot};

#[test]
fn for_edition_budgets() {
    let _why = br_testwhy::why!("documented: M6 (f946fce) Residency budget defaults to worker_share_mb for Full and Lite editions (agents.md 3.3)");
    let full = Residency::for_edition(false);
    assert_eq!(br_contracts::model_pick::worker_share_mb(false) as u32, full.budget_mb);
    let lite = Residency::for_edition(true);
    assert_eq!(br_contracts::model_pick::worker_share_mb(true) as u32, lite.budget_mb);
}

#[test]
fn make_room_evicts_lru_first() {
    let _why = br_testwhy::why!("documented: M6 (f946fce) Residency::make_room evicts least-recently-used unpinned model slots first to stay within budget (agents.md 3.3)");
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
    let _why = br_testwhy::why!("documented: M6 (f946fce) Residency::make_room never evicts pinned TextTower slot so search queries stay instant (agents.md 3.3)");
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
    let _why = br_testwhy::why!("documented: M6 (f946fce) Residency::make_room skips the slot currently being loaded or used (agents.md 3.3)");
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
fn make_room_skips_checked_out_slots() {
    let _why = br_testwhy::why!("bcd1132: concurrent lane checkout could be evicted by make_room; make_room_except must skip all checked-out slots");
    let t0 = Instant::now();
    let mut r = Residency::for_edition(false);
    r.budget_mb = 700;
    r.loaded(Slot::Ocr, 250, t0);
    r.loaded(Slot::Nsfw, 90, t0 + Duration::from_secs(10));
    r.loaded(Slot::Ner, 180, t0 + Duration::from_secs(20));

    let evict = r.make_room_except(850, &[Slot::Whisper, Slot::Ocr]);
    assert_eq!(vec![Slot::Nsfw, Slot::Ner], evict);
    assert!(!evict.contains(&Slot::Ocr));
}

#[test]
fn unloaded_frees_budget() {
    let _why = br_testwhy::why!("documented: M6 (f946fce) Residency::unloaded subtracts freed slot size from resident_mb budget accounting (agents.md 3.3)");
    let t0 = Instant::now();
    let mut r = Residency::for_edition(false);
    r.loaded(Slot::TextTower, 400, t0);
    r.loaded(Slot::Whisper, 800, t0);
    assert_eq!(1_200, r.resident_mb());
    r.unloaded(Slot::Whisper);
    assert_eq!(400, r.resident_mb());
}

#[test]
fn forgotten_whisper_stays_counted() {
    let _why = br_testwhy::why!("S18-3-04: a forgotten failed Whisper GPU pipeline was marked freed and residency under-counted ~850 MB; forgotten() keeps its cost resident");
    let t0 = Instant::now();
    let mut r = Residency::for_edition(false);
    r.budget_mb = 1_000;
    r.loaded(Slot::Whisper, 850, t0);
    r.forgotten(Slot::Whisper);
    r.unloaded(Slot::Whisper);
    assert!(!r.has(Slot::Whisper));
    assert_eq!(850, r.resident_mb());
    r.loaded(Slot::Ocr, 100, t0);
    assert_eq!(vec![Slot::Ocr], r.make_room(100, Slot::Ner));
}
