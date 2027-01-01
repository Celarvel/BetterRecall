// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

mod common;

use std::fs;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use br_contracts::{DataPaths, NewScreenCapture, PurgeNotice, PurgeScope, RetentionSettings, Settings};
use br_core::{Connection, EncryptedStore, RedactedPicture, VectorCandidate, VectorFilter, VectorIndex, win32};
use chrono::{DateTime, Duration as ChronoDuration, TimeZone, Timelike, Utc};

use common::{
    FAKE_WEBP, TempHome, TempStore, audio, hex_upper, screen, seeded_bytes, vec_info, vec_seeded,
};

fn fixed_now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 12, 12, 0, 0).unwrap()
}

fn add_scored(
    s: &EncryptedStore,
    ts: DateTime<Utc>,
    change: Option<f64>,
    sw: bool,
    image: Option<Vec<u8>>,
) -> String {
    let cap = NewScreenCapture {
        ts,
        app: "code".to_string(),
        exe_path: r"C:\code.exe".to_string(),
        title: "main.cs".to_string(),
        monitor: 0,
        width: 1280,
        height: 720,
        d_hash: 0x1234,
        image: image.unwrap_or_else(|| FAKE_WEBP.to_vec()),
        image_mime: "image/webp".to_string(),
        keep_keyframe: true,
        site: String::new(),
        change,
        switch: sw,
        text: None,
        places: None,
        ocr_rev: None,
    };
    let id = s.add_screen_capture(&cap).expect("add");
    s.take_pending_embeddings(10).expect("take");
    let seed = (ts.second() + ts.minute() * 60) as i32;
    s.set_embedding(&id, &vec_seeded(seed), &vec_info()).expect("embed");
    id
}

#[test]
fn change_score_and_switch_flag_are_stored() {
    let _why = br_testwhy::why!("documented: captures store change_pct and is_switch across reopen for progressive thinning (agents.md 3.4)");
    let mut t = TempStore::new();
    let now = fixed_now();
    let a = add_scored(t.store(), now, Some(42.5), true, None);
    let b = t
        .store()
        .add_screen_capture(&screen(now + ChronoDuration::seconds(2), "chrome.exe", "Some window", true))
        .expect("add");
    assert_eq!(t.store().stored_score(&a).expect("s"), (Some(42.5), Some(true)));
    assert_eq!(t.store().stored_score(&b).expect("s"), (None, None));
    t.reopen();
    assert_eq!(t.store().stored_score(&a).expect("s"), (Some(42.5), Some(true)));
}

#[test]
fn thin_target_follows_the_period() {
    let _why = br_testwhy::why!("documented: progressive thinning target keeps ceil(n * (1 - p)) over p in 0..=1 (agents.md 3.4)");
    assert_eq!(EncryptedStore::thin_target(10, 0.0), 10);
    assert_eq!(EncryptedStore::thin_target(10, 0.5), 5);
    assert_eq!(EncryptedStore::thin_target(10, 0.95), 1);
    assert_eq!(EncryptedStore::thin_target(10, 1.0), 0);
}

#[test]
fn thinning_drops_smallest_changes_first_and_keeps_switches() {
    let _why = br_testwhy::why!("documented: progressive thinning deletes smallest change_pct non-switch screens first and never thins switch rows (agents.md 3.4)");
    let t = TempStore::new();
    let now = fixed_now();
    let r = RetentionSettings {
        days: 365,
        progressive_after_days: 7,
        progressive_over_days: 10,
    };
    let day = Utc.with_ymd_and_hms(2026, 11, 12, 0, 0, 0).unwrap() - ChronoDuration::days(13);
    let mut ids = Vec::new();
    for i in 0..20 {
        let ch = f64::from(i) * 5.0;
        let id = add_scored(
            t.store(),
            day + ChronoDuration::minutes(i64::from(i) + 1),
            Some(ch),
            false,
            None,
        );
        ids.push((id, ch));
    }
    let sw = add_scored(t.store(), day + ChronoDuration::minutes(30), Some(0.1), true, None);
    let fresh = add_scored(t.store(), now - ChronoDuration::days(1), Some(0.1), false, None);

    let deleted = t.store().thin_for_test(&r, now).expect("thin");
    assert_eq!(deleted, 12);
    for (id, change) in &ids {
        assert_eq!(*change >= 60.0, t.store().get(id).expect("g").is_some());
    }
    assert!(t.store().get(&sw).expect("g").is_some());
    assert!(t.store().get(&fresh).expect("g").is_some());
    assert_eq!(t.store().thin_for_test(&r, now).expect("thin 2"), 0);
    assert_eq!(
        t.store()
            .thin_for_test(&r, now + ChronoDuration::days(5))
            .expect("thin 3"),
        8
    );
    assert!(t.store().get(&sw).expect("g").is_some());
}

#[test]
fn thinning_off_and_legacy_rows_scored_from_dhash() {
    let _why = br_testwhy::why!("documented: progressiveAfterDays 0 disables thinning and pre-0.2 rows without change_pct are scored from dHash (agents.md 3.4)");
    let t = TempStore::new();
    let now = fixed_now();
    let day = Utc.with_ymd_and_hms(2026, 11, 12, 0, 0, 0).unwrap() - ChronoDuration::days(20);
    let mut legacy = Vec::new();
    for i in 0..4 {
        let id = t
            .store()
            .add_screen_capture(&screen(
                day + ChronoDuration::minutes(i + 1),
                "code",
                "same",
                true,
            ))
            .expect("add");
        t.store().take_pending_embeddings(10).expect("take");
        t.store().set_embedding(&id, &vec_seeded(i as i32), &vec_info()).expect("embed");
        legacy.push(id);
    }
    assert_eq!(
        t.store()
            .thin_for_test(
                &RetentionSettings {
                    days: 365,
                    progressive_after_days: 0,
                    progressive_over_days: 30,
                },
                now,
            )
            .expect("thin off"),
        0
    );
    assert_eq!(
        t.store()
            .thin_for_test(
                &RetentionSettings {
                    days: 365,
                    progressive_after_days: 1,
                    progressive_over_days: 1,
                },
                now,
            )
            .expect("thin on"),
        3
    );
    assert!(t.store().get(&legacy[0]).expect("g").is_some());
}

#[test]
fn delete_for_space_goes_oldest_day_first_in_progressive_order() {
    let _why = br_testwhy::why!("documented: delete_for_space deletes oldest day first in progressive order, dropping switches and audio last (agents.md 3.4)");
    let t = TempStore::new();
    let now = fixed_now();
    let d1 = Utc.with_ymd_and_hms(2026, 11, 12, 0, 0, 0).unwrap() - ChronoDuration::days(3);
    let old_switch = add_scored(t.store(), d1 + ChronoDuration::hours(1), Some(90.0), true, None);
    let old_big = add_scored(t.store(), d1 + ChronoDuration::hours(2), Some(80.0), false, None);
    let old_small = add_scored(t.store(), d1 + ChronoDuration::hours(3), Some(1.0), false, None);
    let aud = t
        .store()
        .add_audio_capture(&audio(d1 + ChronoDuration::hours(4), "hello there", "teams.exe"))
        .expect("audio");
    let newer = add_scored(t.store(), now - ChronoDuration::hours(1), Some(0.0), false, None);

    assert_eq!(t.store().delete_for_space(1).expect("d"), 1);
    assert!(t.store().get(&old_small).expect("g").is_none());
    assert_eq!(t.store().delete_for_space(1).expect("d"), 1);
    assert!(t.store().get(&old_big).expect("g").is_none());
    assert_eq!(t.store().delete_for_space(2).expect("d"), 2);
    assert!(t.store().get(&old_switch).expect("g").is_none());
    assert!(t.store().get(&aud).expect("g").is_none());
    assert!(t.store().get(&newer).expect("g").is_some());
    assert_eq!(t.store().delete_for_space(10).expect("d"), 1);
    assert_eq!(t.store().delete_for_space(10).expect("d"), 0);
}

#[test]
fn storage_use_counts_free_pages_and_empty_month_files_go() {
    let _why = br_testwhy::why!("documented: get_storage_use tracks live vs file bytes, empty keyframe month files are deleted, and incremental_vacuum shrinks files (agents.md 3.4)");
    let t = TempStore::new();
    let now = fixed_now();
    let big = seeded_bytes(3, 300_000);
    let old_month = now - ChronoDuration::days(70);
    for i in 0..5 {
        add_scored(
            t.store(),
            old_month + ChronoDuration::minutes(i),
            Some(i as f64),
            false,
            Some(big.clone()),
        );
    }
    for i in 0..5 {
        add_scored(
            t.store(),
            now - ChronoDuration::minutes(i + 1),
            Some(i as f64),
            false,
            Some(big.clone()),
        );
    }
    t.store().checkpoint().expect("cp");
    let before = t.store().get_storage_use().expect("use");
    assert!(before.live_bytes() > 2_500_000);
    let old_file = DataPaths::keyframes_dir(t.home.path())
        .join(format!("{}.db", old_month.format("%Y-%m")));
    assert!(old_file.exists());

    assert_eq!(t.store().delete_for_space(5).expect("d"), 5);
    assert!(!old_file.exists());
    assert_eq!(t.store().delete_for_space(2).expect("d"), 2);
    t.store().checkpoint().expect("cp");
    let after = t.store().get_storage_use().expect("use");
    assert!(
        after.live_bytes() < before.live_bytes() - 1_800_000,
        "{} vs {}",
        after.live_bytes(),
        before.live_bytes()
    );
    assert!(
        after.file_bytes < before.file_bytes - 1_800_000,
        "{} vs {}",
        after.file_bytes,
        before.file_bytes
    );
}

#[test]
fn maintenance_runs_thinning_with_settings() {
    let _why = br_testwhy::why!("documented: run_maintenance executes progressive thinning according to retention settings (agents.md 3.4)");
    let t = TempStore::new();
    let old = Utc::now() - ChronoDuration::days(25);
    let a = add_scored(t.store(), old, Some(1.0), false, None);
    let b = add_scored(t.store(), old + ChronoDuration::minutes(1), Some(50.0), true, None);
    let mut s = Settings::default();
    s.retention.days = 30;
    s.retention.progressive_after_days = 7;
    s.retention.progressive_over_days = 10;
    t.store().run_maintenance(&s, true).expect("maint");
    assert!(t.store().get(&a).expect("g").is_none());
    assert!(t.store().get(&b).expect("g").is_some());
}

fn legacy_month(t: &TempStore, count: usize, keep: usize) -> (String, Vec<(String, Vec<u8>)>) {
    let now = Utc::now();
    let month = now.format("%Y-%m").to_string();
    let mut images = Vec::new();
    for i in 0..count {
        let img = seeded_bytes(i as i32, 60_000);
        let mut cap = screen(
            now - ChronoDuration::seconds((count - i) as i64),
            "chrome.exe",
            "Some window",
            true,
        );
        cap.image = img.clone();
        let id = t.store().add_screen_capture(&cap).expect("add");
        t.store().take_pending_embeddings(10).expect("take");
        t.store().set_embedding(&id, &vec_seeded(i as i32), &vec_info()).expect("embed");
        images.push((id, img));
    }
    t.store()
        .exec_month_for_test(&month, "PRAGMA auto_vacuum=NONE; VACUUM;")
        .expect("legacy vacuum");
    for (id, _) in images.iter().take(count - keep) {
        assert_eq!(t.store().purge(&PurgeScope::for_id(id)).expect("purge"), 1);
    }
    t.store().checkpoint().expect("cp");
    t.store().set_legacy_rebuild_min_free_bytes(256 * 1024);
    (month, images.into_iter().skip(count - keep).collect())
}

fn has_tmp_files(dir: &std::path::Path) -> bool {
    fs::read_dir(dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().contains(".tmp"))
}

#[test]
fn legacy_month_file_is_rebuilt_without_vacuum() {
    let _why = br_testwhy::why!("documented: pre-0.2 keyframe month files with excess free space rebuild into auto_vacuum=INCREMENTAL without VACUUM (agents.md 3.4)");
    let mut t = TempStore::new();
    let now = Utc::now();
    let month = now.format("%Y-%m").to_string();
    let mut images = Vec::new();
    for i in 0..12 {
        let img = seeded_bytes(i, 200_000);
        let mut cap = screen(
            now - ChronoDuration::seconds(i64::from(i) + 1),
            "chrome.exe",
            "Some window",
            true,
        );
        cap.image = img.clone();
        let id = t.store().add_screen_capture(&cap).expect("add");
        t.store().take_pending_embeddings(10).expect("take");
        t.store().set_embedding(&id, &vec_seeded(i), &vec_info()).expect("embed");
        images.push((id, img));
    }
    t.store()
        .exec_month_for_test(&month, "PRAGMA auto_vacuum=NONE; VACUUM;")
        .expect("none");
    assert_eq!(
        t.store().query_month_i64_for_test(&month, "PRAGMA auto_vacuum").expect("q"),
        Some(0)
    );
    for (id, _) in images.iter().take(9) {
        assert_eq!(t.store().purge(&PurgeScope::for_id(id)).expect("p"), 1);
    }
    t.store().checkpoint().expect("cp");
    let path = DataPaths::keyframes_dir(t.home.path()).join(format!("{month}.db"));
    let before = fs::metadata(&path).expect("meta").len();
    assert!(
        t.store()
            .query_month_i64_for_test(&month, "PRAGMA freelist_count")
            .expect("q")
            .unwrap_or(0)
            > 0
    );

    t.store().set_legacy_rebuild_min_free_bytes(256 * 1024);
    let mut s = Settings::default();
    s.retention.days = 3650;
    t.store().run_maintenance(&s, true).expect("maint");

    let after = fs::metadata(&path).expect("meta").len();
    assert!(after < before / 2, "{after} vs {before}");
    assert!(!has_tmp_files(&DataPaths::keyframes_dir(t.home.path())));
    for (id, bytes) in images.iter().skip(9) {
        assert_eq!(t.store().get_keyframe(id).expect("kf").expect("s").bytes, *bytes);
    }
    assert_eq!(
        t.store().query_month_i64_for_test(&month, "PRAGMA auto_vacuum").expect("q"),
        Some(2)
    );
    t.reopen();
    for (id, bytes) in images.iter().skip(9) {
        assert_eq!(t.store().get_keyframe(id).expect("kf").expect("s").bytes, *bytes);
    }
}

#[test]
fn legacy_rebuild_pauses_for_a_purge_and_resumes() {
    let _why = br_testwhy::why!("documented: legacy month rebuild pauses between batches for priority purge callers, resumes next slice, and drops purged keyframes (agents.md 3.4)");
    let t = TempStore::new();
    let (month, kept) = legacy_month(&t, 40, 10);
    let store_arc = Arc::new(t);
    store_arc.store().set_rebuild_batch_rows(2);

    let purge_handle: Arc<Mutex<Option<thread::JoinHandle<usize>>>> = Arc::new(Mutex::new(None));
    let kept0 = kept[0].0.clone();
    let store_hook = store_arc.clone();
    let handle_hook = purge_handle.clone();
    store_arc.store().set_after_rebuild_batch(Some(Arc::new(move || {
        let mut guard = handle_hook.lock().expect("h");
        if guard.is_some() {
            return;
        }
        let s2 = store_hook.clone();
        let id = kept0.clone();
        *guard = Some(thread::spawn(move || {
            s2.store().purge(&PurgeScope::for_id(&id)).expect("purge")
        }));
        let sw = Instant::now();
        while store_hook.store().priority_waiters() == 0 && sw.elapsed() < Duration::from_secs(5) {
            thread::sleep(Duration::from_millis(1));
        }
    })));

    let mut s = Settings::default();
    s.retention.days = 3650;
    store_arc.store().run_maintenance(&s, true).expect("maint");

    let h = purge_handle.lock().expect("h").take().expect("spawned");
    assert_eq!(h.join().expect("join"), 1);
    assert!(store_arc.store().rebuild_pauses() >= 1);
    assert!(store_arc.store().get_keyframe(&kept[0].0).expect("kf").is_none());
    for (id, bytes) in kept.iter().skip(1) {
        assert_eq!(store_arc.store().get_keyframe(id).expect("kf").expect("s").bytes, *bytes);
    }
    assert_eq!(
        store_arc.store().query_month_i64_for_test(&month, "PRAGMA auto_vacuum").expect("q"),
        Some(2)
    );
    assert_eq!(
        store_arc.store().query_month_i64_for_test(&month, "SELECT count(*) FROM kf").expect("q"),
        Some(9)
    );
    assert!(!has_tmp_files(&DataPaths::keyframes_dir(store_arc.home.path())));
}

#[test]
fn failed_legacy_rebuild_leaves_the_month_and_the_maintenance_running() {
    let _why = br_testwhy::why!("documented: failed legacy month rebuild cleans .tmp files, leaves the original month intact, and lets maintenance continue (agents.md 3.4)");
    let t = TempStore::new();
    let (month, kept) = legacy_month(&t, 20, 5);
    t.store()
        .exec_month_for_test(
            &month,
            "UPDATE kf SET data = 'not a blob' WHERE rid = (SELECT max(rid) FROM kf)",
        )
        .expect("corrupt");
    let mut s = Settings::default();
    s.retention.days = 3650;
    t.store().run_maintenance(&s, true).expect("maint");

    for (id, bytes) in &kept[..kept.len() - 1] {
        assert_eq!(t.store().get_keyframe(id).expect("kf").expect("s").bytes, *bytes);
    }
    assert_eq!(
        t.store().query_month_i64_for_test(&month, "PRAGMA auto_vacuum").expect("q"),
        Some(0)
    );
    assert!(!has_tmp_files(&DataPaths::keyframes_dir(t.home.path())));
}

#[test]
fn closing_the_store_drops_a_paused_rebuild() {
    let _why = br_testwhy::why!("documented: closing EncryptedStore drops any paused legacy month rebuild and removes its .tmp file (agents.md 3.4)");
    let mut t = TempStore::new();
    let (month, _) = legacy_month(&t, 20, 5);
    t.store().set_rebuild_batch_rows(1);
    let paused = t
        .store()
        .release_free_pages_paused_for_test(&month)
        .expect("pause");
    assert!(paused);
    assert!(has_tmp_files(&DataPaths::keyframes_dir(t.home.path())));
    t.close();
    assert!(!has_tmp_files(&DataPaths::keyframes_dir(t.home.path())));
}

#[test]
fn store_db_vacuum_respects_the_ram_budget() {
    let _why = br_testwhy::why!("documented: store.db full VACUUM runs only when live bytes are within the configured RAM budget (agents.md 3.4)");
    let t = TempStore::new();
    let old = Utc::now() - ChronoDuration::hours(2);
    for i in 0..400 {
        let chunk = seeded_bytes(i, 8000);
        t.store()
            .add_audio_capture(&audio(
                old + ChronoDuration::seconds(i64::from(i)),
                &hex_upper(&chunk),
                "teams.exe",
            ))
            .expect("audio");
    }
    t.store()
        .purge(&PurgeScope::range(
            old - ChronoDuration::seconds(1),
            old + ChronoDuration::seconds(375),
        ))
        .expect("purge");
    t.store().checkpoint().expect("cp");
    let db = DataPaths::store_db(t.home.path());
    let before = fs::metadata(&db).expect("meta").len();

    let mut s = Settings::default();
    s.retention.days = 3650;
    t.store().set_vacuum_ram_budget_bytes(0);
    t.store().run_maintenance(&s, true).expect("maint 0");
    t.store().checkpoint().expect("cp");
    assert!(
        fs::metadata(&db).expect("meta").len() >= before,
        "vacuumed over the budget"
    );

    t.store().set_vacuum_ram_budget_bytes(32 * 1024 * 1024);
    t.store().run_maintenance(&s, true).expect("maint 32M");
    t.store().checkpoint().expect("cp");
    let after = fs::metadata(&db).expect("meta").len();
    assert!(after < before / 2, "{after} vs {before}");
}

#[test]
fn maintenance_sweeps_keyframes_whose_row_is_gone() {
    let _why = br_testwhy::why!("documented: first maintenance after open deletes orphan keyframe blobs whose capture row is gone after a crash (agents.md 3.4)");
    let t = TempStore::new();
    let kept = t
        .store()
        .add_screen_capture(&screen(
            Utc::now() - ChronoDuration::minutes(5),
            "chrome.exe",
            "kept",
            true,
        ))
        .expect("add");
    assert!(
        t.store()
            .take_pending_embeddings(10)
            .expect("take")
            .iter()
            .any(|j| j.id == kept)
    );
    t.store().set_embedding(&kept, &vec_seeded(1), &vec_info()).expect("embed");

    let lost = t
        .store()
        .add_screen_capture(&screen(
            Utc::now() - ChronoDuration::minutes(4),
            "chrome.exe",
            "crashed delete",
            true,
        ))
        .expect("add");
    assert_eq!(t.store().keyframe_count_for_test().expect("cnt"), 2);
    t.store().delete_row_keep_image_for_test(&lost).expect("del");
    assert_eq!(t.store().keyframe_count_for_test().expect("cnt"), 2);
    t.store().run_maintenance(&Settings::default(), true).expect("maint");
    assert_eq!(t.store().keyframe_count_for_test().expect("cnt"), 1);
    assert!(t.store().get_keyframe(&kept).expect("kf").is_some());
}

#[test]
fn purge_and_keyframe_reads_run_while_maintenance_runs() {
    let _why = br_testwhy::why!("documented: maintenance yields writer lock between slices so purge and keyframe reads run without stalling (agents.md 3.4)");
    let t = TempStore::new();
    let now = Utc::now();
    let mut ids = Vec::new();
    for i in 0..200 {
        ids.push(
            t.store()
                .add_screen_capture(&screen(
                    now - ChronoDuration::days(40) + ChronoDuration::seconds(i),
                    "chrome.exe",
                    &format!("old {i}"),
                    true,
                ))
                .expect("add"),
        );
    }
    let recent = t
        .store()
        .add_screen_capture(&screen(
            now - ChronoDuration::minutes(1),
            "chrome.exe",
            "recent",
            true,
        ))
        .expect("add");
    let mut s = Settings::default();
    s.retention.days = 30;
    let store = t.store();
    let purged = thread::scope(|scope| {
        let m = scope.spawn(|| store.run_maintenance(&s, true).expect("maint"));
        let p = scope.spawn(|| {
            store
                .purge(&PurgeScope::last(ChronoDuration::minutes(10)))
                .expect("purge")
        });
        let r = scope.spawn(|| store.get_keyframe(&recent).expect("kf"));
        m.join().expect("m");
        let _ = r.join().expect("r");
        p.join().expect("p")
    });
    assert_eq!(purged, 1);
    assert_eq!(store.keyframe_count_for_test().expect("cnt"), 0);
    for id in &ids {
        assert!(store.get(id).expect("g").is_none());
    }
}

struct BlockingIndex {
    entered: (Mutex<bool>, Condvar),
    release: (Mutex<bool>, Condvar),
    on_remove: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
}

impl BlockingIndex {
    fn new() -> Self {
        Self {
            entered: (Mutex::new(false), Condvar::new()),
            release: (Mutex::new(true), Condvar::new()),
            on_remove: Mutex::new(None),
        }
    }

    fn reset_release(&self) {
        *self.release.0.lock().unwrap() = false;
    }

    fn set_release(&self) {
        *self.release.0.lock().unwrap() = true;
        self.release.1.notify_all();
    }

    fn wait_entered(&self, timeout: Duration) -> bool {
        let g = self.entered.0.lock().unwrap();
        let (g, _) = self.entered.1.wait_timeout_while(g, timeout, |v| !*v).unwrap();
        *g
    }
}

impl VectorIndex for BlockingIndex {
    fn count(&self) -> usize {
        0
    }
    fn upsert(&self, _: i64, _: &[f32], _: i64, _: i32, _: &str, _: &str) {
        *self.entered.0.lock().unwrap() = true;
        self.entered.1.notify_all();
        let g = self.release.0.lock().unwrap();
        let _ = self
            .release
            .1
            .wait_timeout_while(g, Duration::from_secs(10), |v| !*v)
            .unwrap();
    }
    fn remove(&self, _: i64) {
        if let Some(ref cb) = *self.on_remove.lock().unwrap() {
            cb();
        }
    }
    fn clear(&self) {}
    fn scan(&self, _: &[f32], _: VectorFilter, _: usize) -> Vec<VectorCandidate> {
        Vec::new()
    }
    fn app_id(&self, _: &str) -> i32 {
        0
    }
}

#[test]
fn encrypted_store_cancel_maintenance_and_bounded_checkpoint_do_not_deadlock() {
    let _why = br_testwhy::why!("5bdf397: shutdown stalled waiting on maintenance or WAL checkpoint; cancel_maintenance and bounded checkpoint_timeout must not deadlock");
    let home = TempHome::new(None);
    let mut key = vec![0u8; 32];
    win32::fill_random(&mut key);
    let index = Arc::new(BlockingIndex::new());
    let k2 = key.clone();
    let store = Arc::new(
        EncryptedStore::open(home.path(), move || k2.clone(), Some(index.clone())).expect("open"),
    );
    let s_cancel = store.clone();
    *index.on_remove.lock().unwrap() = Some(Box::new(move || s_cancel.cancel_maintenance()));

    let id = store
        .add_screen_capture(&screen(
            Utc::now() - ChronoDuration::days(60),
            "notepad.exe",
            "old",
            true,
        ))
        .expect("add");
    index.reset_release();

    let s_embed = store.clone();
    let id_embed = id.clone();
    let embed_thread = thread::spawn(move || {
        s_embed
            .set_embedding(&id_embed, &vec_seeded(1), &vec_info())
            .expect("embed")
    });
    assert!(index.wait_entered(Duration::from_secs(5)));

    assert!(!store.checkpoint_timeout(Duration::from_millis(40)).expect("cp"));
    index.set_release();
    embed_thread.join().expect("join");
    assert!(store.checkpoint_timeout(Duration::from_secs(5)).expect("cp"));

    let notice = Arc::new(Mutex::new(None::<PurgeNotice>));
    let n2 = notice.clone();
    store.on_purged(move |n| *n2.lock().unwrap() = Some(n.clone()));
    let mut settings = Settings::default();
    settings.retention.days = 30;
    store.run_maintenance(&settings, true).expect("maint");
    let got = notice.lock().unwrap().clone().expect("notice");
    assert!(got.ids.contains(&id));
}

#[test]
fn durable_move_replaces_the_target() {
    let _why = br_testwhy::why!("documented: win32::move_durable atomically replaces target file with write-through for key and settings persistence (agents.md 3.4)");
    let h = TempHome::new(None);
    let a = h.path().join("a.tmp");
    let b = h.path().join("b.bin");
    fs::write(&b, "old").unwrap();
    fs::write(&a, "new").unwrap();
    win32::move_durable(&a, &b).unwrap();
    assert!(!a.exists());
    assert_eq!("new", fs::read_to_string(&b).unwrap());
    assert!(win32::move_durable(&a, &b).is_err());
}

#[test]
fn replace_file_and_move_replace_preserve_io_error_kind_s3_18() {
    let _why = br_testwhy::why!("S3-18 (13f64ff): replace_file and move_replace passed HRESULT as errno; win32_to_io must preserve io::ErrorKind");
    let h = TempHome::new(None);
    let missing = h.path().join("does-not-exist.tmp");
    let target = h.path().join("target.bin");
    fs::write(&target, "existing").unwrap();

    let err_replace = win32::replace_file(&missing, &target).expect_err("replace missing");
    assert_eq!(
        std::io::ErrorKind::NotFound,
        err_replace.kind(),
        "replace_file must preserve Win32 ErrorKind (got {err_replace:?})"
    );

    let err_move = win32::move_replace(&missing, &target).expect_err("move missing");
    assert_eq!(
        std::io::ErrorKind::NotFound,
        err_move.kind(),
        "move_replace must preserve Win32 ErrorKind (got {err_move:?})"
    );
}

#[test]
fn recent_bytes_sums_last_24h_across_months() {
    let _why = br_testwhy::why!("documented: recent_bytes sums capture keyframe and vector bytes over the last 24h across month boundaries for storage estimate (agents.md 3.4, a470ac3)");
    let t = TempStore::new();
    let t1 = DateTime::parse_from_rfc3339("2026-01-31T22:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let t2 = DateTime::parse_from_rfc3339("2026-01-31T23:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let t3 = DateTime::parse_from_rfc3339("2026-02-01T00:30:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let t4 = DateTime::parse_from_rfc3339("2026-02-01T02:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let old = DateTime::parse_from_rfc3339("2026-01-30T20:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let b1 = vec![1u8; 10_000];
    let b2 = vec![2u8; 15_000];
    let b3 = vec![3u8; 20_000];
    let b4 = vec![4u8; 25_000];
    let b_old = vec![5u8; 99_000];
    add_scored(t.store(), old, Some(1.0), false, Some(b_old));
    add_scored(t.store(), t1, Some(1.0), false, Some(b1));
    add_scored(t.store(), t2, Some(1.0), false, Some(b2));
    add_scored(t.store(), t3, Some(1.0), false, Some(b3));
    add_scored(t.store(), t4, Some(1.0), false, Some(b4));
    let recent = t.store().recent_bytes(t1.timestamp_millis()).expect("recent");
    assert_eq!(4, recent.captures);
    let vec_bytes = 4 * (768 * 4 + 768 / 8);
    assert_eq!(70_000 + vec_bytes, recent.keyframe_bytes);
    assert!((recent.hours_covered - 4.0).abs() < 0.01, "{}", recent.hours_covered);
}

fn raw_month_db(t: &TempStore, ts: DateTime<Utc>) -> Connection {
    let path = DataPaths::keyframes_dir(t.home.path()).join(format!("{}.db", ts.format("%Y-%m")));
    let c = Connection::open(&path).expect("open month");
    c.exec_batch("PRAGMA cipher='sqlcipher'").expect("cipher");
    c.exec_batch("PRAGMA legacy=4").expect("legacy");
    c.exec_batch(&format!("PRAGMA key=\"x'{}'\"", hex_upper(&t.key))).expect("key");
    c
}

#[test]
fn an_image_that_could_not_be_deleted_goes_with_the_next_maintenance() {
    let _why = br_testwhy::why!("PRIVACY: fix070-embed: an unkept, failed or dropped image whose delete met a locked keyframe file stayed on disk; the next maintenance removes every image no row owns");
    let t = TempStore::new();
    let s = t.store();
    let ts = Utc::now() - ChronoDuration::minutes(5);
    let ids: Vec<String> = ["embedded", "failed", "dropped"]
        .iter()
        .map(|n| s.add_screen_capture(&screen(ts, "chrome.exe", n, false)).expect("add"))
        .collect();
    let kept = s
        .add_screen_capture(&screen(ts, "chrome.exe", "kept", true))
        .expect("add");
    s.run_maintenance(&Settings::default(), true).expect("first sweep");
    assert_eq!(s.keyframe_count_for_test().expect("cnt"), 4);

    let lock = raw_month_db(&t, ts);
    lock.exec_batch("BEGIN IMMEDIATE").expect("lock");
    s.set_embedding(&ids[0], &vec_seeded(1), &vec_info()).expect("the vector itself is saved");
    s.fail_embedding(&ids[1], "bad image").expect("fail");
    s.drop_capture(&ids[2], "nsfw").expect("the row itself is gone");
    lock.exec_batch("ROLLBACK").expect("unlock");
    assert_eq!(s.stats().expect("stats").pending_embeddings, 1);
    assert_eq!(s.keyframe_count_for_test().expect("cnt"), 4);

    s.run_maintenance(&Settings::default(), true).expect("sweep");
    assert_eq!(s.keyframe_count_for_test().expect("cnt"), 1);
    s.set_embedding(&kept, &vec_seeded(2), &vec_info()).expect("embed");
    assert!(s.get_keyframe(&kept).expect("kf").is_some());
}

#[test]
fn an_unreadable_keyframe_file_does_not_stop_the_other_captures() {
    let _why = br_testwhy::why!("fix070-embed: one keyframe file that could not be read made every take of embedding jobs fail, so nothing was indexed; only its captures wait now");
    let mut t = TempStore::new();
    let now = Utc::now();
    let old = now - ChronoDuration::days(40);
    t.store()
        .add_screen_capture(&screen(old, "chrome.exe", "old month", true))
        .expect("add");
    let good = t
        .store()
        .add_screen_capture(&screen(now, "chrome.exe", "this month", true))
        .expect("add");
    t.close();
    let month = DataPaths::keyframes_dir(t.home.path()).join(format!("{}.db", old.format("%Y-%m")));
    let bytes = fs::read(&month).expect("read");
    fs::write(&month, vec![0x5Au8; 8192]).expect("spoil");
    t.reopen();
    let jobs = t.store().take_pending_embeddings(8).expect("take");
    assert_eq!(jobs.iter().map(|j| j.id.clone()).collect::<Vec<_>>(), vec![good]);
    assert_eq!(t.store().stats().expect("stats").pending_embeddings, 2);

    assert_eq!(t.store().readable_embedding_count().expect("readable"), 1);

    t.close();
    fs::write(&month, bytes).expect("restore");
    t.reopen();
    assert_eq!(t.store().take_pending_embeddings(8).expect("take").len(), 2);
}

#[test]
fn many_captures_of_an_unreadable_month_do_not_starve_older_months() {
    let _why = br_testwhy::why!("fix070-embed F1: jobs are taken newest first, so 60 captures of one unreadable month kept every older month waiting and a reindex never ended; the month is left out of the query for a while");
    let mut t = TempStore::new();
    let bad = Utc::now() - ChronoDuration::days(40);
    let older = Utc::now() - ChronoDuration::days(80);
    for i in 0..60 {
        t.store()
            .add_screen_capture(&screen(bad + ChronoDuration::seconds(i), "chrome.exe", "bad", true))
            .expect("add");
    }
    let mut good: Vec<String> = (0..3)
        .map(|i| {
            t.store()
                .add_screen_capture(&screen(
                    older + ChronoDuration::seconds(i),
                    "chrome.exe",
                    "older",
                    true,
                ))
                .expect("add")
        })
        .collect();
    t.close();
    let month = DataPaths::keyframes_dir(t.home.path()).join(format!("{}.db", bad.format("%Y-%m")));
    fs::write(&month, vec![0x5Au8; 8192]).expect("spoil");
    t.reopen();
    let mut got: Vec<String> = t
        .store()
        .take_pending_embeddings(8)
        .expect("take")
        .into_iter()
        .map(|j| j.id)
        .collect();
    good.sort();
    got.sort();
    assert_eq!(got, good);
    for id in &good {
        t.store().set_embedding(id, &vec_seeded(1), &vec_info()).expect("embed");
    }
    assert!(t.store().take_pending_embeddings(8).expect("take").is_empty());
    assert_eq!(t.store().readable_embedding_count().expect("readable"), 0);
    assert_eq!(t.store().pending_embedding_count().expect("all"), 60);
}

#[test]
fn the_image_sweep_reaches_past_its_first_batch() {
    let _why = br_testwhy::why!("fix070-embed F4: the image sweep read a whole month under the write lock (1 s at 250,000 rows); it goes in batches now and must still reach the last image");
    let t = TempStore::new();
    let s = t.store();
    s.seed_backlog_for_selftest(1200, t.home.path(), FAKE_WEBP, "image/webp").expect("seed");
    let lost = s
        .add_screen_capture(&screen(
            Utc::now() - ChronoDuration::days(1),
            "chrome.exe",
            "lost",
            true,
        ))
        .expect("add");
    s.delete_row_keep_image_for_test(&lost).expect("del");
    assert_eq!(s.keyframe_count_for_test().expect("cnt"), 1201);
    s.run_maintenance(&Settings::default(), false).expect("maint");
    assert_eq!(s.keyframe_count_for_test().expect("cnt"), 1200);
}

#[test]
fn a_screen_settled_without_a_vector_keeps_no_unkept_image() {
    let _why = br_testwhy::why!("PRIVACY: fix070-embed (90aa3425): with keep images off, screens without text settled without a vector kept their image; settling deletes it, and maintenance removes the ones left behind by older versions");
    let t = TempStore::new();
    let s = t.store();
    s.ensure_embedding_space(&vec_info()).expect("space");
    let ts = Utc::now() - ChronoDuration::minutes(5);
    let add = |n: &str, keep: bool| s.add_screen_capture(&screen(ts, "chrome.exe", n, keep)).expect("add");
    let unkept = add("unkept", false);
    let kept = add("kept", true);
    s.settle_without_vector(&unkept).expect("settle");
    s.settle_without_vector(&kept).expect("settle");
    assert_eq!(s.keyframe_count_for_test().expect("cnt"), 1);
    assert!(s.get_keyframe(&unkept).expect("kf").is_none());
    assert!(s.get_keyframe(&kept).expect("kf").is_some());
    let row = |id: &str| s.get(id).expect("get").expect("row");
    assert_eq!(row(&unkept).title, "unkept");

    let old = add("left behind", false);
    let queued = add("queued again", false);
    let waiting = add("not checked yet", false);
    let lock = raw_store_db(&t);
    lock.exec_batch(&format!(
        "UPDATE captures SET state=1 WHERE id IN ('{old}', '{queued}');
         DELETE FROM jobs WHERE rid=(SELECT rid FROM captures WHERE id='{old}');"
    ))
    .expect("old version state");
    drop(lock);
    assert!(s.get_keyframe(&old).expect("kf").is_some());
    s.run_maintenance(&Settings::default(), true).expect("maint");
    assert!(s.get_keyframe(&old).expect("kf").is_none());
    assert!(s.get_keyframe(&queued).expect("kf").is_some());
    assert_eq!(s.keyframe_count_for_test().expect("cnt"), 3);
    let jobs = s.take_pending_embeddings(8).expect("take");
    assert!(jobs.iter().any(|j| j.id == waiting && j.image.is_some()));
}

fn raw_store_db(t: &TempStore) -> Connection {
    let c = Connection::open(&DataPaths::store_db(t.home.path())).expect("open store");
    c.exec_batch("PRAGMA cipher='sqlcipher'").expect("cipher");
    c.exec_batch("PRAGMA legacy=4").expect("legacy");
    c.exec_batch(&format!("PRAGMA key=\"x'{}'\"", hex_upper(&t.key))).expect("key");
    c
}

#[test]
fn set_aside_captures_come_back_one_pass_at_a_time() {
    let _why = br_testwhy::why!("sweep21 F1: state 2 captures were never queued again; requeue_set_aside hands each one back once per pass, newest first, and only while its image is there");
    let t = TempStore::new();
    let s = t.store();
    let ts = Utc::now() - ChronoDuration::minutes(5);
    let ids: Vec<String> = (0..5)
        .map(|i| {
            let at = ts + ChronoDuration::seconds(i / 2);
            s.add_screen_capture(&screen(at, "code.exe", &format!("aside{i}"), i != 0)).expect("add")
        })
        .collect();
    s.fail_embedding(&ids[0], "x").expect("unkept: image gone");
    for id in &ids[1..] {
        s.set_aside_unchecked(id, "x").expect("aside");
    }
    assert_eq!(0, s.pending_new_count().expect("count"));
    let mut seen = Vec::new();
    let mut before = None;
    loop {
        let rows = s.requeue_set_aside(before, 2).expect("requeue");
        let Some(last) = rows.last() else { break };
        before = Some(last.at);
        for r in rows {
            s.set_aside_unchecked(&r.id, "again").expect("aside");
            seen.push(r.id);
        }
    }
    let mut want = ids[1..].to_vec();
    want.reverse();
    assert_eq!(want, seen);
    assert_eq!(1, s.requeue_set_aside(None, 1).expect("requeue").len());
    assert_eq!(1, s.pending_new_count().expect("count"));
}

#[test]
fn an_unkept_image_waits_while_its_capture_is_set_aside() {
    let _why = br_testwhy::why!("sweep21 F1: setting an unchecked capture aside must keep its image, else the sensitive-image check can never run and the capture is lost");
    let t = TempStore::new();
    let s = t.store();
    let id = s
        .add_screen_capture(&screen(Utc::now(), "code.exe", "aside", false))
        .expect("add");
    s.set_aside_unchecked(&id, "x").expect("aside");
    s.run_maintenance(&Settings::default(), false).expect("maint");
    assert_eq!(1, s.keyframe_count_for_test().expect("images"));
    assert_eq!(1, s.requeue_set_aside(None, 5).expect("requeue").len());
    s.settle_given_up(&id).expect("settle");
    assert_eq!(0, s.keyframe_count_for_test().expect("images"));
}

#[test]
fn a_purge_that_cannot_delete_an_image_finishes_everything_else() {
    let _why = br_testwhy::why!("PRIVACY: fix070-embed purge: a keyframe file that was locked ended the purge early, so search history, audit hashes, pause spans and the purge fence were skipped; every step runs, the error names what is left and the sweep removes it");
    let t = TempStore::new();
    let s = t.store();
    let now = Utc::now();
    let ts = now - ChronoDuration::minutes(5);
    let id = s.add_screen_capture(&screen(ts, "bank.exe", "secret", true)).expect("add");
    s.run_maintenance(&Settings::default(), false).expect("first sweep");
    s.add_history("secret search", ts, 50).expect("history");
    s.add_pause_span(ts, ts + ChronoDuration::minutes(1), "bank.exe").expect("span");
    s.append_audit(&br_contracts::AuditEntry {
        ts,
        pipe: "ui".to_string(),
        client_pid: 1,
        client_image: "x.exe".to_string(),
        verb: "search".to_string(),
        result_count: 1,
        query_sha256: "abc".to_string(),
    })
    .expect("audit");
    let notices = Arc::new(Mutex::new(Vec::<PurgeNotice>::new()));
    let n2 = notices.clone();
    s.on_purged(move |n| n2.lock().unwrap().push(n.clone()));

    let lock = raw_month_db(&t, ts);
    lock.exec_batch("BEGIN IMMEDIATE").expect("lock");
    let from = now - ChronoDuration::minutes(10);
    let res = s.purge(&PurgeScope::range(from, now));
    lock.exec_batch("ROLLBACK").expect("unlock");
    assert!(s.get(&id).expect("get").is_none());
    assert!(s.history(10).expect("history").is_empty(), "search history");
    assert!(s.pause_spans(from, now).expect("spans").is_empty(), "pause spans");
    let shas = raw_store_db(&t)
        .query_scalar_i64("SELECT count(*) FROM audit WHERE sha <> ''", &[])
        .expect("audit");
    assert_eq!(shas, Some(0), "audit hashes");
    assert!(
        s.add_screen_capture(&screen(ts, "bank.exe", "late", true)).is_err(),
        "purge fence"
    );
    assert!(
        matches!(res, Err(br_core::StoreError::ImagesLeft { rows: 1, images: 1, .. })),
        "{res:?}"
    );
    assert_eq!(notices.lock().unwrap().len(), 1);
    assert_eq!(s.keyframe_count_for_test().expect("cnt"), 1);
    s.run_maintenance(&Settings::default(), false).expect("sweep");
    assert_eq!(s.keyframe_count_for_test().expect("cnt"), 0);
}

#[test]
fn retention_that_cannot_delete_an_image_still_clears_the_rest() {
    let _why = br_testwhy::why!("PRIVACY: fix070-embed purge: one locked keyframe file ended the retention run before old search history and pause spans were removed; the steps after it run and the next run removes the image");
    let t = TempStore::new();
    let s = t.store();
    let now = Utc::now();
    let mut set = Settings::default();
    set.retention.days = 30;
    let old = now - ChronoDuration::days(75);
    s.add_screen_capture(&screen(old, "chrome.exe", "old", true)).expect("add");
    s.add_screen_capture(&screen(old, "chrome.exe", "old 2", true)).expect("add");
    s.add_history("old search", old, 50).expect("history");
    s.add_pause_span(old, old + ChronoDuration::minutes(1), "x").expect("span");
    let lock = raw_month_db(&t, old);
    lock.exec_batch("BEGIN IMMEDIATE").expect("lock");
    let _ = s.run_maintenance(&set, true);
    lock.exec_batch("ROLLBACK").expect("unlock");
    drop(lock);
    assert!(s.history(10).expect("history").is_empty(), "search history");
    assert!(
        s.pause_spans(old - ChronoDuration::days(1), now).expect("spans").is_empty(),
        "pause spans"
    );
    s.run_maintenance(&set, true).expect("next run");
    assert_eq!(s.keyframe_count_for_test().expect("cnt"), 0);
}

#[test]
fn deleting_for_space_reports_images_it_could_not_delete() {
    let _why = br_testwhy::why!("r-embed2 E1: rows whose images stayed on disk counted as freed space, so one storage check deleted a whole month; the error comes back and the guard stops. Changed for r-s21c R1: the rows of that batch stay too, because the guard runs every 30 s and each run deleted one more batch without freeing space");
    let t = TempStore::new();
    let ts = Utc::now() - ChronoDuration::days(1);
    for i in 0..6 {
        t.store()
            .add_screen_capture(&screen(ts + ChronoDuration::seconds(i), "chrome.exe", "x", true))
            .expect("add");
    }
    let lock = raw_month_db(&t, ts);
    lock.exec_batch("BEGIN IMMEDIATE").expect("lock");
    let res = t.store().delete_for_space(2);
    lock.exec_batch("ROLLBACK").expect("unlock");
    assert!(
        matches!(res, Err(br_core::StoreError::ImagesLeft { rows: 0, images: 2, .. })),
        "{res:?}"
    );
    assert_eq!(6, t.store().pending_embedding_count().expect("rows left"));
    assert_eq!(2, t.store().delete_for_space(2).expect("free again"));
    assert_eq!(4, t.store().pending_embedding_count().expect("rows left"));
}

#[test]
fn a_few_damaged_images_do_not_block_the_rest_of_their_month() {
    let _why = br_testwhy::why!("r-embed2 E2: each damaged image shut out its whole month for a minute and came back too soon, so 3 bad ones among 20 kept all others waiting; only the bad ones wait, a reindex ends without them");
    let t = TempStore::new();
    let s = t.store();
    let ts = Utc::now() - ChronoDuration::days(40);
    let ids: Vec<String> = (0..20)
        .map(|i| {
            s.add_screen_capture(&screen(ts + ChronoDuration::seconds(i), "chrome.exe", "x", true))
                .expect("add")
        })
        .collect();
    let lock = raw_month_db(&t, ts);
    lock.exec_batch("UPDATE kf SET data = 7 WHERE rid IN (4, 11, 18)")
        .expect("damage");
    drop(lock);
    let mut got = Vec::new();
    for _ in 0..6 {
        for j in s.take_pending_embeddings(4).expect("take") {
            s.set_embedding(&j.id, &vec_seeded(1), &vec_info()).expect("embed");
            got.push(j.id);
        }
    }
    assert_eq!(17, got.len());
    assert!([3, 10, 17].iter().all(|&i| !got.contains(&ids[i])));
    assert_eq!(0, s.readable_embedding_count().expect("readable"));
    assert_eq!(3, s.pending_embedding_count().expect("all"));
}

#[test]
fn a_busy_image_file_is_waited_for_once_per_purge() {
    let _why = br_testwhy::why!("r-embed2 E3: every 500 rows of a purge waited 5 s again for the same busy image file while holding the write lock (1600 rows: 28 s); the first failure skips the other images of that month");
    let t = TempStore::new();
    let s = t.store();
    s.seed_backlog_for_selftest(1600, t.home.path(), FAKE_WEBP, "image/webp").expect("seed");
    let ts = Utc::now() - ChronoDuration::days(1);
    let lock = raw_month_db(&t, ts);
    lock.exec_batch("BEGIN IMMEDIATE").expect("lock");
    let sw = Instant::now();
    let res = s.purge(&PurgeScope::range(ts - ChronoDuration::days(3), Utc::now()));
    let took = sw.elapsed();
    lock.exec_batch("ROLLBACK").expect("unlock");
    assert!(
        matches!(res, Err(br_core::StoreError::ImagesLeft { rows: 1600, images: 1600, .. })),
        "{res:?}"
    );
    assert!(took < Duration::from_secs(14), "{took:?}");
    s.run_maintenance(&Settings::default(), false).expect("sweep");
    assert_eq!(0, s.keyframe_count_for_test().expect("images"));
}

#[test]
fn a_capture_whose_image_is_missing_is_not_tried_again_for_ever() {
    let _why = br_testwhy::why!("r-embed2 S3: a capture set aside because its image is missing still claimed to have one, so every retry pass queued it again");
    let t = TempStore::new();
    let s = t.store();
    let ts = Utc::now();
    let id = s.add_screen_capture(&screen(ts, "chrome.exe", "x", true)).expect("add");
    raw_month_db(&t, ts).exec_batch("DELETE FROM kf").expect("lose the image");
    assert!(s.take_pending_embeddings(4).expect("take").is_empty());
    assert_eq!(0, s.pending_embedding_count().expect("jobs"));
    assert!(s.requeue_set_aside(None, 4).expect("requeue").is_empty());
    assert_eq!(1, s.count_purge(&PurgeScope::for_id(&id)).expect("row"));
}

#[test]
fn space_checks_keep_the_history_of_a_month_whose_images_stay() {
    let _why = br_testwhy::why!("r-s21c R1: with the oldest month file read-only or damaged, every storage check, one per 30 s, deleted 500 captures and freed nothing; images are deleted first and no row goes without them");
    for damaged in [false, true] {
        let mut t = TempStore::new();
        let old = Utc::now() - ChronoDuration::days(40);
        for i in 0..6 {
            let ts = if i < 4 { old } else { Utc::now() };
            t.store()
                .add_screen_capture(&screen(ts + ChronoDuration::milliseconds(i), "a.exe", "x", true))
                .expect("add");
        }
        t.close();
        let month = DataPaths::keyframes_dir(t.home.path()).join(format!("{}.db", old.format("%Y-%m")));
        let bytes = fs::read(&month).expect("read");
        let mut access = fs::metadata(&month).expect("month").permissions();
        if damaged {
            fs::write(&month, vec![7u8; bytes.len()]).expect("damage");
        } else {
            access.set_readonly(true);
            fs::set_permissions(&month, access.clone()).expect("read-only");
        }
        t.reopen();
        let res: Vec<bool> = (0..3).map(|_| t.store().delete_for_space(2).is_err()).collect();
        let left = t.store().pending_embedding_count().expect("rows");
        t.close();
        #[allow(clippy::permissions_set_readonly_false)]
        access.set_readonly(false);
        let _ = fs::set_permissions(&month, access);
        assert_eq!((vec![true; 3], 6), (res, left), "damaged {damaged}");
        fs::write(&month, bytes).expect("repair");
        t.reopen();
        assert_eq!(2, t.store().delete_for_space(2).expect("works again"));
    }
}

const MODEL: &str = "cur@bbbbbbbbbbbb";

fn redact(t: &TempStore, rid: i64, id: &str, bytes: &[u8]) -> Result<bool, br_core::StoreError> {
    let p = RedactedPicture { bytes, mime: "image/webp", width: 8, height: 8 };
    t.store().redact_unread_capture(rid, id, "Redacted", Some(&p))
}

#[test]
fn a_running_rebuild_does_not_bring_back_the_unredacted_picture_g5() {
    let _why = br_testwhy::why!("0.7.1 G5: a month rebuild that had copied the old picture put it back when it ended; redacting a picture drops the rebuild that already holds it");
    let t = TempStore::new();
    let (month, kept) = legacy_month(&t, 40, 10);
    let id = kept[0].0.clone();
    let rid = t.store().stale_ocr_batch(MODEL, 100).expect("batch").iter().find(|r| r.id == id).expect("row").rid;
    t.store().mark_ocr_rev(rid, &id, "unread").expect("mark");
    t.store().set_rebuild_batch_rows(2);
    assert!(t.store().release_free_pages_paused_for_test(&month).expect("rebuild"), "the rebuild must be paused");

    let black = seeded_bytes(99, 50_000);
    assert!(redact(&t, rid, &id, &black).expect("redact"));
    let mut s = Settings::default();
    s.retention.days = 3650;
    t.store().run_maintenance(&s, true).expect("maint");

    assert_eq!(t.store().query_month_i64_for_test(&month, "PRAGMA auto_vacuum").expect("q"), Some(2), "rebuilt");
    assert_eq!(t.store().get_keyframe(&id).expect("kf").expect("some").bytes, black);
    assert_eq!(t.store().get_keyframe(&kept[1].0).expect("kf").expect("some").bytes, kept[1].1);
}

#[test]
fn a_redacted_picture_is_stored_whole_or_not_at_all_and_never_for_a_purged_screen_g5() {
    let _why = br_testwhy::why!("0.7.1 G5: redacting the picture of an old screen must keep the old picture and the unread mark on a failed write and must not bring back a purged picture; UPDATE instead of INSERT");
    let t = TempStore::new();
    let now = Utc::now();
    let mut cap = screen(now - ChronoDuration::seconds(5), "bank.exe", "Bank", true);
    cap.ocr_rev = Some("unread".to_string());
    let id = t.store().add_screen_capture(&cap).expect("add");
    t.store().settle_without_vector(&id).expect("settle");
    let rid = t.store().stale_ocr_batch(MODEL, 10).expect("batch")[0].rid;
    let month = cap.ts.format("%Y-%m").to_string();

    t.store()
        .exec_month_for_test(&month, "CREATE TRIGGER full BEFORE UPDATE ON kf BEGIN SELECT RAISE(ABORT, 'full'); END")
        .expect("trigger");
    assert!(redact(&t, rid, &id, b"black").is_err());
    let row = t.store().stale_ocr_batch(MODEL, 10).expect("batch").remove(0);
    assert!(row.unread);
    assert_eq!(cap.image, t.store().get_keyframe(&id).expect("kf").expect("some").bytes);

    t.store().exec_month_for_test(&month, "DROP TRIGGER full").expect("drop");
    assert_eq!(1, t.store().purge(&PurgeScope::for_id(&id)).expect("purge"));
    assert!(!redact(&t, rid, &id, b"black").expect("purged"));
    assert_eq!(0, t.store().keyframe_count_for_test().expect("count"));
}

#[test]
fn the_search_vector_of_the_old_picture_does_not_come_back_g5_2() {
    let _why = br_testwhy::why!("0.7.1 G5-2: an embedding of the old picture that was already running stored its vector after the picture was redacted and took the job away; its result is dropped and the row stays queued");
    let t = TempStore::new();
    t.store().ensure_embedding_space(&vec_info()).expect("space");
    let mut cap = screen(Utc::now() - ChronoDuration::seconds(5), "bank.exe", "Bank", true);
    cap.ocr_rev = Some("unread".to_string());
    let id = t.store().add_screen_capture(&cap).expect("add");
    t.store().take_pending_embeddings(10).expect("take");
    t.store().set_embedding(&id, &vec_seeded(1), &vec_info()).expect("embed");
    let mut newer = vec_info();
    newer.revision = "newer".to_string();
    t.store().ensure_embedding_space(&newer).expect("space");
    assert_eq!(1, t.store().count_stale_vectors().expect("stale"));
    assert_eq!(1, t.store().queue_stale_vectors().expect("queue"));
    assert_eq!(cap.image, t.store().take_pending_embeddings(10).expect("take")[0].image.clone().expect("image"));

    let rid = t.store().stale_ocr_batch(MODEL, 10).expect("batch")[0].rid;
    assert!(redact(&t, rid, &id, b"black").expect("redact"));
    assert_eq!(0, t.store().count_stale_vectors().expect("stale"), "the old vector is gone at once");
    assert_eq!(0, t.store().stats().expect("stats").vectors, "G5-5: the shown number of vectors counts the deleted one");
    t.store().set_embedding(&id, &vec_seeded(1), &newer).expect("late result");
    assert_eq!(1, t.store().stats().expect("stats").pending_embeddings, "the late result must not end the job");
    let job = t.store().take_pending_embeddings(10).expect("take").remove(0);
    assert_eq!(b"black".to_vec(), job.image.expect("image"));
    t.store().set_embedding(&id, &vec_seeded(2), &newer).expect("new result");
    assert_eq!(0, t.store().stats().expect("stats").pending_embeddings);
    assert_eq!(1, t.store().stats().expect("stats").vectors, "G5-5");
}
