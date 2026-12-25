// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Ported `CoreHostTests.cs` + CoreHost purge/passphrase/stop tests from Sweep2F, Sweep3I, Sweep4P, Sweep5U.

mod common;

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use br_contracts::{CoreHostOptions, DataPaths, PurgeNotice, PurgeScope};
use br_core::{
    Log,
    CancelSource, CancelToken, CoreHost, PipeClient, PipeConnectResult, PipeKind, ProcessInfo,
    StoreError,
};
use chrono::Utc;

use common::a3::{FakeAgent, FakeEmbedder, FakeThumbs, test_pipe_name};
use common::{TempHome, audio};

#[test]
fn open_store_then_purge_all_starts_empty_with_a_new_key() {
    let _why = br_testwhy::why!("documented: purge all destroys data key, deletes store and replays, and opens a fresh empty store with a new key (agents.md 2.2, 3.4)");
    let h = TempHome::new(Some("dpapi"));
    let host = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: h.path().to_path_buf(),
            install_dir: h.path().to_path_buf(),
        },
        false,
    );
    assert!(host.store().is_none());
    host.open_store(&CancelToken::none()).expect("open store");
    assert!(host.store().is_some());
    assert!(host.keys().key_loaded());
    assert_eq!("dpapi", host.keys().protection());

    let id = host
        .store()
        .unwrap()
        .add_audio_capture(&audio(Utc::now(), "hello world", "teams.exe"))
        .expect("add audio");
    let key_before = fs::read(DataPaths::key_file(h.path())).expect("read key");

    let replays = DataPaths::replays_dir(h.path());
    fs::create_dir_all(&replays).expect("replays dir");
    let blob = replays.join("clip.mp4.enc");
    {
        let mut w = host.blobs().open_write(&blob).expect("open_write");
        w.write_all(&[1, 2, 3]).expect("write");
        w.finish().expect("finish");
    }
    {
        let mut r = host.blobs().open_read(&blob).expect("open_read");
        let mut b = [0u8; 1];
        r.read_exact(&mut b).expect("read");
        assert_eq!(1, b[0]);
    }

    let purged = host.purge_all(&CancelToken::none());
    assert_eq!(1, purged);
    assert!(!blob.exists());
    assert!(host.store().is_some());
    assert!(host.store().unwrap().get(&id).unwrap().is_none());
    assert_ne!(key_before, fs::read(DataPaths::key_file(h.path())).unwrap());
    host.shutdown();
    drop(host);

    let host2 = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: h.path().to_path_buf(),
            install_dir: h.path().to_path_buf(),
        },
        false,
    );
    host2.open_store(&CancelToken::none()).expect("reopen");
    assert_eq!(0, host2.store().unwrap().stats().unwrap().rows);
    host2.shutdown();
}

#[test]
fn purge_all_deletes_plain_replays_in_the_chosen_folder_only_by_name() {
    let _why = br_testwhy::why!("s20 G13: Delete everything left unencrypted saved replays in a custom replay folder and reported success; clips there are deleted by their name, other files stay, and a locked clip counts as undeleted");
    let h = TempHome::new(Some("dpapi"));
    let host = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: h.path().to_path_buf(),
            install_dir: h.path().to_path_buf(),
        },
        false,
    );
    let clips = h.path().join("My clips");
    fs::create_dir_all(&clips).unwrap();
    let patch = serde_json::json!({"replay": {"encryptExports": false, "exportDir": clips.to_string_lossy()}});
    assert_eq!(None, host.settings().try_update(&patch));
    host.open_store(&CancelToken::none()).expect("open store");
    let ours = [
        "20261212T101112345Z.mp4",
        "20261212T101112Z.mp4",
        "20261213T101112345Z.mp4.partial",
    ];
    let other = [
        "holiday.mp4",
        "20261212T101112345Z.mkv",
        "20261212T10111234Z.mp4",
        "20261212T101112345Z - copy.mp4",
        "notes.txt",
    ];
    for f in ours.iter().chain(&other) {
        fs::write(clips.join(f), [1u8]).unwrap();
    }
    let held = OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(clips.join(ours[0]))
        .unwrap();
    host.purge_all(&CancelToken::none());
    assert_eq!(1, host.last_purge_all_undeleted());
    drop(held);
    host.shutdown();
    drop(host);
    br_core::ExportJournal::sweep(h.path());
    for f in ours {
        assert!(!clips.join(f).exists(), "{f}");
    }
    for f in other {
        assert!(clips.join(f).exists(), "{f}");
    }
}

#[test]
fn purge_all_when_the_store_never_opened_deletes_its_files_and_starts_fresh() {
    let _why = br_testwhy::why!("29a8ddf: purge all failed when the store had never opened; must delete store and keyframe files by path and start fresh (agents.md 3.4, 5)");
    let h = TempHome::new(Some("dpapi"));
    let db = DataPaths::store_db(h.path());
    fs::create_dir_all(db.parent().unwrap()).unwrap();
    fs::write(&db, [1u8, 2, 3]).unwrap();
    fs::write(format!("{}-wal", db.display()), [4u8]).unwrap();
    let kf = DataPaths::keyframes_dir(h.path());
    fs::create_dir_all(&kf).unwrap();
    fs::write(kf.join("2026-11.db"), [5u8]).unwrap();

    let host = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: h.path().to_path_buf(),
            install_dir: h.path().to_path_buf(),
        },
        false,
    );
    assert!(host.store().is_none());
    assert_eq!(0, host.purge_all(&CancelToken::none()));
    assert!(!kf.join("2026-11.db").exists());
    assert!(host.store().is_some());
    assert_ne!(3, fs::metadata(&db).unwrap().len());
    assert_eq!(0, host.store().unwrap().stats().unwrap().rows);
    host.shutdown();
}

#[test]
fn store_purges_and_purge_all_reach_core_host_listeners() {
    let _why = br_testwhy::why!("b3b066b: post-purge caches kept deleted content without purge signals; CoreHost must forward scoped purges and purge all to listeners (agents.md 5)");
    let h = TempHome::new(Some("dpapi"));
    let host = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: h.path().to_path_buf(),
            install_dir: h.path().to_path_buf(),
        },
        false,
    );
    let notices: Arc<Mutex<Vec<PurgeNotice>>> = Arc::new(Mutex::new(Vec::new()));
    let notices_cb = notices.clone();
    let _g = host.on_purged(move |n| notices_cb.lock().unwrap().push(n.clone()));

    host.open_store(&CancelToken::none()).expect("open");
    let id = host
        .store()
        .unwrap()
        .add_audio_capture(&audio(Utc::now(), "hello", "teams.exe"))
        .unwrap();
    host.store()
        .unwrap()
        .purge(&PurgeScope::for_id(&id))
        .unwrap();
    assert_eq!(1, notices.lock().unwrap().len());
    assert_eq!("purge", notices.lock().unwrap()[0].reason);

    host.purge_all(&CancelToken::none());
    let list = notices.lock().unwrap();
    assert!(list.iter().any(|n| n.reason == "all"));
    drop(list);
    host.shutdown();
}

#[test]
fn purge_all_runs_while_the_store_waits_for_a_forgotten_passphrase() {
    let _why = br_testwhy::why!("8b24383: purge all hung while open_store waited on a forgotten passphrase; wait must stay outside store gate and wake onto new key (agents.md 5)");
    let h = TempHome::new(Some("passphrase"));
    {
        let seed_host = CoreHost::create_with_hello_probe(
            CoreHostOptions {
                home: h.path().to_path_buf(),
                install_dir: h.path().to_path_buf(),
            },
            false,
        );
        assert!(seed_host.keys().unlock_with_passphrase("forgotten-passphrase-123"));
        seed_host.open_store(&CancelToken::none()).expect("seed open");
        seed_host
            .store()
            .unwrap()
            .add_audio_capture(&audio(Utc::now(), "secret before forget", "teams.exe"))
            .expect("seed row");
        seed_host.shutdown();
    }

    let logs = h.path().join("probe-logs");
    Log::init(&logs, "core");
    let host = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: h.path().to_path_buf(),
            install_dir: h.path().to_path_buf(),
        },
        false,
    );
    Log::set_level(br_core::LogLevel::Info);
    let open_cancel = CancelSource::new();
    let open_ct = open_cancel.token();
    let host_bg = host.clone();
    let entered = Arc::new(AtomicBool::new(false));
    let entered_bg = entered.clone();
    let done = Arc::new(AtomicBool::new(false));
    let done_bg = done.clone();
    let open_thread = thread::spawn(move || {
        entered_bg.store(true, Ordering::Release);
        let res = host_bg.open_store(&open_ct);
        if res.is_ok() {
            done_bg.store(true, Ordering::Release);
        }
    });

    let wait_deadline = Instant::now() + Duration::from_secs(10);
    let waiting_logged = || {
        fs::read_dir(&logs)
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok())
            .filter_map(|e| fs::read_to_string(e.path()).ok())
            .any(|t| t.contains("data key needs the passphrase; waiting for unlock"))
    };
    while !(entered.load(Ordering::Acquire) && waiting_logged()) {
        assert!(
            Instant::now() < wait_deadline,
            "open_store never entered passphrase wait state"
        );
        thread::sleep(Duration::from_millis(10));
    }
    assert!(host.store().is_none());
    assert_eq!(0, host.purge_all(&CancelToken::none()));
    assert!(!done.load(Ordering::Acquire));
    assert!(host.store().is_none());

    assert!(host.keys().unlock_with_passphrase("fresh-passphrase-123"));
    let finish_deadline = Instant::now() + Duration::from_secs(5);
    while !done.load(Ordering::Acquire) {
        if Instant::now() >= finish_deadline {
            open_cancel.cancel();
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }
    let _ = open_thread.join();
    assert!(done.load(Ordering::Acquire), "open_store did not complete after new passphrase");
    assert!(host.store().is_some());
    assert_eq!(0, host.store().unwrap().stats().unwrap().rows);
    host.shutdown();
}

#[test]
fn purge_all_notice_comes_before_the_new_store_opens() {
    let _why = br_testwhy::why!("dfe4d72: in-flight frames entered fresh store after purge all; all notice must fire with purging_all=true and old store disposed before reopen (agents.md 5)");
    let h = TempHome::new(Some("dpapi"));
    let host = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: h.path().to_path_buf(),
            install_dir: h.path().to_path_buf(),
        },
        false,
    );
    host.open_store(&CancelToken::none()).expect("open");
    let old = host.store().unwrap();
    let saw_null_store = Arc::new(AtomicBool::new(false));
    let saw_purging = Arc::new(AtomicBool::new(false));
    let old_disposed_in_notice = Arc::new(AtomicBool::new(false));
    let s1 = saw_null_store.clone();
    let s2 = saw_purging.clone();
    let s3 = old_disposed_in_notice.clone();
    let host_weak = Arc::downgrade(&host);
    let _g = host.on_purged(move |n| {
        if n.reason == "all" {
            if let Some(h) = host_weak.upgrade() {
                s1.store(h.store().is_none(), Ordering::Release);
                s2.store(h.purging_all(), Ordering::Release);
            }
            if matches!(old.stats(), Err(StoreError::Disposed)) {
                s3.store(true, Ordering::Release);
            }
        }
    });
    host.purge_all(&CancelToken::none());
    assert!(saw_null_store.load(Ordering::Acquire));
    assert!(saw_purging.load(Ordering::Acquire));
    assert!(old_disposed_in_notice.load(Ordering::Acquire));
    assert!(!host.purging_all());
    assert!(host.store().is_some());
    host.shutdown();
}

#[test]
fn purge_all_reports_a_replay_file_it_could_not_delete_and_the_next_start_deletes_it() {
    let _why = br_testwhy::why!("dfe4d72: held-open replay clips survived purge all silently; must report undeleted count and journal deletion for next startup (agents.md 3.4, 5)");
    let h = TempHome::new(Some("dpapi"));
    let host = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: h.path().to_path_buf(),
            install_dir: h.path().to_path_buf(),
        },
        false,
    );
    host.open_store(&CancelToken::none()).expect("open");
    let replays = DataPaths::replays_dir(h.path());
    fs::create_dir_all(&replays).unwrap();
    let locked_clip = replays.join("held.mp4.enc");
    fs::write(&locked_clip, b"clip-data").unwrap();

    let held = OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&locked_clip)
        .expect("hold clip");

    host.purge_all(&CancelToken::none());
    assert_eq!(1, host.last_purge_all_undeleted());
    assert!(locked_clip.exists());
    assert!(br_core::ExportJournal::path_for(h.path()).exists());
    drop(held);
    host.shutdown();
    drop(host);

    let host2 = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: h.path().to_path_buf(),
            install_dir: h.path().to_path_buf(),
        },
        false,
    );
    let journal = br_core::ExportJournal::path_for(h.path());
    let deadline = Instant::now() + Duration::from_secs(30);
    while journal.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    assert!(!journal.exists(), "the clean-up at the start ends with an empty list");
    assert!(!locked_clip.exists());
    host2.shutdown();
}

#[test]
fn pipe_manager_stops_all_three_pipes_and_core_host_dedupes_in_flight_stop() {
    let _why = br_testwhy::why!("C4 (5bdf397, 7ca50f3): sequential pipe stop let one handler keep other pipes serving at logoff; stop_pipes must stop all three in parallel and dedupe (agents.md 5)");
    let h = TempHome::new(Some("dpapi"));
    let host = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: h.path().to_path_buf(),
            install_dir: h.path().to_path_buf(),
        },
        false,
    );
    let tag = test_pipe_name("c4");
    host.set_pipe_name_override(Some(Arc::new(move |k, s| match k {
        PipeKind::Ui => format!("{tag}.ui"),
        PipeKind::Mcp => format!("{tag}.mcp"),
        PipeKind::Public => format!("{tag}.{}", s.ipc.pipe_name),
    })));
    assert!(
        host.settings()
            .try_update(&serde_json::json!({"ipc": {"enabled": true}, "mcp": {"enabled": true}}))
            .is_none()
    );
    host.start_pipes(
        Arc::new(FakeAgent::new()),
        Arc::new(FakeEmbedder::new()),
        Arc::new(FakeThumbs::new()),
    );
    let pm = host.pipe_manager().unwrap();
    let ui_name = pm.ui().expect("ui pipe").name().to_string();
    let pub_name = pm.public().expect("public pipe").name().to_string();
    let mcp_name = pm.mcp().expect("mcp pipe").name().to_string();
    drop(pm);

    let h1 = host.clone();
    let h2 = host.clone();
    let t1 = thread::spawn(move || h1.stop_pipes());
    let t2 = thread::spawn(move || h2.stop_pipes());
    t1.join().unwrap();
    t2.join().unwrap();
    assert!(host.pipe_manager().is_none());
    let self_exe = ProcessInfo::current_image().expect("current image");
    for name in [ui_name, pub_name, mcp_name] {
        assert_eq!(
            PipeConnectResult::NotRunning,
            PipeClient::connect(&name, &self_exe, 200, &CancelToken::none()).0,
            "pipe {name} still serving after stop_pipes"
        );
    }
    host.shutdown();
}

#[test]
fn on_purged_guard_unregisters_listener_on_drop_s3_13() {
    let _why = br_testwhy::why!("S3-13 (13f64ff): on_purged listeners were never unregistered; dropping ListenerGuard must remove the callback (agents.md 5)");
    let h = TempHome::new(Some("dpapi"));
    let host = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: h.path().to_path_buf(),
            install_dir: h.path().to_path_buf(),
        },
        false,
    );
    host.open_store(&CancelToken::none()).expect("open store");
    host.store()
        .unwrap()
        .add_audio_capture(&audio(Utc::now(), "hello", ""))
        .expect("add audio");

    let count1 = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count2 = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let c1 = count1.clone();
    let c2 = count2.clone();
    let g1 = host.on_purged(move |_| {
        c1.fetch_add(1, Ordering::AcqRel);
    });
    let _g2 = host.on_purged(move |_| {
        c2.fetch_add(1, Ordering::AcqRel);
    });
    drop(g1);

    host.store()
        .unwrap()
        .purge(&PurgeScope::last(chrono::Duration::minutes(5)))
        .expect("purge");
    assert_eq!(
        0,
        count1.load(Ordering::Acquire),
        "dropped ListenerGuard must unregister its on_purged callback"
    );
    assert_eq!(1, count2.load(Ordering::Acquire));
    host.shutdown();
}

#[test]
fn purge_all_clears_replays_in_a_folder_used_before_the_setting_changed() {
    let _why = br_testwhy::why!("R3 Delete everything missed plain replays in a folder used before the replay folder setting changed; the host remembers the folder at start");
    let h = TempHome::new(Some("dpapi"));
    let old = h.path().join("Old clips");
    fs::create_dir_all(&old).unwrap();
    let clip = old.join("20261212T101112345Z.mp4");
    fs::write(&clip, [1u8]).unwrap();
    let start = || {
        CoreHost::create_with_hello_probe(
            CoreHostOptions {
                home: h.path().to_path_buf(),
                install_dir: h.path().to_path_buf(),
            },
            false,
        )
    };
    let set_dir = |host: &CoreHost, dir: &str| {
        let patch = serde_json::json!({"replay": {"encryptExports": false, "exportDir": dir}});
        assert_eq!(None, host.settings().try_update(&patch));
    };
    let host = start();
    set_dir(&host, &old.to_string_lossy());
    host.shutdown();
    drop(host);
    let host = start();
    set_dir(&host, "");
    host.open_store(&CancelToken::none()).expect("open store");
    host.purge_all(&CancelToken::none());
    host.shutdown();
    assert!(!clip.exists());
    assert!(!br_contracts::DataPaths::replay_folders_file(h.path()).exists(), "the list of used folders goes with the clips");
}

#[test]
fn a_history_of_a_newer_version_stays_until_everything_is_deleted() {
    let _why = br_testwhy::why!("D-53 e: with a history of a higher index version the host opens nothing and changes nothing; Delete everything works and starts an empty history");
    let h = TempHome::new(Some("dpapi"));
    let host = || {
        CoreHost::create_with_hello_probe(
            CoreHostOptions { home: h.path().to_path_buf(), install_dir: h.path().to_path_buf() },
            false,
        )
    };
    let first = host();
    first.open_store(&CancelToken::none()).unwrap();
    first.store().unwrap().add_audio_capture(&audio(Utc::now(), "hello", "teams.exe")).unwrap();
    first.store().unwrap().set_meta(br_core::store::index_version::INDEX_VERSION_KEY, Some(&(br_contracts::embedding_models::INDEX_VERSION + 1).to_string())).unwrap();
    first.shutdown();
    drop(first);
    let db = DataPaths::store_db(h.path());
    let before = fs::read(&db).unwrap();

    let host = host();
    for _ in 0..2 {
        assert!(matches!(
            host.open_store(&CancelToken::none()),
            Err(br_core::StoreError::NewerIndex { history: Some(_), .. })
        ));
    }
    assert!(host.store().is_none());
    assert_eq!(before, fs::read(&db).unwrap());

    host.purge_all(&CancelToken::none());
    let store = host.store().expect("an empty history is open");
    assert_eq!((0, None), (store.stats().unwrap().rows, store.get_meta(br_core::store::index_version::INDEX_VERSION_KEY).unwrap()));
    drop(store);
    host.shutdown();
}
