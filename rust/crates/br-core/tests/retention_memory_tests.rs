// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! A lost or damaged settings.json does not shorten the history.

mod common;

use std::fs;
use std::path::Path;

use br_contracts::{CoreHostOptions, DataPaths};
use br_core::retention_memory::settle;
use br_core::{CancelToken, CoreHost, EncryptedStore, SettingsStore};
use chrono::{Duration, Utc};
use common::{TempHome, TempStore, add_ready, vec_seeded};
use serde_json::json;

fn lose(home: &Path, how: &str) {
    let file = DataPaths::settings_file(home);
    let text = fs::read_to_string(&file).unwrap();
    assert!(text.contains("\"days\": 365"), "{text}");
    match how {
        "deleted" => fs::remove_file(&file).unwrap(),
        "text" => fs::write(&file, text.replace("\"days\": 365", "\"days\": \"365\"")).unwrap(),
        "too large" => fs::write(&file, text.replace("\"days\": 365", "\"days\": 99999")).unwrap(),
        _ => fs::write(&file, "{ broken").unwrap(),
    }
}

fn host(home: &TempHome) -> std::sync::Arc<CoreHost> {
    let core = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: home.path().to_path_buf(),
            install_dir: home.path().to_path_buf(),
        },
        false,
    );
    core.open_store(&CancelToken::none()).unwrap();
    core
}

const CHOSEN: &str = r#"{"retention": {"days": 365, "progressiveAfterDays": 0}, "storage": {"maxGb": 200}}"#;

fn assert_kept(s: &SettingsStore, store: &EncryptedStore, home: &Path, how: &str) {
    let now = s.current();
    assert_eq!((365, 0, 200), (now.retention.days, now.retention.progressive_after_days, now.storage.max_gb), "{how}");
    store.run_maintenance(&now, true).unwrap();
    assert_eq!(1, store.stats().unwrap().rows, "{how}");
    assert_eq!(365, SettingsStore::read_only(home).retention.days, "{how}: back in the file");
}

#[test]
fn a_damaged_retention_value_is_put_back_when_the_store_opens() {
    let _why = br_testwhy::why!("sweep21 C1: a retention value in settings.json that is no valid number brought the 30 day default back and the next maintenance run deleted everything older; the last valid limits are kept in the store and used again");
    for how in ["text", "too large"] {
        let home = TempHome::new(Some("dpapi"));
        let core = host(&home);
        assert_eq!(None, core.settings().try_update(&serde_json::from_str(CHOSEN).unwrap()));
        add_ready(&core.store().unwrap(), Utc::now() - Duration::days(100), "Old", &vec_seeded(1), "a.exe", true);
        core.shutdown();
        drop(core);
        lose(home.path(), how);
        let core = host(&home);
        assert_kept(core.settings(), &core.store().unwrap(), home.path(), how);
        core.shutdown();
    }
}

#[test]
fn a_deleted_or_reset_settings_file_keeps_the_retention_the_user_chose() {
    let _why = br_testwhy::why!("sweep21 C1: a deleted settings.json, or Reset settings on a damaged one, brought the 30 day default back and the next maintenance run deleted everything older; the last valid limits are kept in the store and used again");
    for how in ["deleted", "reset"] {
        let t = TempStore::new();
        add_ready(t.store(), Utc::now() - Duration::days(100), "Old", &vec_seeded(1), "a.exe", true);
        let s = SettingsStore::load(t.home.path());
        assert_eq!(None, s.try_update(&serde_json::from_str(CHOSEN).unwrap()));
        assert!(settle(&s, t.store()));
        lose(t.home.path(), how);
        let s = SettingsStore::load(t.home.path());
        if how == "reset" {
            assert!(!settle(&s, t.store()), "nothing is deleted or remembered while the file cannot be read");
            assert!(s.reset_unreadable().unwrap());
        }
        assert!(settle(&s, t.store()));
        assert_kept(&s, t.store(), t.home.path(), how);
    }
}

#[test]
fn without_remembered_limits_the_whole_history_stays() {
    let _why = br_testwhy::why!("sweep21 C1: after an upgrade the store has no remembered limits yet; a lost settings.json must not trim a history that is older than the default allows");
    let t = TempStore::new();
    let id = add_ready(t.store(), Utc::now() - Duration::days(100), "Old", &vec_seeded(1), "a.exe", true);
    drop(SettingsStore::load(t.home.path()));
    let s = SettingsStore::load(t.home.path());
    assert!(!s.lost_limits().is_empty(), "a restart before the store opened must not turn defaults into a choice");
    assert!(settle(&s, t.store()));
    assert_eq!((101, 0), (s.current().retention.days, s.current().retention.progressive_after_days));
    t.store().run_maintenance(&s.current(), true).unwrap();
    assert!(t.store().get(&id).unwrap().is_some());

    let file = DataPaths::settings_file(t.home.path());
    assert_eq!(None, s.try_update(&json!({"storage": {"overwrite": true}})));
    let text = fs::read_to_string(&file).unwrap().replace("\"maxGb\": 20", "\"maxGb\": \"200\"");
    fs::write(&file, text).unwrap();
    t.store().set_meta(br_core::retention_memory::RETENTION_META_KEY, None).unwrap();
    let s = SettingsStore::load(t.home.path());
    assert!(s.current().storage.overwrite);
    assert!(settle(&s, t.store()));
    assert!(!s.current().storage.overwrite, "no deleting for a size limit nobody chose");
}

#[test]
fn a_changed_retention_applies_and_is_the_one_remembered() {
    let _why = br_testwhy::why!("sweep21 C1: the remembered limits only fill in for lost ones; a value the user sets, also while they are lost, wins, and a new store starts with the defaults");
    let t = TempStore::new();
    let s = SettingsStore::load(t.home.path());
    assert!(settle(&s, t.store()));
    assert_eq!(30, s.current().retention.days);
    assert!(s.lost_limits().is_empty());
    for days in [365, 14] {
        assert_eq!(None, s.try_update(&json!({"retention": {"days": days}})));
        assert!(settle(&s, t.store()));
        assert_eq!(days, s.current().retention.days);
    }
    fs::remove_file(DataPaths::settings_file(t.home.path())).unwrap();
    let s = SettingsStore::load(t.home.path());
    assert!(settle(&s, t.store()));
    assert_eq!(14, s.current().retention.days);

    fs::remove_file(DataPaths::settings_file(t.home.path())).unwrap();
    let s = SettingsStore::load(t.home.path());
    assert_eq!(None, s.try_update(&json!({"retention": {"days": 30}})));
    assert!(settle(&s, t.store()));
    assert_eq!(30, s.current().retention.days);
}

#[test]
fn a_lost_thinning_value_without_a_copy_stops_thinning() {
    let _why = br_testwhy::why!("r-s21c R3: without remembered limits a lost progressiveOverDays fell back to 30 days, so a history thinned over 365 days was cut to a third at the next maintenance; thinning is off then");
    let t = TempStore::new();
    let s = SettingsStore::load(t.home.path());
    let chosen = json!({"retention": {"days": 365, "progressiveAfterDays": 7, "progressiveOverDays": 365}});
    assert!(settle(&s, t.store()));
    assert_eq!(None, s.try_update(&chosen));
    t.store().set_meta(br_core::retention_memory::RETENTION_META_KEY, None).unwrap();
    for i in 0..40 {
        let ts = Utc::now() - Duration::days(30) + Duration::seconds(i);
        let mut c = common::screen(ts, "a.exe", "A", true);
        c.change = Some(1.0);
        let id = t.store().add_screen_capture(&c).unwrap();
        t.store().settle_without_vector(&id).unwrap();
    }
    t.store().run_maintenance(&s.current(), true).unwrap();
    let rows = t.store().stats().unwrap().rows;
    assert!((30..40).contains(&rows), "{rows}");

    let file = DataPaths::settings_file(t.home.path());
    let text = fs::read_to_string(&file).unwrap();
    fs::write(&file, text.replace("\"progressiveOverDays\": 365", "\"progressiveOverDays\": \"365\"")).unwrap();
    let s = SettingsStore::load(t.home.path());
    assert_eq!(vec!["retention.progressiveOverDays"], s.lost_limits());
    assert!(settle(&s, t.store()));
    t.store().run_maintenance(&s.current(), true).unwrap();
    assert_eq!(rows, t.store().stats().unwrap().rows);
    assert_eq!((365, 0), (s.current().retention.days, s.current().retention.progressive_after_days));
}
