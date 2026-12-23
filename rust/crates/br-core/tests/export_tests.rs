// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Capture export and export journal tests (`CaptureExporter`, `ExportJournal`).

mod common;

use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::os::windows::fs::OpenOptionsExt;
use std::sync::atomic::{AtomicBool, Ordering};

use br_contracts::{ExportRequest, ExportResult, PurgeScope, full_path};
use br_core::{CaptureExporter, ExportJournal, StoreError};
use chrono::{Duration as ChronoDuration, Utc};
use zip::ZipArchive;

use common::{FAKE_WEBP, TempHome, TempStore, audio, insert_synthetic, screen, vec_info, vec_seeded};

const IMAGE: &[u8] = b"RIFF\x00\x00\x00\x00WEBPVP8 sweep4-image-bytes";

#[test]
fn writes_images_and_captures_json_filtered_by_app() {
    let _why = br_testwhy::why!("documented: CaptureExporter ZIP format writes images/ and oldest-first captures.json with case-insensitive app filter ignoring .exe (agents.md 2.2, 3.4)");
    let t = TempStore::new();
    let now = Utc::now();
    for i in 0..5 {
        let app = if i % 2 == 0 { "code" } else { "chrome" };
        let id = t
            .store()
            .add_screen_capture(&screen(
                now - ChronoDuration::minutes(10 - i),
                app,
                &format!("Title {i}"),
                true,
            ))
            .expect("add");
        t.store().take_pending_embeddings(10).expect("take");
        t.store().set_embedding(&id, &vec_seeded(i as i32), &vec_info()).expect("embed");
    }
    t.store()
        .add_audio_capture(&audio(now - ChronoDuration::minutes(3), "meeting notes", "code"))
        .expect("audio");
    let outside = t
        .store()
        .add_screen_capture(&screen(now - ChronoDuration::days(2), "code", "Some window", true))
        .expect("add");
    t.store().take_pending_embeddings(10).expect("take");
    t.store().set_embedding(&outside, &vec_seeded(9), &vec_info()).expect("embed");

    let path = t.home.path().join("export.zip");
    let req = ExportRequest {
        from: now - ChronoDuration::hours(1),
        to: now,
        path: path.to_string_lossy().into_owned(),
        app: Some("CODE.exe".to_string()),
        jpeg: false,
        dry_run: false,
    };
    assert_eq!(
        CaptureExporter::count(t.store(), &req).expect("count"),
        ExportResult {
            count: 4,
            images: 3,
            bytes: 0,
        }
    );

    let mut calls = 0usize;
    let r = CaptureExporter::write(
        t.store(),
        &req,
        |mut kf, target| {
            calls += 1;
            if target == "jpeg" {
                kf.mime = "image/jpeg".to_string();
                kf.bytes = vec![0xFF, 0xD8, 1, 2];
            }
            kf
        },
        None,
    )
    .expect("write");
    assert_eq!(r.count, 4);
    assert_eq!(r.images, 3);
    assert_eq!(calls, 0);
    assert!(!t.home.path().join("export.zip.partial").exists());

    {
        let mut zip = ZipArchive::new(File::open(&path).expect("open zip")).expect("zip");
        assert_eq!(zip.len(), 4);
        let mut json_str = String::new();
        zip.by_name("captures.json")
            .expect("captures.json")
            .read_to_string(&mut json_str)
            .expect("read json");
        let items: Vec<serde_json::Value> = serde_json::from_str(&json_str).expect("parse json");
        assert_eq!(items.len(), 4);
        assert_eq!(items[0]["title"].as_str(), Some("Title 0"));
        let first_file = items[0]["file"].as_str().expect("file");
        assert!(first_file.ends_with(".webp"));
        assert_eq!(items[3]["kind"].as_str(), Some("audio"));
        assert_eq!(items[3]["text"].as_str(), Some("meeting notes"));
        assert!(items[3].get("file").is_none());

        let mut img_bytes = Vec::new();
        zip.by_name(first_file)
            .expect("img entry")
            .read_to_end(&mut img_bytes)
            .expect("read img");
        assert_eq!(img_bytes, FAKE_WEBP);
    }

    let jpeg_path = t.home.path().join("jpeg.zip");
    let mut jpeg_req = req;
    jpeg_req.path = jpeg_path.to_string_lossy().into_owned();
    jpeg_req.jpeg = true;
    let _ = CaptureExporter::write(
        t.store(),
        &jpeg_req,
        |mut kf, target| {
            calls += 1;
            if target == "jpeg" {
                kf.mime = "image/jpeg".to_string();
                kf.bytes = vec![0xFF, 0xD8, 1, 2];
            }
            kf
        },
        None,
    )
    .expect("write jpeg");
    assert_eq!(calls, 3);
    let zip = ZipArchive::new(File::open(&jpeg_path).expect("open jpeg zip")).expect("zip");
    let jpg_count = (0..zip.len())
        .filter(|&i| zip.name_for_index(i).is_some_and(|n| n.ends_with(".jpg")))
        .count();
    assert_eq!(jpg_count, 3);
}

#[test]
fn paging_covers_more_rows_than_one_timeline_page() {
    let _why = br_testwhy::why!("documented: CaptureExporter paginates past the single-page timeline limit so large exports include all rows in the time window (agents.md 3.4)");
    let t = TempStore::new();
    let now = Utc::now();
    let info = vec_info();
    let rows = (0..4500).map(|i| {
        (
            now - ChronoDuration::seconds(i + 1),
            "app".to_string(),
            format!("t{i}"),
            vec_seeded((i % 50) as i32),
        )
    });
    insert_synthetic(t.store(), rows, &info);
    let r = CaptureExporter::count(
        t.store(),
        &ExportRequest {
            from: now - ChronoDuration::days(1),
            to: now,
            path: String::new(),
            app: None,
            jpeg: false,
            dry_run: false,
        },
    )
    .expect("count");
    assert_eq!(r.count, 4500);
    assert_eq!(r.images, 0);
}

#[test]
fn export_aborts_when_purged_locked_or_cancelled() {
    let _why = br_testwhy::why!("dfe4d72, 5bdf397: ZIP export kept writing after purge or gate lock; must abort and delete .partial/raced target on overlapping purge, purge all, lock or cancel (agents.md 5)");
    enum AbortCase {
        PurgeLast,
        PurgeAllImagePhase,
        PurgeAllJsonPhase,
        GateLocked,
        CancelledInJson,
    }
    for case in [
        AbortCase::PurgeLast,
        AbortCase::PurgeAllImagePhase,
        AbortCase::PurgeAllJsonPhase,
        AbortCase::GateLocked,
        AbortCase::CancelledInJson,
    ] {
        let t = TempStore::new();
        let out = TempHome::new(None);
        let t0 = Utc::now() - ChronoDuration::minutes(4);
        let two_rows = matches!(
            case,
            AbortCase::PurgeLast | AbortCase::PurgeAllImagePhase | AbortCase::GateLocked
        );
        let mut c1 = screen(t0, "chrome.exe", "FIRST-ROW-SECRET", true);
        c1.image = IMAGE.to_vec();
        let first_id = t.store().add_screen_capture(&c1).expect("a");
        t.store().set_embedding(&first_id, &vec_seeded(5), &vec_info()).expect("e1");
        if two_rows {
            let mut c2 = screen(t0 + ChronoDuration::minutes(1), "chrome.exe", "second row", true);
            c2.image = IMAGE.to_vec();
            let b = t.store().add_screen_capture(&c2).expect("b");
            t.store().set_embedding(&b, &vec_seeded(6), &vec_info()).expect("e2");
        }

        let path = out.path().join("out.zip");
        let req = ExportRequest {
            from: Utc::now() - ChronoDuration::hours(1),
            to: Utc::now(),
            path: path.to_string_lossy().into_owned(),
            app: None,
            jpeg: !matches!(case, AbortCase::GateLocked),
            dry_run: false,
        };
        let mut calls = 0usize;
        let cancel = AtomicBool::new(false);
        let err = match case {
            AbortCase::PurgeLast => CaptureExporter::write(
                t.store(),
                &req,
                |kf, _| {
                    if calls == 0 {
                        let _ = t.store().purge(&PurgeScope::last(ChronoDuration::minutes(10)));
                    }
                    calls += 1;
                    kf
                },
                None,
            )
            .expect_err("must abort"),
            AbortCase::PurgeAllImagePhase => CaptureExporter::write(
                t.store(),
                &req,
                |kf, _| {
                    if calls == 0 {
                        t.store().close_for_purge_all();
                    }
                    calls += 1;
                    kf
                },
                None,
            )
            .expect_err("must abort"),
            AbortCase::PurgeAllJsonPhase => CaptureExporter::write(
                t.store(),
                &req,
                |kf, _| {
                    t.store().close_for_purge_all();
                    kf
                },
                None,
            )
            .expect_err("must abort"),
            AbortCase::GateLocked => {
                let mut checks = 0usize;
                let mut locked = false;
                CaptureExporter::write_with_lock(
                    t.store(),
                    &req,
                    |kf, _| kf,
                    Some(|| {
                        checks += 1;
                        if checks >= 2 {
                            locked = true;
                        }
                        locked
                    }),
                    None,
                )
                .expect_err("must lock")
            }
            AbortCase::CancelledInJson => CaptureExporter::write(
                t.store(),
                &req,
                |kf, _| {
                    cancel.store(true, Ordering::Release);
                    kf
                },
                Some(&cancel),
            )
            .expect_err("must cancel"),
        };

        match case {
            AbortCase::PurgeLast => {
                assert!(matches!(err, StoreError::ExportPurged), "got {err:?}");
                assert!(t.store().get(&first_id).expect("g").is_none());
            }
            AbortCase::PurgeAllImagePhase | AbortCase::PurgeAllJsonPhase => {
                assert!(matches!(err, StoreError::ExportPurged), "got {err:?}");
            }
            AbortCase::GateLocked => {
                assert!(matches!(err, StoreError::ExportLocked), "got {err:?}");
            }
            AbortCase::CancelledInJson => {
                assert!(matches!(err, StoreError::Cancelled), "got {err:?}");
            }
        }
        assert!(!path.exists());
        assert!(!out.path().join("out.zip.partial").exists());
    }
}

#[test]
fn unrelated_purge_does_not_abort_an_export() {
    let _why = br_testwhy::why!("documented: a scoped purge outside the export window and written capture IDs does not abort an in-progress ZIP export (agents.md 2.2)");
    let t = TempStore::new();
    let out = TempHome::new(None);
    let mut c1 = screen(Utc::now() - ChronoDuration::minutes(4), "chrome.exe", "kept", true);
    c1.image = IMAGE.to_vec();
    let kept = t.store().add_screen_capture(&c1).expect("kept");
    t.store().set_embedding(&kept, &vec_seeded(7), &vec_info()).expect("e1");
    let mut c2 = screen(Utc::now() - ChronoDuration::days(3), "notepad.exe", "outside the window", true);
    c2.image = IMAGE.to_vec();
    let other = t.store().add_screen_capture(&c2).expect("other");
    t.store().set_embedding(&other, &vec_seeded(8), &vec_info()).expect("e2");

    let path = out.path().join("out2.zip");
    let mut calls = 0usize;
    let r = CaptureExporter::write(
        t.store(),
        &ExportRequest {
            from: Utc::now() - ChronoDuration::hours(1),
            to: Utc::now(),
            path: path.to_string_lossy().into_owned(),
            app: None,
            jpeg: true,
            dry_run: false,
        },
        |kf, _| {
            if calls == 0 {
                let _ = t.store().purge(&PurgeScope::for_id(&other));
            }
            calls += 1;
            kf
        },
        None,
    )
    .expect("export ok");
    assert_eq!(r.count, 1);
    assert!(path.exists());
}

#[test]
fn leftover_export_partial_is_deleted_at_sweep() {
    let _why = br_testwhy::why!("dfe4d72: killed agent left unencrypted .partial exports behind; ExportJournal::sweep deletes listed .partial files at startup and never touches other paths (agents.md 3.4, 5)");
    let h = TempHome::new(None);
    let out = TempHome::new(None);
    let left = out.path().join("out.zip.partial");
    let finished = out.path().join("done.zip");
    fs::write(&left, [1u8, 2, 3]).expect("w");
    fs::write(&finished, [4u8]).expect("w");
    ExportJournal::add(Some(h.path()), &left);
    let journal = ExportJournal::path_for(h.path());
    let mut text = fs::read_to_string(&journal).expect("read");
    text.push_str(&finished.to_string_lossy());
    text.push_str("\r\n");
    fs::write(&journal, text).expect("append");

    assert_eq!(ExportJournal::sweep(h.path()), 1);
    assert!(!left.exists());
    assert!(finished.exists());
    assert!(!journal.exists());
}

#[test]
fn capture_export_lists_its_partial_while_it_runs() {
    let _why = br_testwhy::why!("dfe4d72: CaptureExporter records its .partial path in exports.pending while running and removes the entry after atomic rename (agents.md 3.4, 5)");
    let t = TempStore::new();
    let out = TempHome::new(None);
    let mut c = screen(Utc::now() - ChronoDuration::minutes(4), "chrome.exe", "row", true);
    c.image = IMAGE.to_vec();
    let id = t.store().add_screen_capture(&c).expect("add");
    t.store().set_embedding(&id, &vec_seeded(12), &vec_info()).expect("e");

    let path = out.path().join("listed.zip");
    let mut listed: Vec<String> = Vec::new();
    CaptureExporter::write(
        t.store(),
        &ExportRequest {
            from: Utc::now() - ChronoDuration::hours(1),
            to: Utc::now(),
            path: path.to_string_lossy().into_owned(),
            app: None,
            jpeg: true,
            dry_run: false,
        },
        |kf, _| {
            let content = fs::read_to_string(ExportJournal::path_for(t.home.path())).expect("read");
            listed = content.lines().filter(|l| !l.starts_with('>')).map(ToOwned::to_owned).collect();
            kf
        },
        None,
    )
    .expect("write");
    let expected = full_path(&out.path().join("listed.zip.partial"))
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert_eq!(listed, vec![expected]);
    assert!(path.exists());
    assert!(!ExportJournal::path_for(t.home.path()).exists());
}

#[test]
fn failed_export_leaves_a_file_it_did_not_create() {
    let _why = br_testwhy::why!("dfe4d72: ExportJournal records .partial only after creating it so a failed export never deletes a pre-existing file it did not create (agents.md 3.4)");
    let t = TempStore::new();
    let out = TempHome::new(None);
    let mut c = screen(Utc::now() - ChronoDuration::minutes(4), "chrome.exe", "row", true);
    c.image = IMAGE.to_vec();
    let id = t.store().add_screen_capture(&c).expect("add");
    t.store().set_embedding(&id, &vec_seeded(13), &vec_info()).expect("e");

    let path = out.path().join("users.zip");
    let theirs = out.path().join("users.zip.partial");
    fs::write(&theirs, [9u8, 9]).expect("w");
    {
        let _lock = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&theirs)
            .expect("open");
        let err = CaptureExporter::write(
            t.store(),
            &ExportRequest {
                from: Utc::now() - ChronoDuration::hours(1),
                to: Utc::now(),
                path: path.to_string_lossy().into_owned(),
                app: None,
                jpeg: true,
                dry_run: false,
            },
            |kf, _| kf,
            None,
        )
        .expect_err("must fail");
        assert!(matches!(err, StoreError::Io(_)));
    }
    assert!(theirs.exists());
    assert!(!ExportJournal::path_for(t.home.path()).exists());
}

#[test]
fn an_unfinished_export_on_an_unplugged_drive_stays_listed() {
    let _why = br_testwhy::why!("sweep21 C7: an unfinished export on a drive that was pulled out was dropped from the list at the next start, so the unencrypted file stayed on it for good; it stays listed until its folder is seen again");
    let h = TempHome::new(None);
    let (stick, away) = (h.path().join("stick"), h.path().join("away"));
    fs::create_dir(&stick).unwrap();
    let partial = stick.join("a.zip.partial");
    fs::write(&partial, "plain").unwrap();
    ExportJournal::add(Some(h.path()), &partial);
    fs::rename(&stick, &away).unwrap();
    ExportJournal::remove(Some(h.path()), &partial);
    assert_eq!(0, ExportJournal::sweep(h.path()));
    fs::rename(&away, &stick).unwrap();
    assert_eq!(1, ExportJournal::sweep(h.path()));
    assert!(!partial.exists());
    assert!(!ExportJournal::path_for(h.path()).exists());
}

#[test]
fn an_export_is_cancelled_by_a_purge_in_slices_s22_s1() {
    let _why = br_testwhy::why!("s22 S1: between two slices of an app purge a dropped capture took the deleted ids into its own notice, so the purge notice was empty and a running export kept the purged captures; a purge collects its own ids. The rest of a stopped purge, deleted by the maintenance, counts as a purge too");
    for stopped in [false, true] {
        let t = TempStore::new();
        let s = t.store();
        let from = Utc::now() - ChronoDuration::hours(5);
        insert_synthetic(
            s,
            (0..2500).map(|i| (from + ChronoDuration::seconds(i64::from(i)), "bulk.exe".to_string(), "Row".to_string(), vec_seeded(i))),
            &vec_info(),
        );
        let trigger = |sql: &str| common::raw_conn(&t).exec_batch(sql).expect("trigger");
        if stopped {
            trigger("CREATE TRIGGER stop BEFORE DELETE ON captures WHEN old.app = 'bulk.exe' BEGIN SELECT RAISE(ABORT, 'stop'); END");
            assert!(matches!(s.purge(&PurgeScope::for_app("bulk.exe")), Err(StoreError::PurgePending)));
            trigger("DROP TRIGGER stop");
        }
        let out = TempHome::new(None);
        let path = out.path().join("out.zip");
        let req = ExportRequest {
            from: from - ChronoDuration::hours(1),
            to: Utc::now(),
            path: path.to_string_lossy().into_owned(),
            app: None,
            jpeg: false,
            dry_run: false,
        };
        let drops: Vec<String> =
            (0..300).map(|_| s.add_screen_capture(&screen(Utc::now(), "other.exe", "X", true)).expect("add")).collect();
        let mut checks = 0;
        let res = CaptureExporter::write_with_lock(
            s,
            &req,
            |kf, _| kf,
            Some(|| {
                checks += 1;
                if checks == 5 {
                    let done = AtomicBool::new(false);
                    std::thread::scope(|sc| {
                        sc.spawn(|| {
                            for id in drops.iter().take_while(|_| !done.load(Ordering::Acquire)) {
                                s.drop_capture(id, "nsfw").expect("drop");
                                std::thread::sleep(std::time::Duration::from_millis(2));
                            }
                        });
                        if stopped {
                            s.run_maintenance(&br_contracts::Settings::default(), false).expect("maintenance");
                        } else {
                            assert_eq!(2500, s.purge(&PurgeScope::for_app("bulk.exe")).expect("purge"));
                        }
                        done.store(true, Ordering::Release);
                    });
                }
                false
            }),
            None,
        );
        assert!(matches!(res, Err(StoreError::ExportPurged)), "stopped {stopped}: {res:?}");
        assert!(!path.exists());
        assert_eq!(0, CaptureExporter::count(s, &ExportRequest { app: Some("bulk.exe".into()), ..req }).expect("count").count);
    }
}

#[test]
fn an_export_does_not_end_between_a_delete_and_its_notice() {
    let _why = br_testwhy::why!("C6: an export that ended between two steps of a running delete kept the deleted captures, because the delete tells what goes only at its end; the export waits for a running delete before the file gets its name");
    let t = TempStore::new();
    let s = t.store();
    let mut c = screen(Utc::now() - ChronoDuration::minutes(4), "chrome.exe", "SECRET", true);
    c.image = IMAGE.to_vec();
    let id = s.add_screen_capture(&c).expect("add");
    s.set_embedding(&id, &vec_seeded(5), &vec_info()).expect("embed");
    let out = TempHome::new(None);
    let path = out.path().join("out.zip");
    let req = ExportRequest {
        from: Utc::now() - ChronoDuration::hours(1),
        to: Utc::now(),
        path: path.to_string_lossy().into_owned(),
        app: None,
        jpeg: true,
        dry_run: false,
    };
    let wait = |f: &AtomicBool| {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !f.load(Ordering::Acquire) && std::time::Instant::now() < end {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    };
    let (deleted, exported) = (std::sync::Arc::new(AtomicBool::new(false)), std::sync::Arc::new(AtomicBool::new(false)));
    let (d, e) = (deleted.clone(), exported.clone());
    s.on_purged(move |_| {
        d.store(true, Ordering::Release);
        wait(&e);
    });
    let res = std::thread::scope(|sc| {
        let res = CaptureExporter::write(
            s,
            &req,
            |kf, _| {
                sc.spawn(|| s.purge(&PurgeScope::for_id(&id)).expect("purge"));
                wait(&deleted);
                kf
            },
            None,
        );
        exported.store(true, Ordering::Release);
        res
    });
    assert!(deleted.load(Ordering::Acquire));
    assert!(matches!(res, Err(StoreError::ExportPurged)), "{res:?}");
    assert!(!path.exists());
}

#[test]
fn an_export_that_waits_for_a_delete_can_be_cancelled_st8() {
    let _why = br_testwhy::why!("ST-8: an export that waited for a large delete ended only when the delete was over, also after Cancel or a lock; it looks at both while it waits");
    let t = TempStore::new();
    let s = t.store();
    let mut c = screen(Utc::now() - ChronoDuration::minutes(4), "chrome.exe", "A", true);
    c.image = IMAGE.to_vec();
    let id = s.add_screen_capture(&c).expect("add");
    s.set_embedding(&id, &vec_seeded(5), &vec_info()).expect("embed");
    let out = TempHome::new(None);
    let path = out.path().join("out.zip");
    let req = ExportRequest {
        from: Utc::now() - ChronoDuration::hours(1),
        to: Utc::now(),
        path: path.to_string_lossy().into_owned(),
        app: None,
        jpeg: true,
        dry_run: false,
    };
    let flag = || std::sync::Arc::new(AtomicBool::new(false));
    let wait = |f: &AtomicBool| {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !f.load(Ordering::Acquire) && std::time::Instant::now() < end {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        f.load(Ordering::Acquire)
    };
    let (deleting, exported, in_time, cancel) = (flag(), flag(), flag(), flag());
    let (d, e, i) = (deleting.clone(), exported.clone(), in_time.clone());
    s.on_purged(move |_| {
        d.store(true, Ordering::Release);
        i.store(wait(&e), Ordering::Release);
    });
    let res = std::thread::scope(|sc| {
        let res = CaptureExporter::write(
            s,
            &req,
            |kf, _| {
                sc.spawn(|| s.purge(&PurgeScope::for_id(&id)).expect("purge"));
                assert!(wait(&deleting));
                sc.spawn(|| {
                    std::thread::sleep(std::time::Duration::from_millis(700));
                    cancel.store(true, Ordering::Release);
                });
                kf
            },
            Some(&cancel),
        );
        exported.store(true, Ordering::Release);
        res
    });
    assert!(matches!(res, Err(StoreError::Cancelled)), "{res:?}");
    assert!(in_time.load(Ordering::Acquire), "the export ended before the delete did");
    assert!(!path.exists());
}

#[test]
fn a_purge_that_stops_early_tells_which_rows_go_s22_r4() {
    let _why = br_testwhy::why!("s22 R4: a big purge that stopped before its first row raised no notice, so thumbnails and the replay ring kept the purged captures for up to an hour and a running export wrote them out; the notice names the rows that are still to go");
    for stop_row in [0, 1500] {
        let t = TempStore::new();
        let s = t.store();
        let from = Utc::now() - ChronoDuration::hours(5);
        insert_synthetic(
            s,
            (0..2500).map(|i| (from + ChronoDuration::seconds(i64::from(i)), "bulk.exe".to_string(), format!("Row {i}"), vec_seeded(i))),
            &vec_info(),
        );
        common::raw_conn(&t)
            .exec_batch(&format!("CREATE TRIGGER stop BEFORE DELETE ON captures WHEN old.title = 'Row {stop_row}' BEGIN SELECT RAISE(ABORT, 'stop'); END"))
            .expect("trigger");
        let told = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let told_c = told.clone();
        s.on_purged(move |n| told_c.lock().unwrap().push((n.reason.clone(), n.ids.len(), n.newest)));
        let out = TempHome::new(None);
        let path = out.path().join("out.zip");
        let req = ExportRequest {
            from: from - ChronoDuration::hours(1),
            to: Utc::now(),
            path: path.to_string_lossy().into_owned(),
            app: None,
            jpeg: false,
            dry_run: false,
        };
        let mut checks = 0;
        let res = CaptureExporter::write_with_lock(
            s,
            &req,
            |kf, _| kf,
            Some(|| {
                checks += 1;
                if checks == 5 {
                    let r = s.purge(&PurgeScope::for_app("bulk.exe"));
                    assert!(matches!(r, Err(StoreError::PurgePending)), "{r:?}");
                }
                false
            }),
            None,
        );
        let told = told.lock().unwrap().clone();
        assert_eq!(1, told.len(), "row {stop_row}");
        assert_eq!(("purge", 2500), (told[0].0.as_str(), told[0].1), "row {stop_row}");
        let newest = told[0].2.expect("newest");
        assert!((from + ChronoDuration::seconds(2499) - newest).num_seconds().abs() <= 1, "{newest}");
        assert!(matches!(res, Err(StoreError::ExportPurged)), "row {stop_row}: {res:?}");
        assert!(!path.exists());
    }
}
